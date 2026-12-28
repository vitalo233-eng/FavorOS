/*
 * Xbox Game runtime Library - xodus-service client and game config helpers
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
#include "unixlib.h"

WINE_DEFAULT_DEBUG_CHANNEL(gdkc);

#define RESPONSE_SIZE 0x10001

HRESULT xodus_request( UINT32 type, const char *request, char **response )
{
    struct xodus_call_params params;
    UINT32 len = 0;
    NTSTATUS status;
    char *buf;

    *response = NULL;
    if (!(buf = malloc( RESPONSE_SIZE ))) return E_OUTOFMEMORY;
    params.type = type;
    params.request = request ? request : "";
    params.request_len = request ? strlen( request ) : 0;
    params.response = buf;
    params.response_size = RESPONSE_SIZE;
    params.response_len = &len;

    if ((status = WINE_UNIX_CALL( unix_xodus_call, &params )))
    {
        WARN( "xodus-service call %u failed, status %#lx.\n", type, status );
        free( buf );
        return HRESULT_FROM_NT( status );
    }
    TRACE( "type %u -> %u bytes.\n", type, len );
    *response = buf;
    return S_OK;
}

/* Value of <tag>...</tag> (or "" for <tag/>), XML entities decoded; NULL when absent. */
char *xml_tag( const char *xml, const char *tag )
{
    char open[64], close[64], empty[64];
    const char *start, *end;
    char *out, *dst;
    size_t len;

    snprintf( open, sizeof(open), "<%s>", tag );
    snprintf( close, sizeof(close), "</%s>", tag );
    snprintf( empty, sizeof(empty), "<%s/>", tag );

    if (!xml) return NULL;
    if (strstr( xml, empty )) return strdup( "" );
    if (!(start = strstr( xml, open ))) return NULL;
    start += strlen( open );
    if (!(end = strstr( start, close ))) return NULL;
    len = end - start;
    if (!(out = malloc( len + 1 ))) return NULL;

    for (dst = out; start < end; )
    {
        if (*start != '&') { *dst++ = *start++; continue; }
        if (!strncmp( start, "&amp;", 5 ))       { *dst++ = '&';  start += 5; }
        else if (!strncmp( start, "&lt;", 4 ))   { *dst++ = '<';  start += 4; }
        else if (!strncmp( start, "&gt;", 4 ))   { *dst++ = '>';  start += 4; }
        else if (!strncmp( start, "&quot;", 6 )) { *dst++ = '"';  start += 6; }
        else if (!strncmp( start, "&apos;", 6 )) { *dst++ = '\''; start += 6; }
        else *dst++ = *start++;
    }
    *dst = 0;
    return out;
}

char *xml_escape( const char *str )
{
    size_t len = 0;
    const char *p;
    char *out, *dst;

    for (p = str; *p; p++)
        len += *p == '&' ? 5 : (*p == '<' || *p == '>') ? 4 : (*p == '"' || *p == '\'') ? 6 : 1;
    if (!(out = malloc( len + 1 ))) return NULL;
    for (p = str, dst = out; *p; p++)
    {
        switch (*p)
        {
        case '&':  memcpy( dst, "&amp;", 5 );  dst += 5; break;
        case '<':  memcpy( dst, "&lt;", 4 );   dst += 4; break;
        case '>':  memcpy( dst, "&gt;", 4 );   dst += 4; break;
        case '"':  memcpy( dst, "&quot;", 6 ); dst += 6; break;
        case '\'': memcpy( dst, "&apos;", 6 ); dst += 6; break;
        default:   *dst++ = *p;
        }
    }
    *dst = 0;
    return out;
}

static INIT_ONCE config_once = INIT_ONCE_STATIC_INIT;
static char *game_config;

/* MicrosoftGame.config next to the game executable, read once. */
static BOOL WINAPI load_game_config( INIT_ONCE *once, void *param, void **context )
{
    WCHAR path[MAX_PATH], *slash;
    LARGE_INTEGER size;
    HANDLE file;
    DWORD read;

    if (!GetModuleFileNameW( NULL, path, ARRAY_SIZE(path) )) return TRUE;
    if (!(slash = wcsrchr( path, '\\' ))) return TRUE;
    lstrcpyW( slash + 1, L"MicrosoftGame.config" );
    file = CreateFileW( path, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL );
    if (file == INVALID_HANDLE_VALUE)
    {
        WARN( "no %s.\n", debugstr_w( path ) );
        return TRUE;
    }
    if (GetFileSizeEx( file, &size ) && size.QuadPart < 4 * 1024 * 1024 && (game_config = calloc( 1, size.QuadPart + 1 )))
        ReadFile( file, game_config, size.QuadPart, &read, NULL );
    CloseHandle( file );
    return TRUE;
}

/* Text of a MicrosoftGame.config element (case-sensitive tag); NULL when absent. */
char *game_config_value( const char *tag )
{
    InitOnceExecuteOnce( &config_once, load_game_config, NULL, NULL );
    return xml_tag( game_config, tag );
}

UINT32 game_title_id(void)
{
    static UINT32 title_id;
    char *value;

    if (title_id) return title_id;
    if ((value = game_config_value( "TitleId" )))
    {
        title_id = strtoul( value, NULL, 16 );
        free( value );
    }
    return title_id;
}
