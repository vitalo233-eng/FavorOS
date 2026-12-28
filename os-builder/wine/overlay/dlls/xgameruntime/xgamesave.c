/*
 * Xbox Game runtime Library
 *  GDK Component: System API -> XGameSave and XGameSaveFiles
 *
 * Copyright 2026 Olivia Ryan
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

WINE_DEFAULT_DEBUG_CHANNEL(gdkc);

#define E_GS_PROVIDED_BUFFER_TOO_SMALL _HRESULT_TYPEDEF_(0x80830007L)
#define E_GS_BLOB_NOT_FOUND            _HRESULT_TYPEDEF_(0x80830008L)
#define GAMESAVE_DEFAULT_QUOTA         (256LL * 1024 * 1024)

struct XGameSaveProvider
{
    WCHAR root_dir[MAX_PATH];
};

struct XGameSaveContainer
{
    WCHAR dir[MAX_PATH];
    char name[256];
};

struct save_op
{
    struct save_op *next;
    char *blob_name;
    BOOL is_delete;
    UINT8 *data;
    SIZE_T size;
};

struct XGameSaveUpdate
{
    WCHAR container_dir[MAX_PATH];
    struct save_op *head;
    struct save_op *tail;
};

struct x_game_save
{
    IXGameSaveImpl3 IXGameSaveImpl3_iface;
    LONG ref;
};

static inline struct x_game_save *impl_from_IXGameSaveImpl3( IXGameSaveImpl3 *iface )
{
    return CONTAINING_RECORD( iface, struct x_game_save, IXGameSaveImpl3_iface );
}

static void create_dir_recursive( const WCHAR *path )
{
    WCHAR buf[MAX_PATH];
    WCHAR *p;

    lstrcpynW( buf, path, ARRAY_SIZE(buf) );
    for (p = buf; *p; p++)
    {
        if (*p == '\\' || *p == '/')
        {
            if (p > buf && p[-1] != ':')
            {
                WCHAR saved = *p;
                *p = 0;
                CreateDirectoryW( buf, NULL );
                *p = saved;
            }
        }
    }
    CreateDirectoryW( buf, NULL );
}

static void sanitize_component( const char *in, WCHAR *out, size_t out_len )
{
    size_t i = 0;

    if (!in || !*in)
    {
        lstrcpynW( out, L"default", out_len );
        return;
    }
    while (*in && i + 1 < out_len)
    {
        unsigned char c = (unsigned char)*in++;
        if (c == '/' || c == '\\' || c == ':' || c == '*' || c == '?' || c == '"' || c == '<' || c == '>' || c == '|')
            out[i++] = '_';
        else
            out[i++] = (WCHAR)c;
    }
    out[i] = 0;
    if (!wcscmp( out, L"." ) || !wcscmp( out, L".." ))
        lstrcpynW( out, L"_", out_len );
}

static void build_provider_root( const char *config_id, WCHAR *out, size_t out_len )
{
    WCHAR base[MAX_PATH], sub[128];

    if (!GetEnvironmentVariableW( L"LOCALAPPDATA", base, ARRAY_SIZE(base) ))
        lstrcpynW( base, L"C:\\users\\Public\\AppData\\Local", ARRAY_SIZE(base) );
    sanitize_component( config_id, sub, ARRAY_SIZE(sub) );
    swprintf( out, out_len, L"%ls\\FavorOS\\XGameSave\\%ls", base, sub );
    create_dir_recursive( out );
}

static time_t filetime_to_time_t( const FILETIME *ft )
{
    ULARGE_INTEGER ull;
    ull.LowPart = ft->dwLowDateTime;
    ull.HighPart = ft->dwHighDateTime;
    if (ull.QuadPart < 116444736000000000ULL) return 0;
    return (time_t)((ull.QuadPart - 116444736000000000ULL) / 10000000ULL);
}

static void compute_container_stats( const WCHAR *dir, UINT32 *blob_count, UINT64 *total_size, time_t *last_mod )
{
    WCHAR pattern[MAX_PATH];
    WIN32_FIND_DATAW fd;
    HANDLE h;

    *blob_count = 0;
    *total_size = 0;
    *last_mod = 0;

    swprintf( pattern, ARRAY_SIZE(pattern), L"%ls\\*", dir );
    h = FindFirstFileW( pattern, &fd );
    if (h == INVALID_HANDLE_VALUE) return;
    do
    {
        time_t t;
        if (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) continue;
        (*blob_count)++;
        *total_size += ((UINT64)fd.nFileSizeHigh << 32) | fd.nFileSizeLow;
        t = filetime_to_time_t( &fd.ftLastWriteTime );
        if (t > *last_mod) *last_mod = t;
    } while (FindNextFileW( h, &fd ));
    FindClose( h );
}

static void delete_dir_contents( const WCHAR *dir )
{
    WCHAR pattern[MAX_PATH], item[MAX_PATH];
    WIN32_FIND_DATAW fd;
    HANDLE h;

    swprintf( pattern, ARRAY_SIZE(pattern), L"%ls\\*", dir );
    h = FindFirstFileW( pattern, &fd );
    if (h != INVALID_HANDLE_VALUE)
    {
        do
        {
            if (!wcscmp( fd.cFileName, L"." ) || !wcscmp( fd.cFileName, L".." )) continue;
            swprintf( item, ARRAY_SIZE(item), L"%ls\\%ls", dir, fd.cFileName );
            if (!(fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY))
                DeleteFileW( item );
        } while (FindNextFileW( h, &fd ));
        FindClose( h );
    }
    RemoveDirectoryW( dir );
}

static HRESULT WINAPI x_game_save_QueryInterface( IXGameSaveImpl3 *iface, REFIID iid, void **out )
{
    struct x_game_save *impl = impl_from_IXGameSaveImpl3( iface );

    TRACE( "iface %p, iid %s, out %p.\n", iface, debugstr_guid( iid ), out );

    if (IsEqualGUID( iid, &IID_IUnknown        ) ||
        IsEqualGUID( iid, &IID_IXGameSaveImpl  ) ||
        IsEqualGUID( iid, &IID_IXGameSaveImpl2 ) ||
        IsEqualGUID( iid, &IID_IXGameSaveImpl3 ))
    {
        IXGameSaveImpl_AddRef( *out = &impl->IXGameSaveImpl3_iface );
        return S_OK;
    }

    FIXME( "%s not implemented, returning E_NOINTERFACE.\n", debugstr_guid( iid ) );
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI x_game_save_AddRef( IXGameSaveImpl3 *iface )
{
    struct x_game_save *impl = impl_from_IXGameSaveImpl3( iface );
    ULONG ref = InterlockedIncrement( &impl->ref );
    TRACE( "iface %p increasing refcount to %lu.\n", iface, ref );
    return ref;
}

static ULONG WINAPI x_game_save_Release( IXGameSaveImpl3 *iface )
{
    struct x_game_save *impl = impl_from_IXGameSaveImpl3( iface );
    ULONG ref = InterlockedDecrement( &impl->ref );
    TRACE( "iface %p decreasing refcount to %lu.\n", iface, ref );
    return ref;
}

static HRESULT create_provider_sync( const char *configurationId, XGameSaveProviderHandle *provider )
{
    struct XGameSaveProvider *p;

    if (!provider) return E_INVALIDARG;
    if (!(p = calloc( 1, sizeof(*p) ))) return E_OUTOFMEMORY;
    build_provider_root( configurationId, p->root_dir, ARRAY_SIZE(p->root_dir) );
    *provider = p;
    return S_OK;
}

struct init_provider_work
{
    char *config_id;
    XGameSaveProviderHandle result;
};

static HRESULT WINAPI init_provider_async( XAsyncOp op, const XAsyncProviderData *data )
{
    struct init_provider_work *work = data->context;
    HRESULT hr;

    switch (op)
    {
    case XAsyncOp_Begin:
        return x_async_schedule( data->async, 0 );
    case XAsyncOp_DoWork:
        hr = create_provider_sync( work->config_id, &work->result );
        x_async_complete( data->async, hr, SUCCEEDED(hr) ? sizeof(work->result) : 0 );
        return hr;
    case XAsyncOp_GetResult:
        *(XGameSaveProviderHandle *)data->buffer = work->result;
        work->result = NULL;
        return S_OK;
    case XAsyncOp_Cleanup:
        free( work->result );
        free( work->config_id );
        free( work );
        return S_OK;
    default:
        return S_OK;
    }
}

static HRESULT WINAPI x_game_save_XGameSaveInitializeProvider( IXGameSaveImpl3 *iface, XUserHandle requestingUser, const char *configurationId, BOOLEAN syncOnDemand, XGameSaveProviderHandle *provider )
{
    TRACE( "iface %p, requestingUser %p, configurationId %s, syncOnDemand %d, provider %p.\n", iface, requestingUser, debugstr_a( configurationId ), syncOnDemand, provider );
    return create_provider_sync( configurationId, provider );
}

static HRESULT WINAPI x_game_save_XGameSaveInitializeProviderAsync( IXGameSaveImpl3 *iface, XUserHandle requestingUser, const char *configurationId, BOOLEAN syncOnDemand, XAsyncBlock *async )
{
    struct init_provider_work *work;

    TRACE( "iface %p, requestingUser %p, configurationId %s, syncOnDemand %d, async %p.\n", iface, requestingUser, debugstr_a( configurationId ), syncOnDemand, async );
    if (!async) return E_INVALIDARG;
    if (!(work = calloc( 1, sizeof(*work) ))) return E_OUTOFMEMORY;
    if (configurationId && !(work->config_id = strdup( configurationId )))
    {
        free( work );
        return E_OUTOFMEMORY;
    }
    return x_async_begin( async, work, (const void *)x_game_save_XGameSaveInitializeProviderAsync, "XGameSaveInitializeProviderAsync", init_provider_async );
}

static HRESULT WINAPI x_game_save_XGameSaveInitializeProviderResult( IXGameSaveImpl3 *iface, XAsyncBlock *async, XGameSaveProviderHandle *provider )
{
    TRACE( "iface %p, async %p, provider %p.\n", iface, async, provider );
    if (!provider) return E_INVALIDARG;
    return x_async_get_result( async, (const void *)x_game_save_XGameSaveInitializeProviderAsync, sizeof(*provider), provider, NULL );
}

static void WINAPI x_game_save_XGameSaveCloseProvider( IXGameSaveImpl3 *iface, XGameSaveProviderHandle provider )
{
    TRACE( "iface %p, provider %p.\n", iface, provider );
    free( provider );
}

static HRESULT WINAPI quota_async_provider( XAsyncOp op, const XAsyncProviderData *data )
{
    switch (op)
    {
    case XAsyncOp_Begin:
        return x_async_schedule( data->async, 0 );
    case XAsyncOp_DoWork:
        x_async_complete( data->async, S_OK, sizeof(INT64) );
        return S_OK;
    case XAsyncOp_GetResult:
        *(INT64 *)data->buffer = GAMESAVE_DEFAULT_QUOTA;
        return S_OK;
    default:
        return S_OK;
    }
}

static HRESULT WINAPI x_game_save_XGameSaveGetRemainingQuota( IXGameSaveImpl3 *iface, XGameSaveProviderHandle provider, INT64 *remainingQuota )
{
    TRACE( "iface %p, provider %p, remainingQuota %p.\n", iface, provider, remainingQuota );
    if (!provider || !remainingQuota) return E_INVALIDARG;
    *remainingQuota = GAMESAVE_DEFAULT_QUOTA;
    return S_OK;
}

static HRESULT WINAPI x_game_save_XGameSaveGetRemainingQuotaAsync( IXGameSaveImpl3 *iface, XGameSaveProviderHandle provider, XAsyncBlock *async )
{
    TRACE( "iface %p, provider %p, async %p.\n", iface, provider, async );
    if (!provider || !async) return E_INVALIDARG;
    return x_async_begin( async, NULL, (const void *)x_game_save_XGameSaveGetRemainingQuotaAsync, "XGameSaveGetRemainingQuotaAsync", quota_async_provider );
}

static HRESULT WINAPI x_game_save_XGameSaveGetRemainingQuotaResult( IXGameSaveImpl3 *iface, XAsyncBlock *async, INT64 *remainingQuota )
{
    TRACE( "iface %p, async %p, remainingQuota %p.\n", iface, async, remainingQuota );
    if (!remainingQuota) return E_INVALIDARG;
    return x_async_get_result( async, (const void *)x_game_save_XGameSaveGetRemainingQuotaAsync, sizeof(*remainingQuota), remainingQuota, NULL );
}

static HRESULT WINAPI x_game_save_XGameSaveDeleteContainer( IXGameSaveImpl3 *iface, XGameSaveProviderHandle provider, const char *containerName )
{
    WCHAR sub[256], path[MAX_PATH];

    TRACE( "iface %p, provider %p, containerName %s.\n", iface, provider, debugstr_a( containerName ) );
    if (!provider || !containerName || !*containerName) return E_INVALIDARG;
    sanitize_component( containerName, sub, ARRAY_SIZE(sub) );
    swprintf( path, ARRAY_SIZE(path), L"%ls\\%ls", provider->root_dir, sub );
    delete_dir_contents( path );
    return S_OK;
}

struct delete_container_work
{
    WCHAR path[MAX_PATH];
};

static HRESULT WINAPI delete_container_async( XAsyncOp op, const XAsyncProviderData *data )
{
    struct delete_container_work *work = data->context;

    switch (op)
    {
    case XAsyncOp_Begin:
        return x_async_schedule( data->async, 0 );
    case XAsyncOp_DoWork:
        delete_dir_contents( work->path );
        x_async_complete( data->async, S_OK, 0 );
        return S_OK;
    case XAsyncOp_Cleanup:
        free( work );
        return S_OK;
    default:
        return S_OK;
    }
}

static HRESULT WINAPI x_game_save_XGameSaveDeleteContainerAsync( IXGameSaveImpl3 *iface, XGameSaveProviderHandle provider, const char *containerName, XAsyncBlock *async )
{
    struct delete_container_work *work;
    WCHAR sub[256];

    TRACE( "iface %p, provider %p, containerName %s, async %p.\n", iface, provider, debugstr_a( containerName ), async );
    if (!provider || !containerName || !*containerName || !async) return E_INVALIDARG;
    if (!(work = calloc( 1, sizeof(*work) ))) return E_OUTOFMEMORY;
    sanitize_component( containerName, sub, ARRAY_SIZE(sub) );
    swprintf( work->path, ARRAY_SIZE(work->path), L"%ls\\%ls", provider->root_dir, sub );
    return x_async_begin( async, work, (const void *)x_game_save_XGameSaveDeleteContainerAsync, "XGameSaveDeleteContainerAsync", delete_container_async );
}

static HRESULT WINAPI x_game_save_XGameSaveDeleteContainerResult( IXGameSaveImpl3 *iface, XAsyncBlock *async )
{
    TRACE( "iface %p, async %p.\n", iface, async );
    return x_async_get_result( async, (const void *)x_game_save_XGameSaveDeleteContainerAsync, 0, NULL, NULL );
}

static HRESULT WINAPI x_game_save_XGameSaveGetContainerInfo( IXGameSaveImpl3 *iface, XGameSaveProviderHandle provider, const char *containerName, void *context, XGameSaveContainerInfoCallback *callback )
{
    WCHAR sub[256], path[MAX_PATH];
    XGameSaveContainerInfo info;
    DWORD attrs;

    TRACE( "iface %p, provider %p, containerName %s, context %p, callback %p.\n", iface, provider, debugstr_a( containerName ), context, callback );
    if (!provider || !containerName || !*containerName || !callback) return E_INVALIDARG;
    sanitize_component( containerName, sub, ARRAY_SIZE(sub) );
    swprintf( path, ARRAY_SIZE(path), L"%ls\\%ls", provider->root_dir, sub );
    attrs = GetFileAttributesW( path );
    if (attrs == INVALID_FILE_ATTRIBUTES || !(attrs & FILE_ATTRIBUTE_DIRECTORY))
        return E_GS_BLOB_NOT_FOUND;

    memset( &info, 0, sizeof(info) );
    info.name = containerName;
    info.displayName = containerName;
    compute_container_stats( path, &info.blobCount, &info.totalSize, &info.lastModifiedTime );
    info.needsSync = FALSE;
    callback( &info, context );
    return S_OK;
}

static HRESULT WINAPI x_game_save_XGameSaveEnumerateContainerInfoByName( IXGameSaveImpl3 *iface, XGameSaveProviderHandle provider, const char *containerNamePrefix, void *context, XGameSaveContainerInfoCallback *callback )
{
    WCHAR pattern[MAX_PATH], path[MAX_PATH];
    WIN32_FIND_DATAW fd;
    size_t prefix_len;
    HANDLE h;

    TRACE( "iface %p, provider %p, containerNamePrefix %s, context %p, callback %p.\n", iface, provider, debugstr_a( containerNamePrefix ), context, callback );
    if (!provider || !callback) return E_INVALIDARG;

    prefix_len = containerNamePrefix ? strlen( containerNamePrefix ) : 0;
    swprintf( pattern, ARRAY_SIZE(pattern), L"%ls\\*", provider->root_dir );
    h = FindFirstFileW( pattern, &fd );
    if (h == INVALID_HANDLE_VALUE) return S_OK;

    do
    {
        char name_utf8[256];
        XGameSaveContainerInfo info;

        if (!(fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY)) continue;
        if (!wcscmp( fd.cFileName, L"." ) || !wcscmp( fd.cFileName, L".." )) continue;
        WideCharToMultiByte( CP_UTF8, 0, fd.cFileName, -1, name_utf8, sizeof(name_utf8), NULL, NULL );
        if (prefix_len && _strnicmp( name_utf8, containerNamePrefix, prefix_len )) continue;

        swprintf( path, ARRAY_SIZE(path), L"%ls\\%ls", provider->root_dir, fd.cFileName );
        memset( &info, 0, sizeof(info) );
        info.name = name_utf8;
        info.displayName = name_utf8;
        compute_container_stats( path, &info.blobCount, &info.totalSize, &info.lastModifiedTime );
        info.needsSync = FALSE;
        if (!callback( &info, context )) break;
    } while (FindNextFileW( h, &fd ));

    FindClose( h );
    return S_OK;
}

static HRESULT WINAPI x_game_save_XGameSaveEnumerateContainerInfo( IXGameSaveImpl3 *iface, XGameSaveProviderHandle provider, void *context, XGameSaveContainerInfoCallback *callback )
{
    return x_game_save_XGameSaveEnumerateContainerInfoByName( iface, provider, NULL, context, callback );
}

static HRESULT WINAPI x_game_save_XGameSaveCreateContainer( IXGameSaveImpl3 *iface, XGameSaveProviderHandle provider, const char *containerName, XGameSaveContainerHandle *containerContext )
{
    struct XGameSaveContainer *c;
    WCHAR sub[256];

    TRACE( "iface %p, provider %p, containerName %s, containerContext %p.\n", iface, provider, debugstr_a( containerName ), containerContext );
    if (!provider || !containerName || !*containerName || !containerContext) return E_INVALIDARG;
    if (!(c = calloc( 1, sizeof(*c) ))) return E_OUTOFMEMORY;
    lstrcpynA( c->name, containerName, sizeof(c->name) );
    sanitize_component( containerName, sub, ARRAY_SIZE(sub) );
    swprintf( c->dir, ARRAY_SIZE(c->dir), L"%ls\\%ls", provider->root_dir, sub );
    create_dir_recursive( c->dir );
    *containerContext = c;
    return S_OK;
}

static void WINAPI x_game_save_XGameSaveCloseContainer( IXGameSaveImpl3 *iface, XGameSaveContainerHandle context )
{
    TRACE( "iface %p, context %p.\n", iface, context );
    free( context );
}

static HRESULT WINAPI x_game_save_XGameSaveEnumerateBlobInfoByName( IXGameSaveImpl3 *iface, XGameSaveContainerHandle container, const char *blobNamePrefix, void *context, XGameSaveBlobInfoCallback *callback )
{
    WCHAR pattern[MAX_PATH];
    WIN32_FIND_DATAW fd;
    size_t prefix_len;
    HANDLE h;

    TRACE( "iface %p, container %p, blobNamePrefix %s, context %p, callback %p.\n", iface, container, debugstr_a( blobNamePrefix ), context, callback );
    if (!container || !callback) return E_INVALIDARG;

    prefix_len = blobNamePrefix ? strlen( blobNamePrefix ) : 0;
    swprintf( pattern, ARRAY_SIZE(pattern), L"%ls\\*", container->dir );
    h = FindFirstFileW( pattern, &fd );
    if (h == INVALID_HANDLE_VALUE) return S_OK;

    do
    {
        char name_utf8[256];
        XGameSaveBlobInfo info;

        if (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) continue;
        WideCharToMultiByte( CP_UTF8, 0, fd.cFileName, -1, name_utf8, sizeof(name_utf8), NULL, NULL );
        if (prefix_len && _strnicmp( name_utf8, blobNamePrefix, prefix_len )) continue;

        info.name = name_utf8;
        info.size = fd.nFileSizeLow;
        if (!callback( &info, context )) break;
    } while (FindNextFileW( h, &fd ));

    FindClose( h );
    return S_OK;
}

static HRESULT WINAPI x_game_save_XGameSaveEnumerateBlobInfo( IXGameSaveImpl3 *iface, XGameSaveContainerHandle container, void *context, XGameSaveBlobInfoCallback *callback )
{
    return x_game_save_XGameSaveEnumerateBlobInfoByName( iface, container, NULL, context, callback );
}

struct loaded_blob
{
    char *name;
    UINT8 *data;
    UINT32 size;
};

struct loaded_blob_list
{
    UINT32 count;
    struct loaded_blob *items;
    SIZE_T packed_size;
};

static void free_loaded_blobs( struct loaded_blob_list *list )
{
    UINT32 i;
    for (i = 0; i < list->count; i++)
    {
        free( list->items[i].name );
        free( list->items[i].data );
    }
    free( list->items );
    memset( list, 0, sizeof(*list) );
}

static BOOL load_single_blob( const WCHAR *dir, const char *name, struct loaded_blob *out )
{
    WCHAR sub[256], path[MAX_PATH];
    LARGE_INTEGER sz;
    HANDLE f;
    DWORD rd = 0;

    sanitize_component( name, sub, ARRAY_SIZE(sub) );
    swprintf( path, ARRAY_SIZE(path), L"%ls\\%ls", dir, sub );
    f = CreateFileW( path, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL );
    if (f == INVALID_HANDLE_VALUE) return FALSE;
    if (!GetFileSizeEx( f, &sz ) || sz.QuadPart > 64 * 1024 * 1024)
    {
        CloseHandle( f );
        return FALSE;
    }
    out->size = (UINT32)sz.QuadPart;
    out->name = strdup( name );
    out->data = out->size ? malloc( out->size ) : malloc( 1 );
    if (!out->name || !out->data)
    {
        free( out->name );
        free( out->data );
        CloseHandle( f );
        return FALSE;
    }
    if (out->size && (!ReadFile( f, out->data, out->size, &rd, NULL ) || rd != out->size))
    {
        free( out->name );
        free( out->data );
        CloseHandle( f );
        return FALSE;
    }
    CloseHandle( f );
    return TRUE;
}

static HRESULT load_blobs_from_container( const WCHAR *dir, const char *const *names, UINT32 name_count, struct loaded_blob_list *out )
{
    UINT32 cap = 0, i;
    SIZE_T needed;

    memset( out, 0, sizeof(*out) );

    if (names && name_count > 0)
    {
        out->items = calloc( name_count, sizeof(*out->items) );
        if (!out->items) return E_OUTOFMEMORY;
        for (i = 0; i < name_count; i++)
        {
            if (names[i] && load_single_blob( dir, names[i], &out->items[out->count] ))
                out->count++;
        }
        if (!out->count)
        {
            free_loaded_blobs( out );
            return E_GS_BLOB_NOT_FOUND;
        }
    }
    else
    {
        WCHAR pattern[MAX_PATH];
        WIN32_FIND_DATAW fd;
        HANDLE h;

        swprintf( pattern, ARRAY_SIZE(pattern), L"%ls\\*", dir );
        h = FindFirstFileW( pattern, &fd );
        if (h != INVALID_HANDLE_VALUE)
        {
            do
            {
                char name_utf8[256];
                if (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) continue;
                WideCharToMultiByte( CP_UTF8, 0, fd.cFileName, -1, name_utf8, sizeof(name_utf8), NULL, NULL );
                if (out->count == cap)
                {
                    UINT32 new_cap = cap ? cap * 2 : 8;
                    struct loaded_blob *tmp = realloc( out->items, new_cap * sizeof(*tmp) );
                    if (!tmp) { FindClose( h ); free_loaded_blobs( out ); return E_OUTOFMEMORY; }
                    out->items = tmp;
                    cap = new_cap;
                }
                if (load_single_blob( dir, name_utf8, &out->items[out->count] ))
                    out->count++;
            } while (FindNextFileW( h, &fd ));
            FindClose( h );
        }
    }

    needed = out->count * sizeof(XGameSaveBlob);
    for (i = 0; i < out->count; i++)
    {
        needed += strlen( out->items[i].name ) + 1;
        needed = (needed + 7) & ~(SIZE_T)7;
        needed += out->items[i].size;
        needed = (needed + 7) & ~(SIZE_T)7;
    }
    out->packed_size = needed;
    return S_OK;
}

static HRESULT pack_loaded_blobs( const struct loaded_blob_list *list, SIZE_T blobs_size, XGameSaveBlob *blob_data, UINT32 *count_out )
{
    UINT8 *cursor;
    UINT32 i;

    if (blobs_size < list->packed_size) return E_GS_PROVIDED_BUFFER_TOO_SMALL;
    if (list->count && !blob_data) return E_INVALIDARG;

    cursor = (UINT8 *)(blob_data + list->count);
    for (i = 0; i < list->count; i++)
    {
        size_t name_len = strlen( list->items[i].name ) + 1;
        blob_data[i].info.name = (const char *)cursor;
        blob_data[i].info.size = list->items[i].size;
        memcpy( cursor, list->items[i].name, name_len );
        cursor += name_len;
        cursor = (UINT8 *)(((UINT_PTR)cursor + 7) & ~(UINT_PTR)7);

        blob_data[i].data = cursor;
        if (list->items[i].size)
            memcpy( cursor, list->items[i].data, list->items[i].size );
        cursor += list->items[i].size;
        cursor = (UINT8 *)(((UINT_PTR)cursor + 7) & ~(UINT_PTR)7);
    }
    if (count_out) *count_out = list->count;
    return S_OK;
}

static HRESULT WINAPI x_game_save_XGameSaveReadBlobData( IXGameSaveImpl3 *iface, XGameSaveContainerHandle container, const char **blobNames, UINT32 *countOfBlobs, SIZE_T blobsSize, XGameSaveBlob *blobData )
{
    struct loaded_blob_list list;
    UINT32 req_count;
    HRESULT hr;

    TRACE( "iface %p, container %p, blobNames %p, countOfBlobs %p, blobsSize %Iu, blobData %p.\n", iface, container, blobNames, countOfBlobs, blobsSize, blobData );
    if (!container || !countOfBlobs) return E_INVALIDARG;

    req_count = *countOfBlobs;
    hr = load_blobs_from_container( container->dir, blobNames, req_count, &list );
    if (FAILED(hr))
    {
        *countOfBlobs = 0;
        return hr;
    }
    hr = pack_loaded_blobs( &list, blobsSize, blobData, countOfBlobs );
    free_loaded_blobs( &list );
    return hr;
}

struct read_blobs_work
{
    WCHAR dir[MAX_PATH];
    UINT32 req_count;
    char **req_names;
    struct loaded_blob_list list;
};

static HRESULT WINAPI read_blobs_async( XAsyncOp op, const XAsyncProviderData *data )
{
    struct read_blobs_work *work = data->context;
    UINT32 i;
    HRESULT hr;

    switch (op)
    {
    case XAsyncOp_Begin:
        return x_async_schedule( data->async, 0 );
    case XAsyncOp_DoWork:
        hr = load_blobs_from_container( work->dir, (const char *const *)work->req_names, work->req_count, &work->list );
        x_async_complete( data->async, hr, SUCCEEDED(hr) ? work->list.packed_size : 0 );
        return hr;
    case XAsyncOp_GetResult:
        return pack_loaded_blobs( &work->list, data->bufferSize, data->buffer, NULL );
    case XAsyncOp_Cleanup:
        free_loaded_blobs( &work->list );
        for (i = 0; i < work->req_count; i++) free( work->req_names[i] );
        free( work->req_names );
        free( work );
        return S_OK;
    default:
        return S_OK;
    }
}

static HRESULT WINAPI x_game_save_XGameSaveReadBlobDataAsync( IXGameSaveImpl3 *iface, XGameSaveContainerHandle container, const char **blobNames, UINT32 countOfBlobs, XAsyncBlock *async )
{
    struct read_blobs_work *work;
    UINT32 i;

    TRACE( "iface %p, container %p, blobNames %p, countOfBlobs %u, async %p.\n", iface, container, blobNames, countOfBlobs, async );
    if (!container || !async) return E_INVALIDARG;
    if (!(work = calloc( 1, sizeof(*work) ))) return E_OUTOFMEMORY;
    lstrcpynW( work->dir, container->dir, ARRAY_SIZE(work->dir) );
    if (blobNames && countOfBlobs > 0)
    {
        work->req_names = calloc( countOfBlobs, sizeof(*work->req_names) );
        if (!work->req_names) { free( work ); return E_OUTOFMEMORY; }
        work->req_count = countOfBlobs;
        for (i = 0; i < countOfBlobs; i++)
            work->req_names[i] = blobNames[i] ? strdup( blobNames[i] ) : NULL;
    }
    return x_async_begin( async, work, (const void *)x_game_save_XGameSaveReadBlobDataAsync, "XGameSaveReadBlobDataAsync", read_blobs_async );
}

static HRESULT WINAPI x_game_save_XGameSaveReadBlobDataResult( IXGameSaveImpl3 *iface, XAsyncBlock *async, SIZE_T blobsSize, XGameSaveBlob *blobData, UINT32 *countOfBlobs )
{
    SIZE_T needed = 0;
    HRESULT hr;

    TRACE( "iface %p, async %p, blobsSize %Iu, blobData %p, countOfBlobs %p.\n", iface, async, blobsSize, blobData, countOfBlobs );
    if (countOfBlobs) *countOfBlobs = 0;
    if (FAILED(hr = x_async_get_result_size( async, &needed ))) return hr;
    if (needed == 0)
    {
        return x_async_get_result( async, (const void *)x_game_save_XGameSaveReadBlobDataAsync, 0, NULL, NULL );
    }
    if (blobsSize < needed) return E_GS_PROVIDED_BUFFER_TOO_SMALL;
    if (FAILED(hr = x_async_get_result( async, (const void *)x_game_save_XGameSaveReadBlobDataAsync, blobsSize, blobData, NULL )))
        return hr;

    /* Count packed entries: blobData[0].info.name points right past the XGameSaveBlob array. */
    if (countOfBlobs && blobData && blobData[0].info.name)
    {
        UINT_PTR base = (UINT_PTR)blobData;
        UINT_PTR first_str = (UINT_PTR)blobData[0].info.name;
        if (first_str > base)
            *countOfBlobs = (UINT32)((first_str - base) / sizeof(XGameSaveBlob));
    }
    return S_OK;
}

static HRESULT WINAPI x_game_save_XGameSaveCreateUpdate( IXGameSaveImpl3 *iface, XGameSaveContainerHandle container, const char *containerDisplayName, XGameSaveUpdateHandle *updateContext )
{
    struct XGameSaveUpdate *u;

    TRACE( "iface %p, container %p, containerDisplayName %s, updateContext %p.\n", iface, container, debugstr_a( containerDisplayName ), updateContext );
    if (!container || !updateContext) return E_INVALIDARG;
    if (!(u = calloc( 1, sizeof(*u) ))) return E_OUTOFMEMORY;
    lstrcpynW( u->container_dir, container->dir, ARRAY_SIZE(u->container_dir) );
    *updateContext = u;
    return S_OK;
}

static void WINAPI x_game_save_XGameSaveCloseUpdate( IXGameSaveImpl3 *iface, XGameSaveUpdateHandle context )
{
    struct save_op *op, *next;

    TRACE( "iface %p, context %p.\n", iface, context );
    if (!context) return;
    for (op = context->head; op; op = next)
    {
        next = op->next;
        free( op->blob_name );
        free( op->data );
        free( op );
    }
    free( context );
}

static HRESULT enqueue_save_op( XGameSaveUpdateHandle u, const char *blob_name, BOOL is_delete, const UINT8 *data, SIZE_T size )
{
    struct save_op *op;

    if (!u || !blob_name || !*blob_name) return E_INVALIDARG;
    if (!(op = calloc( 1, sizeof(*op) ))) return E_OUTOFMEMORY;
    if (!(op->blob_name = strdup( blob_name ))) { free( op ); return E_OUTOFMEMORY; }
    op->is_delete = is_delete;
    op->size = size;
    if (!is_delete && size > 0)
    {
        if (!data || !(op->data = malloc( size )))
        {
            free( op->blob_name );
            free( op );
            return data ? E_OUTOFMEMORY : E_INVALIDARG;
        }
        memcpy( op->data, data, size );
    }
    if (u->tail) u->tail->next = op;
    else u->head = op;
    u->tail = op;
    return S_OK;
}

static HRESULT WINAPI x_game_save_XGameSaveSubmitBlobWrite( IXGameSaveImpl3 *iface, XGameSaveUpdateHandle updateContext, const char *blobName, UINT8 *data, SIZE_T byteCount )
{
    TRACE( "iface %p, updateContext %p, blobName %s, data %p, byteCount %Iu.\n", iface, updateContext, debugstr_a( blobName ), data, byteCount );
    return enqueue_save_op( updateContext, blobName, FALSE, data, byteCount );
}

static HRESULT WINAPI x_game_save_XGameSaveSubmitBlobDelete( IXGameSaveImpl3 *iface, XGameSaveUpdateHandle updateContext, const char *blobName )
{
    TRACE( "iface %p, updateContext %p, blobName %s.\n", iface, updateContext, debugstr_a( blobName ) );
    return enqueue_save_op( updateContext, blobName, TRUE, NULL, 0 );
}

static HRESULT apply_save_update( XGameSaveUpdateHandle u )
{
    struct save_op *op;

    if (!u) return E_INVALIDARG;
    create_dir_recursive( u->container_dir );

    for (op = u->head; op; op = op->next)
    {
        WCHAR sub[256], path[MAX_PATH];
        sanitize_component( op->blob_name, sub, ARRAY_SIZE(sub) );
        swprintf( path, ARRAY_SIZE(path), L"%ls\\%ls", u->container_dir, sub );

        if (op->is_delete)
        {
            DeleteFileW( path );
        }
        else
        {
            HANDLE f = CreateFileW( path, GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL );
            if (f == INVALID_HANDLE_VALUE) return HRESULT_FROM_WIN32( GetLastError() );
            if (op->size > 0)
            {
                DWORD written = 0;
                if (!WriteFile( f, op->data, (DWORD)op->size, &written, NULL ) || written != op->size)
                {
                    DWORD err = GetLastError();
                    CloseHandle( f );
                    return HRESULT_FROM_WIN32( err );
                }
            }
            CloseHandle( f );
        }
    }
    return S_OK;
}

static HRESULT WINAPI x_game_save_XGameSaveSubmitUpdate( IXGameSaveImpl3 *iface, XGameSaveUpdateHandle updateContext )
{
    TRACE( "iface %p, updateContext %p.\n", iface, updateContext );
    return apply_save_update( updateContext );
}

static HRESULT WINAPI submit_update_async( XAsyncOp op, const XAsyncProviderData *data )
{
    XGameSaveUpdateHandle u = data->context;
    HRESULT hr;

    switch (op)
    {
    case XAsyncOp_Begin:
        return x_async_schedule( data->async, 0 );
    case XAsyncOp_DoWork:
        hr = apply_save_update( u );
        x_async_complete( data->async, hr, 0 );
        return hr;
    default:
        return S_OK;
    }
}

static HRESULT WINAPI x_game_save_XGameSaveSubmitUpdateAsync( IXGameSaveImpl3 *iface, XGameSaveUpdateHandle updateContext, XAsyncBlock *async )
{
    TRACE( "iface %p, updateContext %p, async %p.\n", iface, updateContext, async );
    if (!updateContext || !async) return E_INVALIDARG;
    return x_async_begin( async, updateContext, (const void *)x_game_save_XGameSaveSubmitUpdateAsync, "XGameSaveSubmitUpdateAsync", submit_update_async );
}

static HRESULT WINAPI x_game_save_XGameSaveSubmitUpdateResult( IXGameSaveImpl3 *iface, XAsyncBlock *async )
{
    TRACE( "iface %p, async %p.\n", iface, async );
    return x_async_get_result( async, (const void *)x_game_save_XGameSaveSubmitUpdateAsync, 0, NULL, NULL );
}

struct save_folder_work
{
    char folder[MAX_PATH];
};

static HRESULT WINAPI save_folder_async( XAsyncOp op, const XAsyncProviderData *data )
{
    struct save_folder_work *work = data->context;
    size_t len;

    switch (op)
    {
    case XAsyncOp_Begin:
        return x_async_schedule( data->async, 0 );
    case XAsyncOp_DoWork:
        len = strlen( work->folder ) + 1;
        x_async_complete( data->async, S_OK, len );
        return S_OK;
    case XAsyncOp_GetResult:
        len = strlen( work->folder ) + 1;
        if (data->bufferSize < len) return E_GS_PROVIDED_BUFFER_TOO_SMALL;
        memcpy( data->buffer, work->folder, len );
        return S_OK;
    case XAsyncOp_Cleanup:
        free( work );
        return S_OK;
    default:
        return S_OK;
    }
}

static HRESULT WINAPI x_game_save_XGameSaveFilesGetFolderWithUiAsync( IXGameSaveImpl3 *iface, XUserHandle requestingUser, const char *configurationId, XAsyncBlock *async )
{
    struct save_folder_work *work;
    WCHAR root[MAX_PATH];

    TRACE( "iface %p, requestingUser %p, configurationId %s, async %p.\n", iface, requestingUser, debugstr_a( configurationId ), async );
    if (!async) return E_INVALIDARG;
    if (!(work = calloc( 1, sizeof(*work) ))) return E_OUTOFMEMORY;
    build_provider_root( configurationId, root, ARRAY_SIZE(root) );
    WideCharToMultiByte( CP_UTF8, 0, root, -1, work->folder, sizeof(work->folder), NULL, NULL );
    return x_async_begin( async, work, (const void *)x_game_save_XGameSaveFilesGetFolderWithUiAsync, "XGameSaveFilesGetFolderWithUiAsync", save_folder_async );
}

static HRESULT WINAPI x_game_save_XGameSaveFilesGetFolderWithUiResult( IXGameSaveImpl3 *iface, XAsyncBlock *async, SIZE_T folderSize, char *folderResult )
{
    TRACE( "iface %p, async %p, folderSize %Iu, folderResult %p.\n", iface, async, folderSize, folderResult );
    if (!folderResult || !folderSize) return E_INVALIDARG;
    return x_async_get_result( async, (const void *)x_game_save_XGameSaveFilesGetFolderWithUiAsync, folderSize, folderResult, NULL );
}

static HRESULT WINAPI x_game_save_XGameSaveFilesGetRemainingQuota( IXGameSaveImpl3 *iface, XUserHandle userContext, const char *configurationId, INT64 *remainingQuota )
{
    TRACE( "iface %p, userContext %p, configurationId %s, remainingQuota %p.\n", iface, userContext, debugstr_a( configurationId ), remainingQuota );
    if (!remainingQuota) return E_INVALIDARG;
    *remainingQuota = GAMESAVE_DEFAULT_QUOTA;
    return S_OK;
}

static const struct IXGameSaveImpl3Vtbl x_game_save_vtbl =
{
    x_game_save_QueryInterface,
    x_game_save_AddRef,
    x_game_save_Release,
    /* IXGameSaveImpl methods */
    x_game_save_XGameSaveInitializeProvider,
    x_game_save_XGameSaveInitializeProviderAsync,
    x_game_save_XGameSaveInitializeProviderResult,
    x_game_save_XGameSaveCloseProvider,
    x_game_save_XGameSaveGetRemainingQuota,
    x_game_save_XGameSaveGetRemainingQuotaAsync,
    x_game_save_XGameSaveGetRemainingQuotaResult,
    x_game_save_XGameSaveDeleteContainer,
    x_game_save_XGameSaveDeleteContainerAsync,
    x_game_save_XGameSaveDeleteContainerResult,
    x_game_save_XGameSaveGetContainerInfo,
    x_game_save_XGameSaveEnumerateContainerInfo,
    x_game_save_XGameSaveEnumerateContainerInfoByName,
    x_game_save_XGameSaveCreateContainer,
    x_game_save_XGameSaveCloseContainer,
    x_game_save_XGameSaveEnumerateBlobInfo,
    x_game_save_XGameSaveEnumerateBlobInfoByName,
    x_game_save_XGameSaveReadBlobData,
    x_game_save_XGameSaveReadBlobDataAsync,
    x_game_save_XGameSaveReadBlobDataResult,
    x_game_save_XGameSaveCreateUpdate,
    x_game_save_XGameSaveCloseUpdate,
    x_game_save_XGameSaveSubmitBlobWrite,
    x_game_save_XGameSaveSubmitBlobDelete,
    x_game_save_XGameSaveSubmitUpdate,
    x_game_save_XGameSaveSubmitUpdateAsync,
    x_game_save_XGameSaveSubmitUpdateResult,
    /* IXGameSaveImpl2 methods */
    x_game_save_XGameSaveFilesGetFolderWithUiAsync,
    x_game_save_XGameSaveFilesGetFolderWithUiResult,
    x_game_save_XGameSaveFilesGetRemainingQuota,
};

static struct x_game_save x_game_save =
{
    {&x_game_save_vtbl},
    0,
};

IXGameSaveImpl *x_game_save_impl = (IXGameSaveImpl *)&x_game_save.IXGameSaveImpl3_iface;
