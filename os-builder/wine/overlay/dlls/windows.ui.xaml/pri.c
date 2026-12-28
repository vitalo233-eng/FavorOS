/* Package resource index (resources.pri): markup embedded by the build tools
 *
 * Copyright 2026 FavorOS
 *
 * This library is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 *
 * This library is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU
 * Lesser General Public License for more details.
 *
 * You should have received a copy of the GNU Lesser General Public
 * License along with this library; if not, write to the Free Software
 * Foundation, Inc., 51 Franklin St, Fifth Floor, Boston, MA 02110-1301, USA
 */

#include "private.h"
#include "xamlobj.h"
#include "wine/debug.h"

WINE_DEFAULT_DEBUG_CHANNEL(xaml);

/* All offsets come from the file, so every access is checked. */
struct blob
{
    const BYTE *data;
    UINT64 size;
};

static BOOL in_blob( const struct blob *blob, UINT64 pos, UINT64 len )
{
    return pos <= blob->size && len <= blob->size - pos;
}

static UINT16 get16( const struct blob *blob, UINT64 pos )
{
    UINT16 ret = 0;
    if (in_blob( blob, pos, sizeof(ret) )) memcpy( &ret, blob->data + pos, sizeof(ret) );
    return ret;
}

static UINT32 get32( const struct blob *blob, UINT64 pos )
{
    UINT32 ret = 0;
    if (in_blob( blob, pos, sizeof(ret) )) memcpy( &ret, blob->data + pos, sizeof(ret) );
    return ret;
}

#define TOC_ENTRY_SIZE      32
#define SECTION_HEADER_SIZE 32
#define SCOPE_FLAG          0x10
#define ASCII_FLAG          0x20
#define TYPE_EMBEDDED       2

/* section without its header; id may be NULL */
static BOOL get_section( const struct blob *pri, UINT index, const char *id, struct blob *section )
{
    UINT64 toc = get32( pri, 16 ) + (UINT64)index * TOC_ENTRY_SIZE, pos;
    UINT32 len;

    if (index >= get16( pri, 24 ) || !in_blob( pri, toc, TOC_ENTRY_SIZE )) return FALSE;
    if (id && memcmp( pri->data + toc, id, strlen( id ) )) return FALSE;
    pos = (UINT64)get32( pri, 20 ) + get32( pri, toc + 24 );
    len = get32( pri, toc + 28 );
    if (len < SECTION_HEADER_SIZE || !in_blob( pri, pos, len )) return FALSE;
    section->data = pri->data + pos + SECTION_HEADER_SIZE;
    section->size = len - SECTION_HEADER_SIZE;
    return TRUE;
}

/* the names of the schema form a tree; compares the last part of the path first */
static BOOL match_path( const struct blob *schema, UINT64 entries, UINT count, UINT64 names, UINT64 ascii_names,
                        UINT entry, const WCHAR *path, int len )
{
    UINT depth, i;

    for (depth = 0; depth < 64 && entry < count; depth++)
    {
        UINT64 pos = entries + (UINT64)entry * 12, name;
        BYTE size, flags;
        UINT parent;

        if (!in_blob( schema, pos, 12 )) return FALSE;
        parent = get16( schema, pos );
        size = schema->data[pos + 6];
        flags = schema->data[pos + 7];
        name = get16( schema, pos + 8 ) | (flags & 0xf) << 16;
        if (!size) return !len;             /* the root */
        if (depth && (len < 1 || path[--len] != '/')) return FALSE;
        if (size > len) return FALSE;
        len -= size;
        name = flags & ASCII_FLAG ? ascii_names + name : names + name * sizeof(WCHAR);
        if (!in_blob( schema, name, flags & ASCII_FLAG ? size : size * sizeof(WCHAR) )) return FALSE;
        for (i = 0; i < size; i++)
        {
            WCHAR c = flags & ASCII_FLAG ? schema->data[name + i] : get16( schema, name + i * sizeof(WCHAR) );
            if (towlower( c ) != towlower( path[len + i] )) return FALSE;
        }
        if (parent == entry) return !len;
        entry = parent;
    }
    return FALSE;
}

static BOOL find_item( const struct blob *pri, UINT index, const WCHAR *path, UINT *item )
{
    UINT64 pos = 8, entries, names, ascii_names;
    UINT i, scopes, items, count, title_len;
    struct blob schema;
    BOOL wide = FALSE;

    if (get_section( pri, index, "[mrm_hschemaex]", &schema ))
    {
        if (!in_blob( &schema, pos, 16 )) return FALSE;
        wide = !memcmp( schema.data + pos, "[def_hnamesx]", 13 );
        pos += 16;
    }
    else if (!get_section( pri, index, "[mrm_hschema]", &schema )) return FALSE;

    title_len = get16( &schema, 2 ) + get16( &schema, 4 );
    scopes = get32( &schema, pos + 12 );
    items = get32( &schema, pos + 16 );
    pos += 20 + title_len * sizeof(WCHAR);
    count = get32( &schema, pos + 6 );
    if (scopes > 0xffff || items > 0xffff || count != scopes + items) return FALSE;
    entries = pos + 26 + (wide ? 4 : 0);
    names = entries + count * 12 + scopes * 8 + items * 2;
    ascii_names = names + (UINT64)get32( &schema, pos + 18 ) * sizeof(WCHAR);

    for (i = 0; i < count; i++)
    {
        UINT64 entry = entries + (UINT64)i * 12;
        if (!in_blob( &schema, entry, 12 )) return FALSE;
        if (schema.data[entry + 7] & SCOPE_FLAG) continue;
        if (!match_path( &schema, entries, count, names, ascii_names, i, path, wcslen( path ) )) continue;
        *item = get16( &schema, entry + 10 );
        return TRUE;
    }
    return FALSE;
}

static BOOL get_data_item( const struct blob *pri, UINT index, UINT item, struct blob *value )
{
    UINT strings, blobs, offset, len;
    struct blob section;
    UINT64 data;

    if (!get_section( pri, index, "[mrm_dataitem]", &section )) return FALSE;
    strings = get16( &section, 4 );
    blobs = get16( &section, 6 );
    data = 12 + strings * 4 + blobs * 8;
    if (item < strings)
    {
        offset = get16( &section, 12 + item * 4 );
        len = get16( &section, 12 + item * 4 + 2 );
    }
    else if ((item -= strings) < blobs)
    {
        offset = get32( &section, 12 + strings * 4 + item * 8 );
        len = get32( &section, 12 + strings * 4 + item * 8 + 4 );
    }
    else return FALSE;
    if (!in_blob( &section, data + offset, len )) return FALSE;
    value->data = section.data + data + offset;
    value->size = len;
    return TRUE;
}

static BOOL find_embedded( const struct blob *pri, const WCHAR *path, struct blob *value )
{
    UINT map, sections = get16( pri, 24 );

    for (map = 0; map < sections; map++)
    {
        UINT types, ranges, groups, infos, candidates, item, i;
        UINT64 pos, ranges_pos, groups_pos, infos_pos, candidates_pos, candidate, info;
        struct blob section;
        BYTE type;

        if (!get_section( pri, map, "[mrm_res_map", &section ) || section.size < 32) continue;
        if (!find_item( pri, get16( &section, 4 ), path, &item )) continue;

        types = get16( &section, 10 );
        ranges = get16( &section, 12 );
        groups = get16( &section, 14 );
        infos = get32( &section, 16 );
        candidates = get32( &section, 20 );
        pos = 32 + get16( &section, 0 ) + get16( &section, 6 );
        ranges_pos = pos + types * 8;
        groups_pos = ranges_pos + ranges * 4;
        infos_pos = groups_pos + groups * 4;
        candidates_pos = infos_pos + (UINT64)infos * 4 + get32( &section, 28 );

        for (i = 0; i < ranges; i++)
        {
            UINT first = get16( &section, ranges_pos + i * 4 ), group = get16( &section, ranges_pos + i * 4 + 2 );
            UINT count = 1, start = group - groups;

            if (group < groups)
            {
                count = get16( &section, groups_pos + group * 4 );
                start = get16( &section, groups_pos + group * 4 + 2 );
            }
            if (item < first || item - first >= count) continue;
            info = infos_pos + (UINT64)(start + item - first) * 4;
            /* markup is not qualified by scale or language: the first candidate is the one */
            if (get16( &section, info + 2 ) >= candidates) return FALSE;
            candidate = candidates_pos + get16( &section, info + 2 ) * 8;
            if (!in_blob( &section, candidate, 8 )) return FALSE;
            type = section.data[candidate + 1];
            if (type >= types || get32( &section, pos + type * 8 + 4 ) != TYPE_EMBEDDED) return FALSE;
            if (section.data[candidate] == 1)
                return get_data_item( pri, get16( &section, candidate + 6 ), get16( &section, candidate + 4 ), value );
            return FALSE;
        }
    }
    return FALSE;
}

/* returns a copy of the file that the index of the package holds, NULL without one */
BYTE *pri_load_embedded( const WCHAR *directory, const WCHAR *file, DWORD *size )
{
    WCHAR name[MAX_PATH * 2], path[MAX_PATH + 8], *p;
    struct blob pri = { 0 }, value;
    BYTE *data, *ret = NULL;
    DWORD read = 0;
    HANDLE handle;

    if (wcslen( directory ) + 16 > ARRAY_SIZE(name) || wcslen( file ) + 8 > ARRAY_SIZE(path)) return NULL;
    wcscpy( name, directory );
    wcscat( name, L"resources.pri" );
    wcscpy( path, L"Files/" );
    wcscat( path, file );
    for (p = path; *p; p++) if (*p == '\\') *p = '/';

    handle = CreateFileW( name, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, 0 );
    if (handle == INVALID_HANDLE_VALUE) return NULL;
    pri.size = GetFileSize( handle, NULL );
    if (pri.size != INVALID_FILE_SIZE && (data = malloc( pri.size )))
    {
        pri.data = data;
        if (ReadFile( handle, data, pri.size, &read, NULL ) && read == pri.size &&
            pri.size > 32 && !memcmp( data, "mrm_pri", 7 ) && find_embedded( &pri, path, &value ) &&
            (ret = malloc( value.size ? value.size : 1 )))
        {
            memcpy( ret, value.data, value.size );
            *size = value.size;
        }
        free( data );
    }
    CloseHandle( handle );
    TRACE( "%s: %s\n", debugstr_w(path), ret ? "found" : "not there" );
    return ret;
}
