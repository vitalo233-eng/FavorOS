/*
 * FavorOS WinRT Windows.Security.Authentication.Web.Core (WebAccountManager)
 *
 * Implements WebAuthenticationCoreManager + WebTokenRequest + WebAccountProvider +
 * WebTokenRequestResult backed by Windows Credential Manager (advapi32) so
 * Microsoft Account / Xbox Live apps can discover the MSA provider, read cached
 * tokens silently, and fall back cleanly to interactive WebView2/OAuth2 sign-in.
 *
 * This library is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 */

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define COBJMACROS
#define WIDL_using_Windows_Foundation
#define WIDL_using_Windows_Foundation_Collections
#define WIDL_using_Windows_Security_Credentials
#define WIDL_using_Windows_Security_Authentication_Web_Core

#define WIN32_NO_STATUS
#include "windef.h"
#include "winbase.h"
#undef WIN32_NO_STATUS
#include "ntstatus.h"
#include "wincred.h"
#include "winstring.h"
#include "initguid.h"
#include "activation.h"
#include "windows.security.authentication.web.core.h"
#include "wine/debug.h"
#include "unixlib.h"

WINE_DEFAULT_DEBUG_CHANNEL(wam);

/* ==================== xodus-service Client Helpers ==================== */

#define XODUS_MSG_MSA_TOKEN_REQ 3
#define XODUS_MSG_XBL_USER_REQ  5
#define XODUS_MSG_XBL_TOKEN_REQ 7
#define XODUS_MSG_WAM_TOKEN_REQ 9
#define XODUS_MSG_XSTS_RP_REQ   11

static BOOL g_unix_inited = FALSE;

BOOL WINAPI DllMain( HINSTANCE hinst, DWORD reason, void *reserved )
{
    if (reason == DLL_PROCESS_ATTACH)
    {
        DisableThreadLibraryCalls( hinst );
        if (!__wine_init_unix_call())
            g_unix_inited = TRUE;
    }
    return TRUE;
}

HRESULT WINAPI FavorXodusRequest( UINT32 type, const char *req_xml, char **resp_xml )
{
    struct wam_xodus_params params;
    UINT32 len = 0;
    NTSTATUS status;
    char *buf;

    if (!resp_xml) return E_POINTER;
    *resp_xml = NULL;
    if (!g_unix_inited)
    {
        if (!__wine_init_unix_call()) g_unix_inited = TRUE;
        else return E_FAIL;
    }
    if (!(buf = malloc( 0x10001 ))) return E_OUTOFMEMORY;
    params.type = type;
    params.request = req_xml ? req_xml : "";
    params.request_len = req_xml ? (UINT32)strlen( req_xml ) : 0;
    params.response = buf;
    params.response_size = 0x10001;
    params.response_len = &len;

    if ((status = WINE_UNIX_CALL( unix_wam_xodus_call, &params )))
    {
        TRACE( "xodus-service call %u failed status %#lx\n", type, status );
        free( buf );
        return HRESULT_FROM_NT( status );
    }
    buf[len] = 0;
    *resp_xml = buf;
    return S_OK;
}

void WINAPI FavorXodusFree( void *ptr )
{
    free( ptr );
}

HRESULT WINAPI FavorXodusReadFile( const char *unix_path, BYTE **data_out, UINT32 *size_out )
{
    struct wam_read_file_params params;
    UINT32 needed = 0;
    NTSTATUS status;
    BYTE *buf;

    if (!unix_path || !data_out || !size_out) return E_POINTER;
    *data_out = NULL;
    *size_out = 0;
    if (!g_unix_inited)
    {
        if (!__wine_init_unix_call()) g_unix_inited = TRUE;
        else return E_FAIL;
    }
    params.path = unix_path;
    params.buffer = NULL;
    params.buffer_size = 0;
    params.bytes_read = &needed;
    status = WINE_UNIX_CALL( unix_wam_read_file, &params );
    if (status != STATUS_BUFFER_TOO_SMALL || !needed) return E_FAIL;
    if (!(buf = malloc( needed ))) return E_OUTOFMEMORY;
    params.buffer = buf;
    params.buffer_size = needed;
    params.bytes_read = &needed;
    status = WINE_UNIX_CALL( unix_wam_read_file, &params );
    if (status != STATUS_SUCCESS)
    {
        free( buf );
        return E_FAIL;
    }
    *data_out = buf;
    *size_out = needed;
    return S_OK;
}

static char *wam_xml_tag( const char *xml, const char *tag )
{
    char open[64], close[64], empty[64];
    const char *start, *end;
    char *out, *dst;
    size_t len;

    if (!xml) return NULL;
    snprintf( open, sizeof(open), "<%s>", tag );
    snprintf( close, sizeof(close), "</%s>", tag );
    snprintf( empty, sizeof(empty), "<%s/>", tag );
    if (strstr( xml, empty )) return strdup( "" );
    if (!(start = strstr( xml, open ))) return NULL;
    start += strlen( open );
    if (!(end = strstr( start, close ))) return NULL;
    len = (size_t)(end - start);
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

static char *wam_xml_escape( const char *str )
{
    size_t len = 0;
    const char *p;
    char *out, *dst;
    if (!str) return strdup( "" );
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

static char *wam_hstring_to_utf8( HSTRING hs )
{
    const WCHAR *w;
    UINT32 wlen = 0;
    int n;
    char *s;
    if (!hs) return strdup( "" );
    w = WindowsGetStringRawBuffer( hs, &wlen );
    if (!w || !wlen) return strdup( "" );
    n = WideCharToMultiByte( CP_UTF8, 0, w, (int)wlen, NULL, 0, NULL, NULL );
    if (n <= 0 || !(s = malloc( n + 1 ))) return strdup( "" );
    WideCharToMultiByte( CP_UTF8, 0, w, (int)wlen, s, n, NULL, NULL );
    s[n] = 0;
    return s;
}

static HRESULT wam_utf8_to_hstring( const char *s, HSTRING *out )
{
    int n;
    WCHAR *w;
    HRESULT hr;
    if (!out) return E_POINTER;
    *out = NULL;
    if (!s || !*s) return S_OK;
    n = MultiByteToWideChar( CP_UTF8, 0, s, -1, NULL, 0 );
    if (n <= 1) return S_OK;
    if (!(w = malloc( n * sizeof(WCHAR) ))) return E_OUTOFMEMORY;
    MultiByteToWideChar( CP_UTF8, 0, s, -1, w, n );
    hr = WindowsCreateString( w, (UINT32)(n - 1), out );
    free( w );
    return hr;
}

static BOOL wam_xodus_get_user( char **xuid_out, char **gamertag_out, char **uhs_out )
{
    char *resp = NULL, *xuid, *gt, *uhs;
    if (xuid_out) *xuid_out = NULL;
    if (gamertag_out) *gamertag_out = NULL;
    if (uhs_out) *uhs_out = NULL;
    if (FAILED( FavorXodusRequest( XODUS_MSG_XBL_USER_REQ, "", &resp ) ) || !resp || !*resp)
    {
        free( resp );
        return FALSE;
    }
    xuid = wam_xml_tag( resp, "Xuid" );
    gt = wam_xml_tag( resp, "Gamertag" );
    uhs = wam_xml_tag( resp, "UserHash" );
    free( resp );
    if (!xuid || !*xuid)
    {
        free( xuid ); free( gt ); free( uhs );
        return FALSE;
    }
    if (xuid_out) *xuid_out = xuid; else free( xuid );
    if (gamertag_out) *gamertag_out = (gt && *gt) ? gt : strdup( "XboxUser" ); else free( gt );
    if (uhs_out) *uhs_out = uhs ? uhs : strdup( "" ); else free( uhs );
    return TRUE;
}

/* ==================== WebAccountProvider ==================== */

DEFINE_GUID( IID_IWebAccountProvider2_local, 0x4a01eb05, 0x4e42, 0x41d4, 0xb5, 0x18, 0xe0, 0x08, 0xa5, 0x16, 0x36, 0x14 );
DEFINE_GUID( IID_IWebAccountProvider3_local, 0xda1c518b, 0x970d, 0x4d49, 0x82, 0x5c, 0xf2, 0x70, 0x6f, 0x8c, 0xa7, 0xfe );
DEFINE_GUID( IID_IWebAccountProvider4_local, 0x718fd8db, 0xe796, 0x4210, 0xb7, 0x4e, 0x84, 0xd2, 0x98, 0x94, 0xb0, 0x80 );

typedef struct IWebAccountProvider2_local IWebAccountProvider2_local;
typedef struct IWebAccountProvider2_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebAccountProvider2_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebAccountProvider2_local *);
    ULONG (WINAPI *Release)(IWebAccountProvider2_local *);
    HRESULT (WINAPI *GetIids)(IWebAccountProvider2_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebAccountProvider2_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebAccountProvider2_local *, TrustLevel *);
    HRESULT (WINAPI *get_DisplayPurpose)(IWebAccountProvider2_local *, HSTRING *);
    HRESULT (WINAPI *get_Authority)(IWebAccountProvider2_local *, HSTRING *);
} IWebAccountProvider2_localVtbl;
struct IWebAccountProvider2_local { const IWebAccountProvider2_localVtbl *lpVtbl; };

typedef struct IWebAccountProvider3_local IWebAccountProvider3_local;
typedef struct IWebAccountProvider3_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebAccountProvider3_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebAccountProvider3_local *);
    ULONG (WINAPI *Release)(IWebAccountProvider3_local *);
    HRESULT (WINAPI *GetIids)(IWebAccountProvider3_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebAccountProvider3_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebAccountProvider3_local *, TrustLevel *);
    HRESULT (WINAPI *get_User)(IWebAccountProvider3_local *, IInspectable **);
} IWebAccountProvider3_localVtbl;
struct IWebAccountProvider3_local { const IWebAccountProvider3_localVtbl *lpVtbl; };

typedef struct IWebAccountProvider4_local IWebAccountProvider4_local;
typedef struct IWebAccountProvider4_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebAccountProvider4_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebAccountProvider4_local *);
    ULONG (WINAPI *Release)(IWebAccountProvider4_local *);
    HRESULT (WINAPI *GetIids)(IWebAccountProvider4_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebAccountProvider4_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebAccountProvider4_local *, TrustLevel *);
    HRESULT (WINAPI *get_IsSystemProvider)(IWebAccountProvider4_local *, boolean *);
} IWebAccountProvider4_localVtbl;
struct IWebAccountProvider4_local { const IWebAccountProvider4_localVtbl *lpVtbl; };

struct web_provider
{
    IWebAccountProvider IWebAccountProvider_iface;
    IWebAccountProvider2_local prov2_iface;
    IWebAccountProvider3_local prov3_iface;
    IWebAccountProvider4_local prov4_iface;
    LONG ref;
    HSTRING id;
    HSTRING display_name;
    HSTRING authority;
    IInspectable *user;
    boolean is_system;
};

static inline struct web_provider *wp_from( IWebAccountProvider *i ) { return CONTAINING_RECORD( i, struct web_provider, IWebAccountProvider_iface ); }
static inline struct web_provider *wp2_from( IWebAccountProvider2_local *i ) { return CONTAINING_RECORD( i, struct web_provider, prov2_iface ); }
static inline struct web_provider *wp3_from( IWebAccountProvider3_local *i ) { return CONTAINING_RECORD( i, struct web_provider, prov3_iface ); }
static inline struct web_provider *wp4_from( IWebAccountProvider4_local *i ) { return CONTAINING_RECORD( i, struct web_provider, prov4_iface ); }

static HRESULT WINAPI wp_QueryInterface( IWebAccountProvider *i, REFIID iid, void **out )
{
    struct web_provider *impl = wp_from( i );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IWebAccountProvider ))
    {
        *out = &impl->IWebAccountProvider_iface;
        IWebAccountProvider_AddRef( i );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IWebAccountProvider2_local ))
    {
        *out = &impl->prov2_iface;
        IWebAccountProvider_AddRef( i );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IWebAccountProvider3_local ))
    {
        *out = &impl->prov3_iface;
        IWebAccountProvider_AddRef( i );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IWebAccountProvider4_local ))
    {
        *out = &impl->prov4_iface;
        IWebAccountProvider_AddRef( i );
        return S_OK;
    }
    FIXME( "WebAccountProvider unhandled iid %s\n", debugstr_guid( iid ) );
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI wp_AddRef( IWebAccountProvider *i ) { return InterlockedIncrement( &wp_from( i )->ref ); }
static ULONG WINAPI wp_Release( IWebAccountProvider *i )
{
    struct web_provider *impl = wp_from( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        WindowsDeleteString( impl->id );
        WindowsDeleteString( impl->display_name );
        WindowsDeleteString( impl->authority );
        if (impl->user) IInspectable_Release( impl->user );
        free( impl );
    }
    return ref;
}
static HRESULT WINAPI wp_GetIids( IWebAccountProvider *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wp_GetRuntimeClassName( IWebAccountProvider *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Credentials.WebAccountProvider", 47, n ); }
static HRESULT WINAPI wp_GetTrustLevel( IWebAccountProvider *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wp_get_Id( IWebAccountProvider *i, HSTRING *v ) { return WindowsDuplicateString( wp_from( i )->id, v ); }
static HRESULT WINAPI wp_get_DisplayName( IWebAccountProvider *i, HSTRING *v ) { return WindowsDuplicateString( wp_from( i )->display_name, v ); }
static HRESULT WINAPI wp_get_IconUri( IWebAccountProvider *i, IUriRuntimeClass **v ) { *v = NULL; return S_OK; }

static const IWebAccountProviderVtbl wp_vtbl =
{
    wp_QueryInterface, wp_AddRef, wp_Release,
    wp_GetIids, wp_GetRuntimeClassName, wp_GetTrustLevel,
    wp_get_Id, wp_get_DisplayName, wp_get_IconUri,
};

static HRESULT WINAPI wp2_QI( IWebAccountProvider2_local *i, REFIID iid, void **out ) { return wp_QueryInterface( &wp2_from( i )->IWebAccountProvider_iface, iid, out ); }
static ULONG WINAPI wp2_AddRef( IWebAccountProvider2_local *i ) { return wp_AddRef( &wp2_from( i )->IWebAccountProvider_iface ); }
static ULONG WINAPI wp2_Release( IWebAccountProvider2_local *i ) { return wp_Release( &wp2_from( i )->IWebAccountProvider_iface ); }
static HRESULT WINAPI wp2_GetIids( IWebAccountProvider2_local *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wp2_GetName( IWebAccountProvider2_local *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Credentials.WebAccountProvider", 47, n ); }
static HRESULT WINAPI wp2_GetTrust( IWebAccountProvider2_local *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wp2_get_DisplayPurpose( IWebAccountProvider2_local *i, HSTRING *v ) { *v = NULL; return S_OK; }
static HRESULT WINAPI wp2_get_Authority( IWebAccountProvider2_local *i, HSTRING *v ) { return WindowsDuplicateString( wp2_from( i )->authority, v ); }
static const IWebAccountProvider2_localVtbl wp2_vtbl =
{ wp2_QI, wp2_AddRef, wp2_Release, wp2_GetIids, wp2_GetName, wp2_GetTrust, wp2_get_DisplayPurpose, wp2_get_Authority };

static HRESULT WINAPI wp3_QI( IWebAccountProvider3_local *i, REFIID iid, void **out ) { return wp_QueryInterface( &wp3_from( i )->IWebAccountProvider_iface, iid, out ); }
static ULONG WINAPI wp3_AddRef( IWebAccountProvider3_local *i ) { return wp_AddRef( &wp3_from( i )->IWebAccountProvider_iface ); }
static ULONG WINAPI wp3_Release( IWebAccountProvider3_local *i ) { return wp_Release( &wp3_from( i )->IWebAccountProvider_iface ); }
static HRESULT WINAPI wp3_GetIids( IWebAccountProvider3_local *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wp3_GetName( IWebAccountProvider3_local *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Credentials.WebAccountProvider", 47, n ); }
static HRESULT WINAPI wp3_GetTrust( IWebAccountProvider3_local *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wp3_get_User( IWebAccountProvider3_local *i, IInspectable **v )
{
    struct web_provider *impl = wp3_from( i );
    *v = impl->user;
    if (*v) IInspectable_AddRef( *v );
    return S_OK;
}
static const IWebAccountProvider3_localVtbl wp3_vtbl =
{ wp3_QI, wp3_AddRef, wp3_Release, wp3_GetIids, wp3_GetName, wp3_GetTrust, wp3_get_User };

static HRESULT WINAPI wp4_QI( IWebAccountProvider4_local *i, REFIID iid, void **out ) { return wp_QueryInterface( &wp4_from( i )->IWebAccountProvider_iface, iid, out ); }
static ULONG WINAPI wp4_AddRef( IWebAccountProvider4_local *i ) { return wp_AddRef( &wp4_from( i )->IWebAccountProvider_iface ); }
static ULONG WINAPI wp4_Release( IWebAccountProvider4_local *i ) { return wp_Release( &wp4_from( i )->IWebAccountProvider_iface ); }
static HRESULT WINAPI wp4_GetIids( IWebAccountProvider4_local *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wp4_GetName( IWebAccountProvider4_local *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Credentials.WebAccountProvider", 47, n ); }
static HRESULT WINAPI wp4_GetTrust( IWebAccountProvider4_local *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wp4_get_IsSystemProvider( IWebAccountProvider4_local *i, boolean *v ) { *v = wp4_from( i )->is_system; return S_OK; }
static const IWebAccountProvider4_localVtbl wp4_vtbl =
{ wp4_QI, wp4_AddRef, wp4_Release, wp4_GetIids, wp4_GetName, wp4_GetTrust, wp4_get_IsSystemProvider };

static struct web_provider *create_web_provider_ex( const WCHAR *id, const WCHAR *name, HSTRING authority,
                                                    IInspectable *user, boolean is_system )
{
    struct web_provider *p = calloc( 1, sizeof(*p) );
    if (!p) return NULL;
    p->IWebAccountProvider_iface.lpVtbl = &wp_vtbl;
    p->prov2_iface.lpVtbl = &wp2_vtbl;
    p->prov3_iface.lpVtbl = &wp3_vtbl;
    p->prov4_iface.lpVtbl = &wp4_vtbl;
    p->ref = 1;
    WindowsCreateString( id, (UINT32)wcslen( id ), &p->id );
    WindowsCreateString( name, (UINT32)wcslen( name ), &p->display_name );
    if (authority) WindowsDuplicateString( authority, &p->authority );
    p->user = user;
    if (user) IInspectable_AddRef( user );
    p->is_system = is_system;
    return p;
}

/* ==================== HSTRING -> HSTRING Map ==================== */

struct str_kvp
{
    IKeyValuePair_HSTRING_HSTRING iface;
    HSTRING key;
    HSTRING value;
    LONG ref;
};

static inline struct str_kvp *kvp_from( IKeyValuePair_HSTRING_HSTRING *i )
{ return CONTAINING_RECORD( i, struct str_kvp, iface ); }

static HRESULT WINAPI kvp_QI( IKeyValuePair_HSTRING_HSTRING *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IKeyValuePair_HSTRING_HSTRING ))
    { InterlockedIncrement( &kvp_from( i )->ref ); *out = i; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI kvp_AddRef( IKeyValuePair_HSTRING_HSTRING *i ) { return InterlockedIncrement( &kvp_from( i )->ref ); }
static ULONG WINAPI kvp_Release( IKeyValuePair_HSTRING_HSTRING *i )
{
    struct str_kvp *k = kvp_from( i );
    ULONG r = InterlockedDecrement( &k->ref );
    if (!r) { WindowsDeleteString( k->key ); WindowsDeleteString( k->value ); free( k ); }
    return r;
}
static HRESULT WINAPI kvp_GetIids( IKeyValuePair_HSTRING_HSTRING *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI kvp_GetName( IKeyValuePair_HSTRING_HSTRING *i, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI kvp_GetTrust( IKeyValuePair_HSTRING_HSTRING *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI kvp_get_Key( IKeyValuePair_HSTRING_HSTRING *i, HSTRING *k ) { return WindowsDuplicateString( kvp_from( i )->key, k ); }
static HRESULT WINAPI kvp_get_Value( IKeyValuePair_HSTRING_HSTRING *i, HSTRING *v ) { return WindowsDuplicateString( kvp_from( i )->value, v ); }
static const IKeyValuePair_HSTRING_HSTRINGVtbl kvp_vtbl =
{ kvp_QI, kvp_AddRef, kvp_Release, kvp_GetIids, kvp_GetName, kvp_GetTrust, kvp_get_Key, kvp_get_Value };

struct str_map_entry { HSTRING key; HSTRING val; };
struct hstring_map
{
    IMap_HSTRING_HSTRING map_iface;
    IMapView_HSTRING_HSTRING view_iface;
    IIterable_IKeyValuePair_HSTRING_HSTRING iter_iface;
    struct str_map_entry *items;
    UINT32 count;
    UINT32 cap;
    LONG ref;
};

struct str_map_iter
{
    IIterator_IKeyValuePair_HSTRING_HSTRING iface;
    struct hstring_map *map;
    UINT32 idx;
    LONG ref;
};

static inline struct str_map_iter *smit_from( IIterator_IKeyValuePair_HSTRING_HSTRING *i )
{ return CONTAINING_RECORD( i, struct str_map_iter, iface ); }
static inline struct hstring_map *smap_from( IMap_HSTRING_HSTRING *i )
{ return CONTAINING_RECORD( i, struct hstring_map, map_iface ); }
static inline struct hstring_map *smap_from_view( IMapView_HSTRING_HSTRING *i )
{ return CONTAINING_RECORD( i, struct hstring_map, view_iface ); }
static inline struct hstring_map *smap_from_iter( IIterable_IKeyValuePair_HSTRING_HSTRING *i )
{ return CONTAINING_RECORD( i, struct hstring_map, iter_iface ); }

static HRESULT WINAPI smit_QI( IIterator_IKeyValuePair_HSTRING_HSTRING *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IIterator_IKeyValuePair_HSTRING_HSTRING ))
    { InterlockedIncrement( &smit_from( i )->ref ); *out = i; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI smit_AddRef( IIterator_IKeyValuePair_HSTRING_HSTRING *i ) { return InterlockedIncrement( &smit_from( i )->ref ); }
static ULONG WINAPI smit_Release( IIterator_IKeyValuePair_HSTRING_HSTRING *i )
{
    struct str_map_iter *it = smit_from( i );
    ULONG r = InterlockedDecrement( &it->ref );
    if (!r) { IMap_HSTRING_HSTRING_Release( &it->map->map_iface ); free( it ); }
    return r;
}
static HRESULT WINAPI smit_GetIids( IIterator_IKeyValuePair_HSTRING_HSTRING *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI smit_GetName( IIterator_IKeyValuePair_HSTRING_HSTRING *i, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI smit_GetTrust( IIterator_IKeyValuePair_HSTRING_HSTRING *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI smit_get_Current( IIterator_IKeyValuePair_HSTRING_HSTRING *i, IKeyValuePair_HSTRING_HSTRING **v )
{
    struct str_map_iter *it = smit_from( i );
    struct str_kvp *k;
    if (it->idx >= it->map->count) { *v = NULL; return E_BOUNDS; }
    if (!(k = calloc( 1, sizeof(*k) ))) return E_OUTOFMEMORY;
    k->iface.lpVtbl = &kvp_vtbl;
    k->ref = 1;
    WindowsDuplicateString( it->map->items[it->idx].key, &k->key );
    WindowsDuplicateString( it->map->items[it->idx].val, &k->value );
    *v = &k->iface;
    return S_OK;
}
static HRESULT WINAPI smit_get_HasCurrent( IIterator_IKeyValuePair_HSTRING_HSTRING *i, boolean *v )
{ struct str_map_iter *it = smit_from( i ); *v = (it->idx < it->map->count); return S_OK; }
static HRESULT WINAPI smit_MoveNext( IIterator_IKeyValuePair_HSTRING_HSTRING *i, boolean *v )
{ struct str_map_iter *it = smit_from( i ); if (it->idx < it->map->count) it->idx++; *v = (it->idx < it->map->count); return S_OK; }
static HRESULT WINAPI smit_GetMany( IIterator_IKeyValuePair_HSTRING_HSTRING *i, UINT32 cap, IKeyValuePair_HSTRING_HSTRING **items, UINT32 *act )
{
    struct str_map_iter *it = smit_from( i );
    UINT32 n = 0;
    while (n < cap && it->idx < it->map->count)
    {
        HRESULT hr = smit_get_Current( i, &items[n] );
        if (FAILED( hr )) break;
        it->idx++; n++;
    }
    *act = n;
    return S_OK;
}
static const IIterator_IKeyValuePair_HSTRING_HSTRINGVtbl smit_vtbl =
{ smit_QI, smit_AddRef, smit_Release, smit_GetIids, smit_GetName, smit_GetTrust,
  smit_get_Current, smit_get_HasCurrent, smit_MoveNext, smit_GetMany };

static int smap_find( struct hstring_map *m, HSTRING key )
{
    UINT32 i;
    INT32 cmp;
    for (i = 0; i < m->count; i++)
    {
        if (SUCCEEDED( WindowsCompareStringOrdinal( m->items[i].key, key, &cmp ) ) && cmp == 0)
            return (int)i;
    }
    return -1;
}

static HRESULT WINAPI smap_QI( IMap_HSTRING_HSTRING *i, REFIID iid, void **out )
{
    struct hstring_map *m = smap_from( i );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IMap_HSTRING_HSTRING ))
    { InterlockedIncrement( &m->ref ); *out = &m->map_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IMapView_HSTRING_HSTRING ))
    { InterlockedIncrement( &m->ref ); *out = &m->view_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IIterable_IKeyValuePair_HSTRING_HSTRING ))
    { InterlockedIncrement( &m->ref ); *out = &m->iter_iface; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI smap_AddRef( IMap_HSTRING_HSTRING *i ) { return InterlockedIncrement( &smap_from( i )->ref ); }
static ULONG WINAPI smap_Release( IMap_HSTRING_HSTRING *i )
{
    struct hstring_map *m = smap_from( i );
    ULONG r = InterlockedDecrement( &m->ref );
    if (!r)
    {
        UINT32 k;
        for (k = 0; k < m->count; k++)
        {
            WindowsDeleteString( m->items[k].key );
            WindowsDeleteString( m->items[k].val );
        }
        free( m->items );
        free( m );
    }
    return r;
}
static HRESULT WINAPI smap_GetIids( IMap_HSTRING_HSTRING *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI smap_GetName( IMap_HSTRING_HSTRING *i, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI smap_GetTrust( IMap_HSTRING_HSTRING *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI smap_Lookup( IMap_HSTRING_HSTRING *i, HSTRING key, HSTRING *val )
{
    struct hstring_map *m = smap_from( i );
    int idx = smap_find( m, key );
    if (idx < 0) { *val = NULL; return E_BOUNDS; }
    return WindowsDuplicateString( m->items[idx].val, val );
}
static HRESULT WINAPI smap_get_Size( IMap_HSTRING_HSTRING *i, UINT32 *sz ) { *sz = smap_from( i )->count; return S_OK; }
static HRESULT WINAPI smap_HasKey( IMap_HSTRING_HSTRING *i, HSTRING key, boolean *found )
{ *found = (smap_find( smap_from( i ), key ) >= 0); return S_OK; }
static HRESULT WINAPI smap_GetView( IMap_HSTRING_HSTRING *i, IMapView_HSTRING_HSTRING **view )
{
    struct hstring_map *m = smap_from( i );
    InterlockedIncrement( &m->ref );
    *view = &m->view_iface;
    return S_OK;
}
static HRESULT WINAPI smap_Insert( IMap_HSTRING_HSTRING *i, HSTRING key, HSTRING val, boolean *replaced )
{
    struct hstring_map *m = smap_from( i );
    int idx = smap_find( m, key );
    HSTRING dup_v = NULL, dup_k = NULL;
    WindowsDuplicateString( val, &dup_v );
    if (idx >= 0)
    {
        WindowsDeleteString( m->items[idx].val );
        m->items[idx].val = dup_v;
        if (replaced) *replaced = TRUE;
        return S_OK;
    }
    if (m->count >= m->cap)
    {
        UINT32 ncap = m->cap ? m->cap * 2 : 8;
        struct str_map_entry *ni = realloc( m->items, ncap * sizeof(*ni) );
        if (!ni) { WindowsDeleteString( dup_v ); return E_OUTOFMEMORY; }
        m->items = ni; m->cap = ncap;
    }
    WindowsDuplicateString( key, &dup_k );
    m->items[m->count].key = dup_k;
    m->items[m->count].val = dup_v;
    m->count++;
    if (replaced) *replaced = FALSE;
    return S_OK;
}
static HRESULT WINAPI smap_Remove( IMap_HSTRING_HSTRING *i, HSTRING key )
{
    struct hstring_map *m = smap_from( i );
    int idx = smap_find( m, key );
    if (idx < 0) return E_BOUNDS;
    WindowsDeleteString( m->items[idx].key );
    WindowsDeleteString( m->items[idx].val );
    if ((UINT32)idx + 1 < m->count)
        memmove( &m->items[idx], &m->items[idx + 1], (m->count - idx - 1) * sizeof(*m->items) );
    m->count--;
    return S_OK;
}
static HRESULT WINAPI smap_Clear( IMap_HSTRING_HSTRING *i )
{
    struct hstring_map *m = smap_from( i );
    UINT32 k;
    for (k = 0; k < m->count; k++)
    {
        WindowsDeleteString( m->items[k].key );
        WindowsDeleteString( m->items[k].val );
    }
    m->count = 0;
    return S_OK;
}
static const IMap_HSTRING_HSTRINGVtbl smap_vtbl =
{ smap_QI, smap_AddRef, smap_Release, smap_GetIids, smap_GetName, smap_GetTrust,
  smap_Lookup, smap_get_Size, smap_HasKey, smap_GetView, smap_Insert, smap_Remove, smap_Clear };

static HRESULT WINAPI sview_QI( IMapView_HSTRING_HSTRING *i, REFIID iid, void **out ) { return smap_QI( &smap_from_view( i )->map_iface, iid, out ); }
static ULONG WINAPI sview_AddRef( IMapView_HSTRING_HSTRING *i ) { return smap_AddRef( &smap_from_view( i )->map_iface ); }
static ULONG WINAPI sview_Release( IMapView_HSTRING_HSTRING *i ) { return smap_Release( &smap_from_view( i )->map_iface ); }
static HRESULT WINAPI sview_GetIids( IMapView_HSTRING_HSTRING *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI sview_GetName( IMapView_HSTRING_HSTRING *i, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI sview_GetTrust( IMapView_HSTRING_HSTRING *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI sview_Lookup( IMapView_HSTRING_HSTRING *i, HSTRING k, HSTRING *v ) { return smap_Lookup( &smap_from_view( i )->map_iface, k, v ); }
static HRESULT WINAPI sview_get_Size( IMapView_HSTRING_HSTRING *i, UINT32 *s ) { return smap_get_Size( &smap_from_view( i )->map_iface, s ); }
static HRESULT WINAPI sview_HasKey( IMapView_HSTRING_HSTRING *i, HSTRING k, boolean *f ) { return smap_HasKey( &smap_from_view( i )->map_iface, k, f ); }
static HRESULT WINAPI sview_Split( IMapView_HSTRING_HSTRING *i, IMapView_HSTRING_HSTRING **f, IMapView_HSTRING_HSTRING **s ) { *f = NULL; *s = NULL; return S_OK; }
static const IMapView_HSTRING_HSTRINGVtbl sview_vtbl =
{ sview_QI, sview_AddRef, sview_Release, sview_GetIids, sview_GetName, sview_GetTrust,
  sview_Lookup, sview_get_Size, sview_HasKey, sview_Split };

static HRESULT WINAPI siter_QI( IIterable_IKeyValuePair_HSTRING_HSTRING *i, REFIID iid, void **out ) { return smap_QI( &smap_from_iter( i )->map_iface, iid, out ); }
static ULONG WINAPI siter_AddRef( IIterable_IKeyValuePair_HSTRING_HSTRING *i ) { return smap_AddRef( &smap_from_iter( i )->map_iface ); }
static ULONG WINAPI siter_Release( IIterable_IKeyValuePair_HSTRING_HSTRING *i ) { return smap_Release( &smap_from_iter( i )->map_iface ); }
static HRESULT WINAPI siter_GetIids( IIterable_IKeyValuePair_HSTRING_HSTRING *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI siter_GetName( IIterable_IKeyValuePair_HSTRING_HSTRING *i, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI siter_GetTrust( IIterable_IKeyValuePair_HSTRING_HSTRING *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI siter_First( IIterable_IKeyValuePair_HSTRING_HSTRING *i, IIterator_IKeyValuePair_HSTRING_HSTRING **out )
{
    struct hstring_map *m = smap_from_iter( i );
    struct str_map_iter *it = calloc( 1, sizeof(*it) );
    if (!it) return E_OUTOFMEMORY;
    it->iface.lpVtbl = &smit_vtbl;
    it->map = m;
    InterlockedIncrement( &m->ref );
    it->ref = 1;
    *out = &it->iface;
    return S_OK;
}
static const IIterable_IKeyValuePair_HSTRING_HSTRINGVtbl siter_vtbl =
{ siter_QI, siter_AddRef, siter_Release, siter_GetIids, siter_GetName, siter_GetTrust, siter_First };

static struct hstring_map *create_hstring_map( void )
{
    struct hstring_map *m = calloc( 1, sizeof(*m) );
    if (!m) return NULL;
    m->map_iface.lpVtbl = &smap_vtbl;
    m->view_iface.lpVtbl = &sview_vtbl;
    m->iter_iface.lpVtbl = &siter_vtbl;
    m->ref = 1;
    return m;
}

/* ==================== WebAccount ==================== */

DEFINE_GUID( IID_IWebAccount2_local, 0x7b56d6f8, 0x990b, 0x4eb5, 0x94, 0xa7, 0x56, 0x21, 0xf3, 0xa8, 0xb8, 0x24 );

typedef struct IWebAccount2_local IWebAccount2_local;
typedef struct IWebAccount2_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebAccount2_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebAccount2_local *);
    ULONG (WINAPI *Release)(IWebAccount2_local *);
    HRESULT (WINAPI *GetIids)(IWebAccount2_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebAccount2_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebAccount2_local *, TrustLevel *);
    HRESULT (WINAPI *get_Id)(IWebAccount2_local *, HSTRING *);
    HRESULT (WINAPI *get_Properties)(IWebAccount2_local *, IMapView_HSTRING_HSTRING **);
    HRESULT (WINAPI *GetPictureAsync)(IWebAccount2_local *, INT32, IInspectable **);
    HRESULT (WINAPI *SignOutAsync)(IWebAccount2_local *, IAsyncAction **);
    HRESULT (WINAPI *SignOutWithClientIdAsync)(IWebAccount2_local *, HSTRING, IAsyncAction **);
} IWebAccount2_localVtbl;
struct IWebAccount2_local { const IWebAccount2_localVtbl *lpVtbl; };

struct web_account
{
    IWebAccount IWebAccount_iface;
    IWebAccount2_local acc2_iface;
    LONG ref;
    IWebAccountProvider *provider;
    HSTRING id;
    HSTRING username;
    struct hstring_map *props;
};

static inline struct web_account *wa_from( IWebAccount *i ) { return CONTAINING_RECORD( i, struct web_account, IWebAccount_iface ); }
static inline struct web_account *wa2_from( IWebAccount2_local *i ) { return CONTAINING_RECORD( i, struct web_account, acc2_iface ); }
static HRESULT WINAPI wa_QueryInterface( IWebAccount *i, REFIID iid, void **out )
{
    struct web_account *impl = wa_from( i );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IWebAccount ))
    {
        *out = &impl->IWebAccount_iface;
        IWebAccount_AddRef( i );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IWebAccount2_local ))
    {
        *out = &impl->acc2_iface;
        IWebAccount_AddRef( i );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI wa_AddRef( IWebAccount *i ) { return InterlockedIncrement( &wa_from( i )->ref ); }
static ULONG WINAPI wa_Release( IWebAccount *i )
{
    struct web_account *impl = wa_from( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        if (impl->provider) IWebAccountProvider_Release( impl->provider );
        if (impl->props) IMap_HSTRING_HSTRING_Release( &impl->props->map_iface );
        WindowsDeleteString( impl->id );
        WindowsDeleteString( impl->username );
        free( impl );
    }
    return ref;
}
static HRESULT WINAPI wa_GetIids( IWebAccount *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wa_GetRuntimeClassName( IWebAccount *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Credentials.WebAccount", 39, n ); }
static HRESULT WINAPI wa_GetTrustLevel( IWebAccount *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wa_get_Provider( IWebAccount *i, IWebAccountProvider **v )
{
    *v = wa_from( i )->provider;
    if (*v) IWebAccountProvider_AddRef( *v );
    return S_OK;
}
static HRESULT WINAPI wa_get_UserName( IWebAccount *i, HSTRING *v ) { return WindowsDuplicateString( wa_from( i )->username, v ); }
static HRESULT WINAPI wa_get_State( IWebAccount *i, WebAccountState *v ) { *v = WebAccountState_Connected; return S_OK; }

static const IWebAccountVtbl wa_vtbl =
{
    wa_QueryInterface, wa_AddRef, wa_Release,
    wa_GetIids, wa_GetRuntimeClassName, wa_GetTrustLevel,
    wa_get_Provider, wa_get_UserName, wa_get_State,
};

static HRESULT WINAPI wa2_QI( IWebAccount2_local *i, REFIID iid, void **out ) { return wa_QueryInterface( &wa2_from( i )->IWebAccount_iface, iid, out ); }
static ULONG WINAPI wa2_AddRef( IWebAccount2_local *i ) { return wa_AddRef( &wa2_from( i )->IWebAccount_iface ); }
static ULONG WINAPI wa2_Release( IWebAccount2_local *i ) { return wa_Release( &wa2_from( i )->IWebAccount_iface ); }
static HRESULT WINAPI wa2_get_Id( IWebAccount2_local *i, HSTRING *v ) { return WindowsDuplicateString( wa2_from( i )->id, v ); }
static HRESULT WINAPI wa2_get_Properties( IWebAccount2_local *i, IMapView_HSTRING_HSTRING **v )
{
    struct web_account *impl = wa2_from( i );
    if (!impl->props) impl->props = create_hstring_map();
    if (!impl->props) { *v = NULL; return E_OUTOFMEMORY; }
    *v = &impl->props->view_iface;
    IMapView_HSTRING_HSTRING_AddRef( *v );
    return S_OK;
}
static HRESULT WINAPI wa2_GetPictureAsync( IWebAccount2_local *i, INT32 sz, IInspectable **op ) { *op = NULL; return E_NOTIMPL; }
static HRESULT WINAPI wa2_SignOutAsync( IWebAccount2_local *i, IAsyncAction **op ) { *op = NULL; return E_NOTIMPL; }
static HRESULT WINAPI wa2_SignOutClientAsync( IWebAccount2_local *i, HSTRING cid, IAsyncAction **op ) { *op = NULL; return E_NOTIMPL; }
static const IWebAccount2_localVtbl wa2_vtbl =
{
    wa2_QI, wa2_AddRef, wa2_Release,
    (void *)wa_GetIids, (void *)wa_GetRuntimeClassName, (void *)wa_GetTrustLevel,
    wa2_get_Id, wa2_get_Properties, wa2_GetPictureAsync, wa2_SignOutAsync, wa2_SignOutClientAsync,
};

static void smap_put_utf8( struct hstring_map *m, const WCHAR *key, const char *val )
{
    HSTRING hk = NULL, hv = NULL;
    boolean rep = FALSE;
    if (!m || !key || !val) return;
    WindowsCreateString( key, (UINT32)wcslen( key ), &hk );
    wam_utf8_to_hstring( val, &hv );
    smap_Insert( &m->map_iface, hk, hv, &rep );
    WindowsDeleteString( hk );
    WindowsDeleteString( hv );
}

static IWebAccount *create_xodus_web_account( IWebAccountProvider *prov, const char *xuid, const char *gamertag, const char *uhs )
{
    struct web_account *acc = calloc( 1, sizeof(*acc) );
    if (!acc) return NULL;
    acc->IWebAccount_iface.lpVtbl = &wa_vtbl;
    acc->acc2_iface.lpVtbl = &wa2_vtbl;
    acc->ref = 1;
    if (prov)
    {
        acc->provider = prov;
        IWebAccountProvider_AddRef( prov );
    }
    else
    {
        HSTRING h_auth = NULL;
        struct web_provider *p;
        WindowsCreateString( L"consumers", 9, &h_auth );
        p = create_web_provider_ex( L"https://login.microsoft.com", L"Microsoft Account", h_auth, NULL, TRUE );
        WindowsDeleteString( h_auth );
        if (p) acc->provider = &p->IWebAccountProvider_iface;
    }
    wam_utf8_to_hstring( xuid, &acc->id );
    wam_utf8_to_hstring( gamertag, &acc->username );
    acc->props = create_hstring_map();
    if (acc->props)
    {
        smap_put_utf8( acc->props, L"DisplayName", gamertag );
        smap_put_utf8( acc->props, L"Xuid", xuid );
        if (uhs && *uhs) smap_put_utf8( acc->props, L"UserHash", uhs );
    }
    return &acc->IWebAccount_iface;
}

/* ==================== WebTokenRequest ==================== */

DEFINE_GUID( IID_IWebTokenRequest2_local, 0xd700c079, 0x30c8, 0x4397, 0x96, 0x54, 0x96, 0x1c, 0x3b, 0xe8, 0xb8, 0x55 );
DEFINE_GUID( IID_IWebTokenRequest3_local, 0x5a755b51, 0x3bb1, 0x41a5, 0xa6, 0x3d, 0x90, 0xbc, 0x32, 0xc7, 0xdb, 0x9a );

typedef struct IWebTokenRequest2_local IWebTokenRequest2_local;
typedef struct IWebTokenRequest2_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebTokenRequest2_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebTokenRequest2_local *);
    ULONG (WINAPI *Release)(IWebTokenRequest2_local *);
    HRESULT (WINAPI *GetIids)(IWebTokenRequest2_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebTokenRequest2_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebTokenRequest2_local *, TrustLevel *);
    HRESULT (WINAPI *get_AppProperties)(IWebTokenRequest2_local *, IMap_HSTRING_HSTRING **);
} IWebTokenRequest2_localVtbl;
struct IWebTokenRequest2_local { const IWebTokenRequest2_localVtbl *lpVtbl; };

typedef struct IWebTokenRequest3_local IWebTokenRequest3_local;
typedef struct IWebTokenRequest3_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebTokenRequest3_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebTokenRequest3_local *);
    ULONG (WINAPI *Release)(IWebTokenRequest3_local *);
    HRESULT (WINAPI *GetIids)(IWebTokenRequest3_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebTokenRequest3_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebTokenRequest3_local *, TrustLevel *);
    HRESULT (WINAPI *get_CorrelationId)(IWebTokenRequest3_local *, HSTRING *);
    HRESULT (WINAPI *put_CorrelationId)(IWebTokenRequest3_local *, HSTRING);
} IWebTokenRequest3_localVtbl;
struct IWebTokenRequest3_local { const IWebTokenRequest3_localVtbl *lpVtbl; };

struct web_token_req
{
    IWebTokenRequest IWebTokenRequest_iface;
    IWebTokenRequest2_local req2_iface;
    IWebTokenRequest3_local req3_iface;
    LONG ref;
    IWebAccountProvider *provider;
    HSTRING scope;
    HSTRING client_id;
    HSTRING correlation_id;
    UINT32 prompt_type;
    struct hstring_map *props;
    struct hstring_map *app_props;
};

static inline struct web_token_req *wtr_from( IWebTokenRequest *i ) { return CONTAINING_RECORD( i, struct web_token_req, IWebTokenRequest_iface ); }
static inline struct web_token_req *wtr2_from( IWebTokenRequest2_local *i ) { return CONTAINING_RECORD( i, struct web_token_req, req2_iface ); }
static inline struct web_token_req *wtr3_from( IWebTokenRequest3_local *i ) { return CONTAINING_RECORD( i, struct web_token_req, req3_iface ); }
static HRESULT WINAPI wtr_QueryInterface( IWebTokenRequest *i, REFIID iid, void **out )
{
    struct web_token_req *impl = wtr_from( i );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IWebTokenRequest ))
    {
        *out = &impl->IWebTokenRequest_iface;
        IWebTokenRequest_AddRef( i );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IWebTokenRequest2_local ))
    {
        *out = &impl->req2_iface;
        IWebTokenRequest_AddRef( i );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IWebTokenRequest3_local ))
    {
        *out = &impl->req3_iface;
        IWebTokenRequest_AddRef( i );
        return S_OK;
    }
    FIXME( "WebTokenRequest unhandled iid %s\n", debugstr_guid( iid ) );
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI wtr_AddRef( IWebTokenRequest *i ) { return InterlockedIncrement( &wtr_from( i )->ref ); }
static ULONG WINAPI wtr_Release( IWebTokenRequest *i )
{
    struct web_token_req *impl = wtr_from( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        if (impl->provider) IWebAccountProvider_Release( impl->provider );
        if (impl->props) IMap_HSTRING_HSTRING_Release( &impl->props->map_iface );
        if (impl->app_props) IMap_HSTRING_HSTRING_Release( &impl->app_props->map_iface );
        WindowsDeleteString( impl->scope );
        WindowsDeleteString( impl->client_id );
        WindowsDeleteString( impl->correlation_id );
        free( impl );
    }
    return ref;
}
static HRESULT WINAPI wtr_GetIids( IWebTokenRequest *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wtr_GetRuntimeClassName( IWebTokenRequest *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebTokenRequest", 56, n ); }
static HRESULT WINAPI wtr_GetTrustLevel( IWebTokenRequest *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wtr_get_Provider( IWebTokenRequest *i, IWebAccountProvider **v ) { *v = wtr_from( i )->provider; if (*v) IWebAccountProvider_AddRef( *v ); return S_OK; }
static HRESULT WINAPI wtr_get_Scope( IWebTokenRequest *i, HSTRING *v ) { return WindowsDuplicateString( wtr_from( i )->scope, v ); }
static HRESULT WINAPI wtr_get_ClientId( IWebTokenRequest *i, HSTRING *v ) { return WindowsDuplicateString( wtr_from( i )->client_id, v ); }
static HRESULT WINAPI wtr_get_PromptType( IWebTokenRequest *i, UINT32 *v ) { *v = wtr_from( i )->prompt_type; return S_OK; }
static HRESULT WINAPI wtr_get_Properties( IWebTokenRequest *i, IMap_HSTRING_HSTRING **v )
{
    struct web_token_req *impl = wtr_from( i );
    if (!impl->props) impl->props = create_hstring_map();
    if (!impl->props) { *v = NULL; return E_OUTOFMEMORY; }
    *v = &impl->props->map_iface;
    IMap_HSTRING_HSTRING_AddRef( *v );
    return S_OK;
}

static const IWebTokenRequestVtbl wtr_vtbl =
{
    wtr_QueryInterface, wtr_AddRef, wtr_Release,
    wtr_GetIids, wtr_GetRuntimeClassName, wtr_GetTrustLevel,
    wtr_get_Provider, wtr_get_Scope, wtr_get_ClientId, wtr_get_PromptType, wtr_get_Properties,
};

static HRESULT WINAPI wtr2_QI( IWebTokenRequest2_local *i, REFIID iid, void **out ) { return wtr_QueryInterface( &wtr2_from( i )->IWebTokenRequest_iface, iid, out ); }
static ULONG WINAPI wtr2_AddRef( IWebTokenRequest2_local *i ) { return wtr_AddRef( &wtr2_from( i )->IWebTokenRequest_iface ); }
static ULONG WINAPI wtr2_Release( IWebTokenRequest2_local *i ) { return wtr_Release( &wtr2_from( i )->IWebTokenRequest_iface ); }
static HRESULT WINAPI wtr2_GetIids( IWebTokenRequest2_local *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wtr2_GetName( IWebTokenRequest2_local *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebTokenRequest", 56, n ); }
static HRESULT WINAPI wtr2_GetTrust( IWebTokenRequest2_local *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wtr2_get_AppProperties( IWebTokenRequest2_local *i, IMap_HSTRING_HSTRING **v )
{
    struct web_token_req *impl = wtr2_from( i );
    if (!impl->app_props) impl->app_props = create_hstring_map();
    if (!impl->app_props) { *v = NULL; return E_OUTOFMEMORY; }
    *v = &impl->app_props->map_iface;
    IMap_HSTRING_HSTRING_AddRef( *v );
    return S_OK;
}
static const IWebTokenRequest2_localVtbl wtr2_vtbl =
{ wtr2_QI, wtr2_AddRef, wtr2_Release, wtr2_GetIids, wtr2_GetName, wtr2_GetTrust, wtr2_get_AppProperties };

static HRESULT WINAPI wtr3_QI( IWebTokenRequest3_local *i, REFIID iid, void **out ) { return wtr_QueryInterface( &wtr3_from( i )->IWebTokenRequest_iface, iid, out ); }
static ULONG WINAPI wtr3_AddRef( IWebTokenRequest3_local *i ) { return wtr_AddRef( &wtr3_from( i )->IWebTokenRequest_iface ); }
static ULONG WINAPI wtr3_Release( IWebTokenRequest3_local *i ) { return wtr_Release( &wtr3_from( i )->IWebTokenRequest_iface ); }
static HRESULT WINAPI wtr3_GetIids( IWebTokenRequest3_local *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wtr3_GetName( IWebTokenRequest3_local *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebTokenRequest", 56, n ); }
static HRESULT WINAPI wtr3_GetTrust( IWebTokenRequest3_local *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wtr3_get_CorrelationId( IWebTokenRequest3_local *i, HSTRING *v )
{ return WindowsDuplicateString( wtr3_from( i )->correlation_id, v ); }
static HRESULT WINAPI wtr3_put_CorrelationId( IWebTokenRequest3_local *i, HSTRING v )
{
    struct web_token_req *impl = wtr3_from( i );
    WindowsDeleteString( impl->correlation_id );
    impl->correlation_id = NULL;
    return WindowsDuplicateString( v, &impl->correlation_id );
}
static const IWebTokenRequest3_localVtbl wtr3_vtbl =
{ wtr3_QI, wtr3_AddRef, wtr3_Release, wtr3_GetIids, wtr3_GetName, wtr3_GetTrust, wtr3_get_CorrelationId, wtr3_put_CorrelationId };

/* ==================== WebTokenResponse + Result ==================== */

struct web_token_resp
{
    IWebTokenResponse IWebTokenResponse_iface;
    LONG ref;
    HSTRING token;
    IWebAccount *account;
    struct hstring_map *props;
};

static inline struct web_token_resp *wresp_from( IWebTokenResponse *i ) { return CONTAINING_RECORD( i, struct web_token_resp, IWebTokenResponse_iface ); }
static HRESULT WINAPI wresp_QueryInterface( IWebTokenResponse *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IWebTokenResponse ))
    {
        *out = i;
        IWebTokenResponse_AddRef( i );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI wresp_AddRef( IWebTokenResponse *i ) { return InterlockedIncrement( &wresp_from( i )->ref ); }
static ULONG WINAPI wresp_Release( IWebTokenResponse *i )
{
    struct web_token_resp *impl = wresp_from( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        WindowsDeleteString( impl->token );
        if (impl->account) IWebAccount_Release( impl->account );
        if (impl->props) IMap_HSTRING_HSTRING_Release( &impl->props->map_iface );
        free( impl );
    }
    return ref;
}
static HRESULT WINAPI wresp_GetIids( IWebTokenResponse *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wresp_GetRuntimeClassName( IWebTokenResponse *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebTokenResponse", 57, n ); }
static HRESULT WINAPI wresp_GetTrustLevel( IWebTokenResponse *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wresp_get_Token( IWebTokenResponse *i, HSTRING *v ) { return WindowsDuplicateString( wresp_from( i )->token, v ); }
static HRESULT WINAPI wresp_get_ProviderError( IWebTokenResponse *i, IWebProviderError **v ) { *v = NULL; return S_OK; }
static HRESULT WINAPI wresp_get_WebAccount( IWebTokenResponse *i, IWebAccount **v ) { *v = wresp_from( i )->account; if (*v) IWebAccount_AddRef( *v ); return S_OK; }
static HRESULT WINAPI wresp_get_Properties( IWebTokenResponse *i, IMap_HSTRING_HSTRING **v )
{
    struct web_token_resp *impl = wresp_from( i );
    if (!impl->props) impl->props = create_hstring_map();
    if (!impl->props) { *v = NULL; return E_OUTOFMEMORY; }
    *v = &impl->props->map_iface;
    IMap_HSTRING_HSTRING_AddRef( *v );
    return S_OK;
}

static const IWebTokenResponseVtbl wresp_vtbl =
{
    wresp_QueryInterface, wresp_AddRef, wresp_Release,
    wresp_GetIids, wresp_GetRuntimeClassName, wresp_GetTrustLevel,
    wresp_get_Token, wresp_get_ProviderError, wresp_get_WebAccount, wresp_get_Properties,
};

struct web_token_result
{
    IWebTokenRequestResult IWebTokenRequestResult_iface;
    LONG ref;
    WebTokenRequestStatus status;
    IWebTokenResponse *resp;
};

static inline struct web_token_result *wres_from( IWebTokenRequestResult *i ) { return CONTAINING_RECORD( i, struct web_token_result, IWebTokenRequestResult_iface ); }
static HRESULT WINAPI wres_QueryInterface( IWebTokenRequestResult *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IWebTokenRequestResult ))
    {
        *out = i;
        IWebTokenRequestResult_AddRef( i );
        return S_OK;
    }
    FIXME( "WebTokenRequestResult unhandled iid %s\n", debugstr_guid( iid ) );
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI wres_AddRef( IWebTokenRequestResult *i ) { return InterlockedIncrement( &wres_from( i )->ref ); }
static ULONG WINAPI wres_Release( IWebTokenRequestResult *i )
{
    struct web_token_result *impl = wres_from( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        if (impl->resp) IWebTokenResponse_Release( impl->resp );
        free( impl );
    }
    return ref;
}
static HRESULT WINAPI wres_GetIids( IWebTokenRequestResult *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wres_GetRuntimeClassName( IWebTokenRequestResult *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebTokenRequestResult", 62, n ); }
static HRESULT WINAPI wres_GetTrustLevel( IWebTokenRequestResult *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

DEFINE_GUID( IID_IIterable_WebTokenResponse_local, 0x052c1b07, 0x573a, 0x506f, 0x99, 0x08, 0xc3, 0x20, 0x62, 0xc0, 0x8d, 0x0a );
DEFINE_GUID( IID_IIterator_WebTokenResponse_local, 0x837c9421, 0x18e0, 0x5600, 0x97, 0x26, 0x54, 0x94, 0x45, 0x2d, 0x27, 0x8f );

typedef struct iwtr_iter iwtr_iter;
typedef struct iwtr_iter_vtbl
{
    HRESULT (WINAPI *QueryInterface)(iwtr_iter *, REFIID, void **);
    ULONG (WINAPI *AddRef)(iwtr_iter *);
    ULONG (WINAPI *Release)(iwtr_iter *);
    HRESULT (WINAPI *GetIids)(iwtr_iter *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(iwtr_iter *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(iwtr_iter *, TrustLevel *);
    HRESULT (WINAPI *get_Current)(iwtr_iter *, IWebTokenResponse **);
    HRESULT (WINAPI *get_HasCurrent)(iwtr_iter *, boolean *);
    HRESULT (WINAPI *MoveNext)(iwtr_iter *, boolean *);
    HRESULT (WINAPI *GetMany)(iwtr_iter *, UINT32, IWebTokenResponse **, UINT32 *);
} iwtr_iter_vtbl;
struct iwtr_iter { const iwtr_iter_vtbl *lpVtbl; IWebTokenResponse *item; UINT32 pos; LONG ref; };

static HRESULT WINAPI wtrit_QI( iwtr_iter *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IIterator_WebTokenResponse_local ))
    { InterlockedIncrement( &i->ref ); *out = i; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI wtrit_AddRef( iwtr_iter *i ) { return InterlockedIncrement( &i->ref ); }
static ULONG WINAPI wtrit_Release( iwtr_iter *i )
{
    ULONG r = InterlockedDecrement( &i->ref );
    if (!r) { if (i->item) IWebTokenResponse_Release( i->item ); free( i ); }
    return r;
}
static HRESULT WINAPI wtrit_GetIids( iwtr_iter *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wtrit_GetName( iwtr_iter *i, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI wtrit_GetTrust( iwtr_iter *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wtrit_Current( iwtr_iter *i, IWebTokenResponse **v )
{
    if (!i->item || i->pos > 0) { *v = NULL; return E_BOUNDS; }
    *v = i->item; IWebTokenResponse_AddRef( *v ); return S_OK;
}
static HRESULT WINAPI wtrit_Has( iwtr_iter *i, boolean *v ) { *v = (i->item && i->pos == 0) ? TRUE : FALSE; return S_OK; }
static HRESULT WINAPI wtrit_Next( iwtr_iter *i, boolean *v ) { if (i->pos == 0) i->pos = 1; *v = FALSE; return S_OK; }
static HRESULT WINAPI wtrit_Many( iwtr_iter *i, UINT32 c, IWebTokenResponse **items, UINT32 *act )
{
    if (i->item && i->pos == 0 && c >= 1 && items) { items[0] = i->item; IWebTokenResponse_AddRef( i->item ); i->pos = 1; *act = 1; }
    else *act = 0;
    return S_OK;
}
static const iwtr_iter_vtbl wtrit_vtbl =
{ wtrit_QI, wtrit_AddRef, wtrit_Release, wtrit_GetIids, wtrit_GetName, wtrit_GetTrust,
  wtrit_Current, wtrit_Has, wtrit_Next, wtrit_Many };

typedef struct iwtr_able iwtr_able;
typedef struct iwtr_able_vtbl
{
    HRESULT (WINAPI *QueryInterface)(iwtr_able *, REFIID, void **);
    ULONG (WINAPI *AddRef)(iwtr_able *);
    ULONG (WINAPI *Release)(iwtr_able *);
    HRESULT (WINAPI *GetIids)(iwtr_able *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(iwtr_able *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(iwtr_able *, TrustLevel *);
    HRESULT (WINAPI *First)(iwtr_able *, iwtr_iter **);
} iwtr_able_vtbl;
struct iwtr_able { const iwtr_able_vtbl *lpVtbl; };

struct wtr_vec
{
    IVectorView_WebTokenResponse vec_iface;
    iwtr_able able_iface;
    IWebTokenResponse *item;
    LONG ref;
};
static inline struct wtr_vec *wtrv_from( IVectorView_WebTokenResponse *i ) { return CONTAINING_RECORD( i, struct wtr_vec, vec_iface ); }
static inline struct wtr_vec *wtrv_from_able( iwtr_able *i ) { return CONTAINING_RECORD( i, struct wtr_vec, able_iface ); }

static HRESULT WINAPI wtrv_QI( IVectorView_WebTokenResponse *i, REFIID iid, void **out )
{
    struct wtr_vec *v = wtrv_from( i );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IVectorView_WebTokenResponse ))
    { InterlockedIncrement( &v->ref ); *out = &v->vec_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IIterable_WebTokenResponse_local ))
    { InterlockedIncrement( &v->ref ); *out = &v->able_iface; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI wtrv_AddRef( IVectorView_WebTokenResponse *i ) { return InterlockedIncrement( &wtrv_from( i )->ref ); }
static ULONG WINAPI wtrv_Release( IVectorView_WebTokenResponse *i )
{
    struct wtr_vec *v = wtrv_from( i );
    ULONG r = InterlockedDecrement( &v->ref );
    if (!r) { if (v->item) IWebTokenResponse_Release( v->item ); free( v ); }
    return r;
}
static HRESULT WINAPI wtrv_GetIids( IVectorView_WebTokenResponse *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wtrv_GetName( IVectorView_WebTokenResponse *i, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI wtrv_GetTrust( IVectorView_WebTokenResponse *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wtrv_GetAt( IVectorView_WebTokenResponse *i, UINT32 idx, IWebTokenResponse **out )
{
    struct wtr_vec *v = wtrv_from( i );
    if (!v->item || idx > 0) { *out = NULL; return E_BOUNDS; }
    *out = v->item; IWebTokenResponse_AddRef( *out ); return S_OK;
}
static HRESULT WINAPI wtrv_get_Size( IVectorView_WebTokenResponse *i, UINT32 *s ) { *s = wtrv_from( i )->item ? 1 : 0; return S_OK; }
static HRESULT WINAPI wtrv_IndexOf( IVectorView_WebTokenResponse *i, IWebTokenResponse *e, UINT32 *idx, boolean *f )
{
    struct wtr_vec *v = wtrv_from( i );
    if (v->item && v->item == e) { *idx = 0; *f = TRUE; } else { *idx = 0; *f = FALSE; }
    return S_OK;
}
static HRESULT WINAPI wtrv_GetMany( IVectorView_WebTokenResponse *i, UINT32 s, UINT32 c, IWebTokenResponse **items, UINT32 *act )
{
    struct wtr_vec *v = wtrv_from( i );
    if (v->item && s == 0 && c >= 1 && items) { items[0] = v->item; IWebTokenResponse_AddRef( v->item ); *act = 1; }
    else *act = 0;
    return S_OK;
}
static const IVectorView_WebTokenResponseVtbl wtrv_vtbl =
{ wtrv_QI, wtrv_AddRef, wtrv_Release, wtrv_GetIids, wtrv_GetName, wtrv_GetTrust,
  wtrv_GetAt, wtrv_get_Size, wtrv_IndexOf, wtrv_GetMany };

static HRESULT WINAPI wtra_QI( iwtr_able *i, REFIID iid, void **out ) { return wtrv_QI( &wtrv_from_able( i )->vec_iface, iid, out ); }
static ULONG WINAPI wtra_AddRef( iwtr_able *i ) { return wtrv_AddRef( &wtrv_from_able( i )->vec_iface ); }
static ULONG WINAPI wtra_Release( iwtr_able *i ) { return wtrv_Release( &wtrv_from_able( i )->vec_iface ); }
static HRESULT WINAPI wtra_First( iwtr_able *i, iwtr_iter **out )
{
    struct wtr_vec *v = wtrv_from_able( i );
    iwtr_iter *it = calloc( 1, sizeof(*it) );
    if (!it) return E_OUTOFMEMORY;
    it->lpVtbl = &wtrit_vtbl; it->item = v->item;
    if (it->item) IWebTokenResponse_AddRef( it->item );
    it->ref = 1;
    *out = it;
    return S_OK;
}
static const iwtr_able_vtbl wtra_vtbl =
{ wtra_QI, wtra_AddRef, wtra_Release, (void *)wtrv_GetIids, (void *)wtrv_GetName, (void *)wtrv_GetTrust, wtra_First };

static HRESULT WINAPI wres_get_ResponseData( IWebTokenRequestResult *i, IVectorView_WebTokenResponse **v )
{
    struct web_token_result *impl = wres_from( i );
    struct wtr_vec *vec = calloc( 1, sizeof(*vec) );
    if (!vec) { *v = NULL; return E_OUTOFMEMORY; }
    vec->vec_iface.lpVtbl = &wtrv_vtbl;
    vec->able_iface.lpVtbl = &wtra_vtbl;
    vec->item = impl->resp;
    if (vec->item) IWebTokenResponse_AddRef( vec->item );
    vec->ref = 1;
    *v = &vec->vec_iface;
    return S_OK;
}
static HRESULT WINAPI wres_get_ResponseStatus( IWebTokenRequestResult *i, WebTokenRequestStatus *v )
{
    *v = wres_from( i )->status;
    TRACE( "get_ResponseStatus -> %d\n", *v );
    return S_OK;
}
struct web_provider_error
{
    IWebProviderError iface;
    UINT32 code;
    HSTRING msg;
    struct hstring_map *props;
    LONG ref;
};

static inline struct web_provider_error *wpe_from( IWebProviderError *i )
{ return CONTAINING_RECORD( i, struct web_provider_error, iface ); }
static HRESULT WINAPI wpe_QI( IWebProviderError *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IWebProviderError ))
    { InterlockedIncrement( &wpe_from( i )->ref ); *out = i; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI wpe_AddRef( IWebProviderError *i ) { return InterlockedIncrement( &wpe_from( i )->ref ); }
static ULONG WINAPI wpe_Release( IWebProviderError *i )
{
    struct web_provider_error *e = wpe_from( i );
    ULONG r = InterlockedDecrement( &e->ref );
    if (!r)
    {
        WindowsDeleteString( e->msg );
        if (e->props) IMap_HSTRING_HSTRING_Release( &e->props->map_iface );
        free( e );
    }
    return r;
}
static HRESULT WINAPI wpe_GetIids( IWebProviderError *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wpe_GetName( IWebProviderError *i, HSTRING *n )
{ return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebProviderError", 57, n ); }
static HRESULT WINAPI wpe_GetTrust( IWebProviderError *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wpe_get_ErrorCode( IWebProviderError *i, UINT32 *v ) { *v = wpe_from( i )->code; return S_OK; }
static HRESULT WINAPI wpe_get_ErrorMessage( IWebProviderError *i, HSTRING *v ) { return WindowsDuplicateString( wpe_from( i )->msg, v ); }
static HRESULT WINAPI wpe_get_Properties( IWebProviderError *i, IMap_HSTRING_HSTRING **v )
{
    struct web_provider_error *e = wpe_from( i );
    if (!e->props) e->props = create_hstring_map();
    if (!e->props) { *v = NULL; return E_OUTOFMEMORY; }
    *v = &e->props->map_iface;
    IMap_HSTRING_HSTRING_AddRef( *v );
    return S_OK;
}
static const IWebProviderErrorVtbl wpe_vtbl =
{ wpe_QI, wpe_AddRef, wpe_Release, wpe_GetIids, wpe_GetName, wpe_GetTrust,
  wpe_get_ErrorCode, wpe_get_ErrorMessage, wpe_get_Properties };

static IWebProviderError *create_web_provider_error( UINT32 code, const WCHAR *msg )
{
    struct web_provider_error *e = calloc( 1, sizeof(*e) );
    if (!e) return NULL;
    e->iface.lpVtbl = &wpe_vtbl;
    e->code = code;
    if (msg) WindowsCreateString( msg, (UINT32)wcslen( msg ), &e->msg );
    e->ref = 1;
    return &e->iface;
}

static HRESULT WINAPI wres_get_ResponseError( IWebTokenRequestResult *i, IWebProviderError **v )
{
    struct web_token_result *impl = wres_from( i );
    if (impl->status == WebTokenRequestStatus_Success)
    {
        *v = NULL;
        return S_OK;
    }
    *v = create_web_provider_error( 0x80070525, L"User interaction required" );
    TRACE( "get_ResponseError -> %p\n", *v );
    return *v ? S_OK : E_OUTOFMEMORY;
}
static HRESULT WINAPI wres_InvalidateCacheAsync( IWebTokenRequestResult *i, IAsyncAction **op ) { *op = NULL; return E_NOTIMPL; }

static const IWebTokenRequestResultVtbl wres_vtbl =
{
    wres_QueryInterface, wres_AddRef, wres_Release,
    wres_GetIids, wres_GetRuntimeClassName, wres_GetTrustLevel,
    wres_get_ResponseData, wres_get_ResponseStatus, wres_get_ResponseError, wres_InvalidateCacheAsync,
};

/* ==================== Completed IAsyncOperation helpers ==================== */

struct async_provider_op
{
    IAsyncOperation_WebAccountProvider op_iface;
    IAsyncInfo info_iface;
    LONG ref;
    IWebAccountProvider *result;
    IAsyncOperationCompletedHandler_WebAccountProvider *cb;
};

static inline struct async_provider_op *ap_from_op( IAsyncOperation_WebAccountProvider *i ) { return CONTAINING_RECORD( i, struct async_provider_op, op_iface ); }
static inline struct async_provider_op *ap_from_info( IAsyncInfo *i ) { return CONTAINING_RECORD( i, struct async_provider_op, info_iface ); }
static HRESULT WINAPI ap_QueryInterface( IAsyncOperation_WebAccountProvider *i, REFIID iid, void **out )
{
    struct async_provider_op *impl = ap_from_op( i );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IAsyncOperation_WebAccountProvider ))
    { *out = &impl->op_iface; IInspectable_AddRef( *out ); return S_OK; }
    if (IsEqualGUID( iid, &IID_IAsyncInfo )) { *out = &impl->info_iface; IInspectable_AddRef( *out ); return S_OK; }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI ap_AddRef( IAsyncOperation_WebAccountProvider *i ) { return InterlockedIncrement( &ap_from_op( i )->ref ); }
static ULONG WINAPI ap_Release( IAsyncOperation_WebAccountProvider *i )
{
    struct async_provider_op *impl = ap_from_op( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        if (impl->result) IWebAccountProvider_Release( impl->result );
        if (impl->cb) IAsyncOperationCompletedHandler_WebAccountProvider_Release( impl->cb );
        free( impl );
    }
    return ref;
}
static HRESULT WINAPI ap_GetIids( IAsyncOperation_WebAccountProvider *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI ap_GetRuntimeClassName( IAsyncOperation_WebAccountProvider *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Foundation.IAsyncOperation`1", 36, n ); }
static HRESULT WINAPI ap_GetTrustLevel( IAsyncOperation_WebAccountProvider *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI ap_put_Completed( IAsyncOperation_WebAccountProvider *i, IAsyncOperationCompletedHandler_WebAccountProvider *h )
{
    struct async_provider_op *impl = ap_from_op( i );
    if (impl->cb) IAsyncOperationCompletedHandler_WebAccountProvider_Release( impl->cb );
    impl->cb = h;
    if (h) { IAsyncOperationCompletedHandler_WebAccountProvider_AddRef( h ); IAsyncOperationCompletedHandler_WebAccountProvider_Invoke( h, i, Completed ); }
    return S_OK;
}
static HRESULT WINAPI ap_get_Completed( IAsyncOperation_WebAccountProvider *i, IAsyncOperationCompletedHandler_WebAccountProvider **h )
{
    *h = ap_from_op( i )->cb;
    if (*h) IAsyncOperationCompletedHandler_WebAccountProvider_AddRef( *h );
    return S_OK;
}
static HRESULT WINAPI ap_GetResults( IAsyncOperation_WebAccountProvider *i, IWebAccountProvider **res )
{
    *res = ap_from_op( i )->result;
    if (*res) IWebAccountProvider_AddRef( *res );
    return S_OK;
}
static const IAsyncOperation_WebAccountProviderVtbl ap_op_vtbl =
{
    ap_QueryInterface, ap_AddRef, ap_Release, ap_GetIids, ap_GetRuntimeClassName, ap_GetTrustLevel,
    ap_put_Completed, ap_get_Completed, ap_GetResults,
};
static HRESULT WINAPI api_QI( IAsyncInfo *i, REFIID iid, void **out ) { return ap_QueryInterface( &ap_from_info( i )->op_iface, iid, out ); }
static ULONG WINAPI api_AddRef( IAsyncInfo *i ) { return ap_AddRef( &ap_from_info( i )->op_iface ); }
static ULONG WINAPI api_Release( IAsyncInfo *i ) { return ap_Release( &ap_from_info( i )->op_iface ); }
static HRESULT WINAPI api_GetIids( IAsyncInfo *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI api_GetName( IAsyncInfo *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Foundation.IAsyncInfo", 29, n ); }
static HRESULT WINAPI api_GetTrust( IAsyncInfo *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI api_get_Id( IAsyncInfo *i, UINT32 *id ) { *id = 1; return S_OK; }
static HRESULT WINAPI api_get_Status( IAsyncInfo *i, AsyncStatus *st ) { *st = Completed; return S_OK; }
static HRESULT WINAPI api_get_ErrorCode( IAsyncInfo *i, HRESULT *hr ) { *hr = S_OK; return S_OK; }
static HRESULT WINAPI api_Cancel( IAsyncInfo *i ) { return S_OK; }
static HRESULT WINAPI api_Close( IAsyncInfo *i ) { return S_OK; }
static const IAsyncInfoVtbl ap_info_vtbl =
{
    api_QI, api_AddRef, api_Release, api_GetIids, api_GetName, api_GetTrust,
    api_get_Id, api_get_Status, api_get_ErrorCode, api_Cancel, api_Close,
};

struct async_result_op
{
    IAsyncOperation_WebTokenRequestResult op_iface;
    IAsyncInfo info_iface;
    LONG ref;
    IWebTokenRequestResult *result;
    IAsyncOperationCompletedHandler_WebTokenRequestResult *cb;
};

static inline struct async_result_op *ar_from_op( IAsyncOperation_WebTokenRequestResult *i ) { return CONTAINING_RECORD( i, struct async_result_op, op_iface ); }
static inline struct async_result_op *ar_from_info( IAsyncInfo *i ) { return CONTAINING_RECORD( i, struct async_result_op, info_iface ); }
static HRESULT WINAPI ar_QueryInterface( IAsyncOperation_WebTokenRequestResult *i, REFIID iid, void **out )
{
    struct async_result_op *impl = ar_from_op( i );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IAsyncOperation_WebTokenRequestResult ))
    { *out = &impl->op_iface; IInspectable_AddRef( *out ); return S_OK; }
    if (IsEqualGUID( iid, &IID_IAsyncInfo )) { *out = &impl->info_iface; IInspectable_AddRef( *out ); return S_OK; }
    FIXME( "async_result_op unhandled iid %s\n", debugstr_guid( iid ) );
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI ar_AddRef( IAsyncOperation_WebTokenRequestResult *i ) { return InterlockedIncrement( &ar_from_op( i )->ref ); }
static ULONG WINAPI ar_Release( IAsyncOperation_WebTokenRequestResult *i )
{
    struct async_result_op *impl = ar_from_op( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        if (impl->result) IWebTokenRequestResult_Release( impl->result );
        if (impl->cb) IAsyncOperationCompletedHandler_WebTokenRequestResult_Release( impl->cb );
        free( impl );
    }
    return ref;
}
static HRESULT WINAPI ar_GetIids( IAsyncOperation_WebTokenRequestResult *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI ar_GetRuntimeClassName( IAsyncOperation_WebTokenRequestResult *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Foundation.IAsyncOperation`1", 36, n ); }
static HRESULT WINAPI ar_GetTrustLevel( IAsyncOperation_WebTokenRequestResult *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI ar_put_Completed( IAsyncOperation_WebTokenRequestResult *i, IAsyncOperationCompletedHandler_WebTokenRequestResult *h )
{
    struct async_result_op *impl = ar_from_op( i );
    TRACE( "ar_put_Completed i=%p h=%p\n", i, h );
    if (impl->cb) IAsyncOperationCompletedHandler_WebTokenRequestResult_Release( impl->cb );
    impl->cb = h;
    if (h) { IAsyncOperationCompletedHandler_WebTokenRequestResult_AddRef( h ); IAsyncOperationCompletedHandler_WebTokenRequestResult_Invoke( h, i, Completed ); }
    return S_OK;
}
static HRESULT WINAPI ar_get_Completed( IAsyncOperation_WebTokenRequestResult *i, IAsyncOperationCompletedHandler_WebTokenRequestResult **h )
{
    *h = ar_from_op( i )->cb;
    if (*h) IAsyncOperationCompletedHandler_WebTokenRequestResult_AddRef( *h );
    return S_OK;
}
static HRESULT WINAPI ar_GetResults( IAsyncOperation_WebTokenRequestResult *i, IWebTokenRequestResult **res )
{
    TRACE( "ar_GetResults i=%p res=%p\n", i, ar_from_op( i )->result );
    *res = ar_from_op( i )->result;
    if (*res) IWebTokenRequestResult_AddRef( *res );
    return S_OK;
}
static const IAsyncOperation_WebTokenRequestResultVtbl ar_op_vtbl =
{
    ar_QueryInterface, ar_AddRef, ar_Release, ar_GetIids, ar_GetRuntimeClassName, ar_GetTrustLevel,
    ar_put_Completed, ar_get_Completed, ar_GetResults,
};
static HRESULT WINAPI ari_QI( IAsyncInfo *i, REFIID iid, void **out ) { return ar_QueryInterface( &ar_from_info( i )->op_iface, iid, out ); }
static ULONG WINAPI ari_AddRef( IAsyncInfo *i ) { return ar_AddRef( &ar_from_info( i )->op_iface ); }
static ULONG WINAPI ari_Release( IAsyncInfo *i ) { return ar_Release( &ar_from_info( i )->op_iface ); }
static const IAsyncInfoVtbl ar_info_vtbl =
{
    ari_QI, ari_AddRef, ari_Release, api_GetIids, api_GetName, api_GetTrust,
    api_get_Id, api_get_Status, api_get_ErrorCode, api_Cancel, api_Close,
};

static HRESULT make_token_result_op_ex( WebTokenRequestStatus status, IWebTokenResponse *resp,
                                        IAsyncOperation_WebTokenRequestResult **out )
{
    struct web_token_result *res;
    struct async_result_op *op;
    if (!out) return E_POINTER;
    if (!(res = calloc( 1, sizeof(*res) ))) return E_OUTOFMEMORY;
    res->IWebTokenRequestResult_iface.lpVtbl = &wres_vtbl;
    res->ref = 1;
    res->status = status;
    res->resp = resp;
    if (resp) IWebTokenResponse_AddRef( resp );

    if (!(op = calloc( 1, sizeof(*op) ))) { IWebTokenRequestResult_Release( &res->IWebTokenRequestResult_iface ); return E_OUTOFMEMORY; }
    op->op_iface.lpVtbl = &ar_op_vtbl;
    op->info_iface.lpVtbl = &ar_info_vtbl;
    op->ref = 1;
    op->result = &res->IWebTokenRequestResult_iface;
    *out = &op->op_iface;
    return S_OK;
}

static HRESULT make_token_result_op( WebTokenRequestStatus status, IAsyncOperation_WebTokenRequestResult **out )
{
    return make_token_result_op_ex( status, NULL, out );
}

/* ==================== Empty IVectorView<WebAccount> & FindAllAccountsResult ==================== */

DEFINE_GUID( IID_IWebAuthStatics2_local, 0xf584184a, 0x8b57, 0x4820, 0xb6, 0xa4, 0x70, 0xa5, 0xb6, 0xfc, 0xf4, 0x4a );
DEFINE_GUID( IID_IWebAuthStatics3_local, 0x2404eeb2, 0x8924, 0x4d93, 0xab, 0x3a, 0x99, 0x68, 0x8b, 0x41, 0x9d, 0x56 );
DEFINE_GUID( IID_IWebAuthStatics4_local, 0x54e633fe, 0x96e0, 0x41e8, 0x98, 0x32, 0x12, 0x98, 0x89, 0x7c, 0x2a, 0xaf );
DEFINE_GUID( IID_IWebAccountMonitor_local,  0x7445f5fd, 0xaa9d, 0x4619, 0x8d, 0x5d, 0xc1, 0x38, 0xa4, 0xed, 0xe3, 0xe5 );
DEFINE_GUID( IID_IWebAccountMonitor2_local, 0xa7adc1f8, 0x24b8, 0x4f01, 0x9a, 0xe5, 0x24, 0x54, 0x5e, 0x71, 0x23, 0x3a );
DEFINE_GUID( IID_IFindAllAccountsResult_local, 0xa5812b5d, 0xb72e, 0x420c, 0x86, 0xab, 0xaa, 0xc0, 0xd7, 0xb7, 0x26, 0x1f );
DEFINE_GUID( IID_IAsyncOp_FindAllAccounts, 0x9affb572, 0x58c3, 0x5c6c, 0x93, 0x97, 0x2b, 0x77, 0x04, 0xaa, 0x35, 0xc3 );
DEFINE_GUID( IID_IVectorView_WebAccount,   0xe0798d3d, 0x2b4a, 0x589a, 0xab, 0x12, 0x02, 0xdc, 0xcc, 0x15, 0x8a, 0xfc );
DEFINE_GUID( IID_IIterable_WebAccount,     0xcb15d439, 0xa910, 0x542a, 0x89, 0xed, 0x7c, 0xfe, 0x67, 0x84, 0x8a, 0x83 );
DEFINE_GUID( IID_IIterator_WebAccount,     0xbfb82cca, 0xaebc, 0x567c, 0x95, 0xd9, 0xeb, 0xa2, 0x5c, 0x36, 0x5f, 0xaa );

typedef struct IEmptyIter_WA IEmptyIter_WA;
typedef struct IEmptyIter_WAVtbl
{
    HRESULT (WINAPI *QueryInterface)(IEmptyIter_WA *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IEmptyIter_WA *);
    ULONG (WINAPI *Release)(IEmptyIter_WA *);
    HRESULT (WINAPI *GetIids)(IEmptyIter_WA *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IEmptyIter_WA *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IEmptyIter_WA *, TrustLevel *);
    HRESULT (WINAPI *get_Current)(IEmptyIter_WA *, IWebAccount **);
    HRESULT (WINAPI *get_HasCurrent)(IEmptyIter_WA *, boolean *);
    HRESULT (WINAPI *MoveNext)(IEmptyIter_WA *, boolean *);
    HRESULT (WINAPI *GetMany)(IEmptyIter_WA *, UINT32, IWebAccount **, UINT32 *);
} IEmptyIter_WAVtbl;
struct IEmptyIter_WA { const IEmptyIter_WAVtbl *lpVtbl; };

static HRESULT WINAPI ewa_it_QI(IEmptyIter_WA *i, REFIID iid, void **out)
{
    if (IsEqualGUID(iid, &IID_IUnknown) || IsEqualGUID(iid, &IID_IInspectable) ||
        IsEqualGUID(iid, &IID_IAgileObject) || IsEqualGUID(iid, &IID_IIterator_WebAccount))
    { *out = i; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI ewa_it_AddRef(IEmptyIter_WA *i) { return 2; }
static ULONG WINAPI ewa_it_Release(IEmptyIter_WA *i) { return 1; }
static HRESULT WINAPI ewa_it_GetIids(IEmptyIter_WA *i, ULONG *c, IID **ids) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI ewa_it_GetName(IEmptyIter_WA *i, HSTRING *n) { *n = NULL; return S_OK; }
static HRESULT WINAPI ewa_it_GetTrust(IEmptyIter_WA *i, TrustLevel *l) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI ewa_it_Current(IEmptyIter_WA *i, IWebAccount **v) { *v = NULL; return E_BOUNDS; }
static HRESULT WINAPI ewa_it_HasCurrent(IEmptyIter_WA *i, boolean *v) { *v = FALSE; return S_OK; }
static HRESULT WINAPI ewa_it_MoveNext(IEmptyIter_WA *i, boolean *v) { *v = FALSE; return S_OK; }
static HRESULT WINAPI ewa_it_GetMany(IEmptyIter_WA *i, UINT32 c, IWebAccount **items, UINT32 *act) { *act = 0; return S_OK; }
static const IEmptyIter_WAVtbl ewa_it_vtbl =
{ ewa_it_QI, ewa_it_AddRef, ewa_it_Release, ewa_it_GetIids, ewa_it_GetName, ewa_it_GetTrust,
  ewa_it_Current, ewa_it_HasCurrent, ewa_it_MoveNext, ewa_it_GetMany };
static IEmptyIter_WA empty_wa_iter = { &ewa_it_vtbl };

typedef struct IEmptyVec_WA IEmptyVec_WA;
typedef struct IEmptyVec_WAVtbl
{
    HRESULT (WINAPI *QueryInterface)(IEmptyVec_WA *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IEmptyVec_WA *);
    ULONG (WINAPI *Release)(IEmptyVec_WA *);
    HRESULT (WINAPI *GetIids)(IEmptyVec_WA *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IEmptyVec_WA *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IEmptyVec_WA *, TrustLevel *);
    HRESULT (WINAPI *GetAt)(IEmptyVec_WA *, UINT32, IWebAccount **);
    HRESULT (WINAPI *get_Size)(IEmptyVec_WA *, UINT32 *);
    HRESULT (WINAPI *IndexOf)(IEmptyVec_WA *, IWebAccount *, UINT32 *, boolean *);
    HRESULT (WINAPI *GetMany)(IEmptyVec_WA *, UINT32, UINT32, IWebAccount **, UINT32 *);
} IEmptyVec_WAVtbl;
struct IEmptyVec_WA { const IEmptyVec_WAVtbl *lpVtbl; };

typedef struct IEmptyAble_WA IEmptyAble_WA;
typedef struct IEmptyAble_WAVtbl
{
    HRESULT (WINAPI *QueryInterface)(IEmptyAble_WA *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IEmptyAble_WA *);
    ULONG (WINAPI *Release)(IEmptyAble_WA *);
    HRESULT (WINAPI *GetIids)(IEmptyAble_WA *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IEmptyAble_WA *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IEmptyAble_WA *, TrustLevel *);
    HRESULT (WINAPI *First)(IEmptyAble_WA *, IEmptyIter_WA **);
} IEmptyAble_WAVtbl;
struct IEmptyAble_WA { const IEmptyAble_WAVtbl *lpVtbl; };

struct empty_wa_vec { IEmptyVec_WA vec; IEmptyAble_WA able; };
static HRESULT WINAPI ewa_vec_QI(IEmptyVec_WA *i, REFIID iid, void **out);
static ULONG WINAPI ewa_vec_AddRef(IEmptyVec_WA *i) { return 2; }
static ULONG WINAPI ewa_vec_Release(IEmptyVec_WA *i) { return 1; }
static HRESULT WINAPI ewa_vec_GetIids(IEmptyVec_WA *i, ULONG *c, IID **ids) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI ewa_vec_GetName(IEmptyVec_WA *i, HSTRING *n) { *n = NULL; return S_OK; }
static HRESULT WINAPI ewa_vec_GetTrust(IEmptyVec_WA *i, TrustLevel *l) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI ewa_vec_GetAt(IEmptyVec_WA *i, UINT32 idx, IWebAccount **v) { *v = NULL; return E_BOUNDS; }
static HRESULT WINAPI ewa_vec_Size(IEmptyVec_WA *i, UINT32 *v) { *v = 0; return S_OK; }
static HRESULT WINAPI ewa_vec_IndexOf(IEmptyVec_WA *i, IWebAccount *a, UINT32 *idx, boolean *f) { *idx = 0; *f = FALSE; return S_OK; }
static HRESULT WINAPI ewa_vec_GetMany(IEmptyVec_WA *i, UINT32 s, UINT32 c, IWebAccount **items, UINT32 *act) { *act = 0; return S_OK; }
static const IEmptyVec_WAVtbl ewa_vec_vtbl =
{ ewa_vec_QI, ewa_vec_AddRef, ewa_vec_Release, ewa_vec_GetIids, ewa_vec_GetName, ewa_vec_GetTrust,
  ewa_vec_GetAt, ewa_vec_Size, ewa_vec_IndexOf, ewa_vec_GetMany };

static HRESULT WINAPI ewa_able_QI(IEmptyAble_WA *i, REFIID iid, void **out);
static ULONG WINAPI ewa_able_AddRef(IEmptyAble_WA *i) { return 2; }
static ULONG WINAPI ewa_able_Release(IEmptyAble_WA *i) { return 1; }
static HRESULT WINAPI ewa_able_GetIids(IEmptyAble_WA *i, ULONG *c, IID **ids) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI ewa_able_GetName(IEmptyAble_WA *i, HSTRING *n) { *n = NULL; return S_OK; }
static HRESULT WINAPI ewa_able_GetTrust(IEmptyAble_WA *i, TrustLevel *l) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI ewa_able_First(IEmptyAble_WA *i, IEmptyIter_WA **out) { *out = &empty_wa_iter; return S_OK; }
static const IEmptyAble_WAVtbl ewa_able_vtbl =
{ ewa_able_QI, ewa_able_AddRef, ewa_able_Release, ewa_able_GetIids, ewa_able_GetName, ewa_able_GetTrust, ewa_able_First };

static struct empty_wa_vec empty_wa_vec_obj = { { &ewa_vec_vtbl }, { &ewa_able_vtbl } };
static HRESULT WINAPI ewa_vec_QI(IEmptyVec_WA *i, REFIID iid, void **out)
{
    if (IsEqualGUID(iid, &IID_IUnknown) || IsEqualGUID(iid, &IID_IInspectable) ||
        IsEqualGUID(iid, &IID_IAgileObject) || IsEqualGUID(iid, &IID_IVectorView_WebAccount))
    { *out = &empty_wa_vec_obj.vec; return S_OK; }
    if (IsEqualGUID(iid, &IID_IIterable_WebAccount))
    { *out = &empty_wa_vec_obj.able; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static HRESULT WINAPI ewa_able_QI(IEmptyAble_WA *i, REFIID iid, void **out)
{ return ewa_vec_QI(&empty_wa_vec_obj.vec, iid, out); }

typedef struct IFindAllAccountsResult_local IFindAllAccountsResult_local;
typedef struct IFindAllAccountsResult_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IFindAllAccountsResult_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IFindAllAccountsResult_local *);
    ULONG (WINAPI *Release)(IFindAllAccountsResult_local *);
    HRESULT (WINAPI *GetIids)(IFindAllAccountsResult_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IFindAllAccountsResult_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IFindAllAccountsResult_local *, TrustLevel *);
    HRESULT (WINAPI *get_Accounts)(IFindAllAccountsResult_local *, IEmptyVec_WA **);
    HRESULT (WINAPI *get_Status)(IFindAllAccountsResult_local *, INT32 *);
    HRESULT (WINAPI *get_ProviderError)(IFindAllAccountsResult_local *, IWebProviderError **);
} IFindAllAccountsResult_localVtbl;
struct IFindAllAccountsResult_local { const IFindAllAccountsResult_localVtbl *lpVtbl; };

static HRESULT WINAPI far_QI(IFindAllAccountsResult_local *i, REFIID iid, void **out)
{
    if (IsEqualGUID(iid, &IID_IUnknown) || IsEqualGUID(iid, &IID_IInspectable) ||
        IsEqualGUID(iid, &IID_IAgileObject) || IsEqualGUID(iid, &IID_IFindAllAccountsResult_local))
    { *out = i; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI far_AddRef(IFindAllAccountsResult_local *i) { return 2; }
static ULONG WINAPI far_Release(IFindAllAccountsResult_local *i) { return 1; }
static HRESULT WINAPI far_GetIids(IFindAllAccountsResult_local *i, ULONG *c, IID **ids) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI far_GetName(IFindAllAccountsResult_local *i, HSTRING *n) { return WindowsCreateString(L"Windows.Security.Authentication.Web.Core.FindAllAccountsResult", 62, n); }
static HRESULT WINAPI far_GetTrust(IFindAllAccountsResult_local *i, TrustLevel *l) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI far_get_Accounts(IFindAllAccountsResult_local *i, IEmptyVec_WA **v) { *v = &empty_wa_vec_obj.vec; return S_OK; }
static HRESULT WINAPI far_get_Status(IFindAllAccountsResult_local *i, INT32 *v) { *v = 0 /* Success */; return S_OK; }
static HRESULT WINAPI far_get_ProviderError(IFindAllAccountsResult_local *i, IWebProviderError **v) { *v = NULL; return S_OK; }
static const IFindAllAccountsResult_localVtbl far_vtbl =
{ far_QI, far_AddRef, far_Release, far_GetIids, far_GetName, far_GetTrust,
  far_get_Accounts, far_get_Status, far_get_ProviderError };
static IFindAllAccountsResult_local empty_find_all_res = { &far_vtbl };

typedef struct IAsyncOp_FAR IAsyncOp_FAR;
typedef struct IFarHandler IFarHandler;
typedef struct IFarHandlerVtbl
{
    HRESULT (WINAPI *QueryInterface)(IFarHandler *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IFarHandler *);
    ULONG (WINAPI *Release)(IFarHandler *);
    HRESULT (WINAPI *Invoke)(IFarHandler *, IAsyncOp_FAR *, AsyncStatus);
} IFarHandlerVtbl;
struct IFarHandler { const IFarHandlerVtbl *lpVtbl; };

typedef struct IAsyncOp_FARVtbl
{
    HRESULT (WINAPI *QueryInterface)(IAsyncOp_FAR *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IAsyncOp_FAR *);
    ULONG (WINAPI *Release)(IAsyncOp_FAR *);
    HRESULT (WINAPI *GetIids)(IAsyncOp_FAR *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IAsyncOp_FAR *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IAsyncOp_FAR *, TrustLevel *);
    HRESULT (WINAPI *put_Completed)(IAsyncOp_FAR *, IFarHandler *);
    HRESULT (WINAPI *get_Completed)(IAsyncOp_FAR *, IFarHandler **);
    HRESULT (WINAPI *GetResults)(IAsyncOp_FAR *, IFindAllAccountsResult_local **);
} IAsyncOp_FARVtbl;
struct IAsyncOp_FAR { const IAsyncOp_FARVtbl *lpVtbl; IAsyncInfo info_iface; IFarHandler *cb; LONG ref; };

static inline IAsyncOp_FAR *farop_from_info(IAsyncInfo *i) { return CONTAINING_RECORD(i, IAsyncOp_FAR, info_iface); }
static HRESULT WINAPI farop_QI(IAsyncOp_FAR *i, REFIID iid, void **out)
{
    if (IsEqualGUID(iid, &IID_IUnknown) || IsEqualGUID(iid, &IID_IInspectable) ||
        IsEqualGUID(iid, &IID_IAgileObject) || IsEqualGUID(iid, &IID_IAsyncOp_FindAllAccounts))
    { InterlockedIncrement(&i->ref); *out = i; return S_OK; }
    if (IsEqualGUID(iid, &IID_IAsyncInfo))
    { InterlockedIncrement(&i->ref); *out = &i->info_iface; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI farop_AddRef(IAsyncOp_FAR *i) { return InterlockedIncrement(&i->ref); }
static ULONG WINAPI farop_Release(IAsyncOp_FAR *i)
{
    ULONG r = InterlockedDecrement(&i->ref);
    if (!r) { if (i->cb) i->cb->lpVtbl->Release(i->cb); free(i); }
    return r;
}
static HRESULT WINAPI farop_GetIids(IAsyncOp_FAR *i, ULONG *c, IID **ids) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI farop_GetName(IAsyncOp_FAR *i, HSTRING *n) { *n = NULL; return S_OK; }
static HRESULT WINAPI farop_GetTrust(IAsyncOp_FAR *i, TrustLevel *l) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI farop_put_Completed(IAsyncOp_FAR *i, IFarHandler *h)
{
    if (i->cb) i->cb->lpVtbl->Release(i->cb);
    i->cb = h;
    if (h) { h->lpVtbl->AddRef(h); h->lpVtbl->Invoke(h, i, Completed); }
    return S_OK;
}
static HRESULT WINAPI farop_get_Completed(IAsyncOp_FAR *i, IFarHandler **h)
{
    *h = i->cb;
    if (*h) (*h)->lpVtbl->AddRef(*h);
    return S_OK;
}
struct single_wa_iter { IEmptyIter_WA iface; IWebAccount *item; UINT32 pos; LONG ref; };
static HRESULT WINAPI swa_it_QI(IEmptyIter_WA *i, REFIID iid, void **out)
{
    struct single_wa_iter *it = (struct single_wa_iter *)i;
    if (IsEqualGUID(iid, &IID_IUnknown) || IsEqualGUID(iid, &IID_IInspectable) ||
        IsEqualGUID(iid, &IID_IAgileObject) || IsEqualGUID(iid, &IID_IIterator_WebAccount))
    { InterlockedIncrement(&it->ref); *out = i; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI swa_it_AddRef(IEmptyIter_WA *i) { return InterlockedIncrement(&((struct single_wa_iter *)i)->ref); }
static ULONG WINAPI swa_it_Release(IEmptyIter_WA *i)
{
    struct single_wa_iter *it = (struct single_wa_iter *)i;
    ULONG r = InterlockedDecrement(&it->ref);
    if (!r) { if (it->item) IWebAccount_Release(it->item); free(it); }
    return r;
}
static HRESULT WINAPI swa_it_Current(IEmptyIter_WA *i, IWebAccount **v)
{
    struct single_wa_iter *it = (struct single_wa_iter *)i;
    if (!it->item || it->pos > 0) { *v = NULL; return E_BOUNDS; }
    *v = it->item; IWebAccount_AddRef(*v); return S_OK;
}
static HRESULT WINAPI swa_it_Has(IEmptyIter_WA *i, boolean *v)
{ struct single_wa_iter *it = (struct single_wa_iter *)i; *v = (it->item && it->pos == 0) ? TRUE : FALSE; return S_OK; }
static HRESULT WINAPI swa_it_Next(IEmptyIter_WA *i, boolean *v)
{ struct single_wa_iter *it = (struct single_wa_iter *)i; if (it->pos == 0) it->pos = 1; *v = FALSE; return S_OK; }
static HRESULT WINAPI swa_it_Many(IEmptyIter_WA *i, UINT32 c, IWebAccount **items, UINT32 *act)
{
    struct single_wa_iter *it = (struct single_wa_iter *)i;
    if (it->item && it->pos == 0 && c >= 1 && items) { items[0] = it->item; IWebAccount_AddRef(it->item); it->pos = 1; *act = 1; }
    else *act = 0;
    return S_OK;
}
static const IEmptyIter_WAVtbl swa_it_vtbl =
{ swa_it_QI, swa_it_AddRef, swa_it_Release, ewa_it_GetIids, ewa_it_GetName, ewa_it_GetTrust,
  swa_it_Current, swa_it_Has, swa_it_Next, swa_it_Many };

struct dyn_wa_vec { IEmptyVec_WA vec; IEmptyAble_WA able; IWebAccount *item; LONG ref; };
static inline struct dyn_wa_vec *dwa_from_vec(IEmptyVec_WA *i) { return CONTAINING_RECORD(i, struct dyn_wa_vec, vec); }
static inline struct dyn_wa_vec *dwa_from_able(IEmptyAble_WA *i) { return CONTAINING_RECORD(i, struct dyn_wa_vec, able); }
static HRESULT WINAPI dwa_vec_QI(IEmptyVec_WA *i, REFIID iid, void **out)
{
    struct dyn_wa_vec *v = dwa_from_vec(i);
    if (IsEqualGUID(iid, &IID_IUnknown) || IsEqualGUID(iid, &IID_IInspectable) ||
        IsEqualGUID(iid, &IID_IAgileObject) || IsEqualGUID(iid, &IID_IVectorView_WebAccount))
    { InterlockedIncrement(&v->ref); *out = &v->vec; return S_OK; }
    if (IsEqualGUID(iid, &IID_IIterable_WebAccount))
    { InterlockedIncrement(&v->ref); *out = &v->able; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI dwa_vec_AddRef(IEmptyVec_WA *i) { return InterlockedIncrement(&dwa_from_vec(i)->ref); }
static ULONG WINAPI dwa_vec_Release(IEmptyVec_WA *i)
{
    struct dyn_wa_vec *v = dwa_from_vec(i);
    ULONG r = InterlockedDecrement(&v->ref);
    if (!r) { if (v->item) IWebAccount_Release(v->item); free(v); }
    return r;
}
static HRESULT WINAPI dwa_vec_GetAt(IEmptyVec_WA *i, UINT32 idx, IWebAccount **out)
{
    struct dyn_wa_vec *v = dwa_from_vec(i);
    if (!v->item || idx > 0) { *out = NULL; return E_BOUNDS; }
    *out = v->item; IWebAccount_AddRef(*out); return S_OK;
}
static HRESULT WINAPI dwa_vec_Size(IEmptyVec_WA *i, UINT32 *s) { *s = dwa_from_vec(i)->item ? 1 : 0; return S_OK; }
static HRESULT WINAPI dwa_vec_IndexOf(IEmptyVec_WA *i, IWebAccount *a, UINT32 *idx, boolean *f)
{ struct dyn_wa_vec *v = dwa_from_vec(i); *idx = 0; *f = (v->item && v->item == a) ? TRUE : FALSE; return S_OK; }
static HRESULT WINAPI dwa_vec_Many(IEmptyVec_WA *i, UINT32 s, UINT32 c, IWebAccount **items, UINT32 *act)
{
    struct dyn_wa_vec *v = dwa_from_vec(i);
    if (v->item && s == 0 && c >= 1 && items) { items[0] = v->item; IWebAccount_AddRef(v->item); *act = 1; }
    else *act = 0;
    return S_OK;
}
static const IEmptyVec_WAVtbl dwa_vec_vtbl =
{ dwa_vec_QI, dwa_vec_AddRef, dwa_vec_Release, ewa_vec_GetIids, ewa_vec_GetName, ewa_vec_GetTrust,
  dwa_vec_GetAt, dwa_vec_Size, dwa_vec_IndexOf, dwa_vec_Many };
static HRESULT WINAPI dwa_able_QI(IEmptyAble_WA *i, REFIID iid, void **out) { return dwa_vec_QI(&dwa_from_able(i)->vec, iid, out); }
static ULONG WINAPI dwa_able_AddRef(IEmptyAble_WA *i) { return dwa_vec_AddRef(&dwa_from_able(i)->vec); }
static ULONG WINAPI dwa_able_Release(IEmptyAble_WA *i) { return dwa_vec_Release(&dwa_from_able(i)->vec); }
static HRESULT WINAPI dwa_able_First(IEmptyAble_WA *i, IEmptyIter_WA **out)
{
    struct dyn_wa_vec *v = dwa_from_able(i);
    struct single_wa_iter *it = calloc(1, sizeof(*it));
    if (!it) return E_OUTOFMEMORY;
    it->iface.lpVtbl = &swa_it_vtbl; it->item = v->item;
    if (it->item) IWebAccount_AddRef(it->item);
    it->ref = 1; *out = &it->iface; return S_OK;
}
static const IEmptyAble_WAVtbl dwa_able_vtbl =
{ dwa_able_QI, dwa_able_AddRef, dwa_able_Release, ewa_able_GetIids, ewa_able_GetName, ewa_able_GetTrust, dwa_able_First };

struct dyn_far { IFindAllAccountsResult_local iface; IWebAccount *item; LONG ref; };
static HRESULT WINAPI dfar_QI(IFindAllAccountsResult_local *i, REFIID iid, void **out)
{
    struct dyn_far *f = (struct dyn_far *)i;
    if (IsEqualGUID(iid, &IID_IUnknown) || IsEqualGUID(iid, &IID_IInspectable) ||
        IsEqualGUID(iid, &IID_IAgileObject) || IsEqualGUID(iid, &IID_IFindAllAccountsResult_local))
    { InterlockedIncrement(&f->ref); *out = i; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI dfar_AddRef(IFindAllAccountsResult_local *i) { return InterlockedIncrement(&((struct dyn_far *)i)->ref); }
static ULONG WINAPI dfar_Release(IFindAllAccountsResult_local *i)
{
    struct dyn_far *f = (struct dyn_far *)i;
    ULONG r = InterlockedDecrement(&f->ref);
    if (!r) { if (f->item) IWebAccount_Release(f->item); free(f); }
    return r;
}
static HRESULT WINAPI dfar_get_Accounts(IFindAllAccountsResult_local *i, IEmptyVec_WA **v)
{
    struct dyn_far *f = (struct dyn_far *)i;
    struct dyn_wa_vec *vec = calloc(1, sizeof(*vec));
    if (!vec) { *v = NULL; return E_OUTOFMEMORY; }
    vec->vec.lpVtbl = &dwa_vec_vtbl; vec->able.lpVtbl = &dwa_able_vtbl;
    vec->item = f->item; if (vec->item) IWebAccount_AddRef(vec->item);
    vec->ref = 1; *v = &vec->vec; return S_OK;
}
static const IFindAllAccountsResult_localVtbl dfar_vtbl =
{ dfar_QI, dfar_AddRef, dfar_Release, far_GetIids, far_GetName, far_GetTrust,
  dfar_get_Accounts, far_get_Status, far_get_ProviderError };

static HRESULT WINAPI farop_GetResults(IAsyncOp_FAR *i, IFindAllAccountsResult_local **res)
{
    struct dyn_far *f = calloc(1, sizeof(*f));
    char *xuid = NULL, *gt = NULL, *uhs = NULL;
    if (!f) { *res = &empty_find_all_res; return S_OK; }
    f->iface.lpVtbl = &dfar_vtbl;
    f->ref = 1;
    if (wam_xodus_get_user(&xuid, &gt, &uhs))
    {
        f->item = create_xodus_web_account(NULL, xuid, gt, uhs);
        free(xuid); free(gt); free(uhs);
    }
    *res = &f->iface;
    return S_OK;
}
static const IAsyncOp_FARVtbl farop_vtbl =
{ farop_QI, farop_AddRef, farop_Release, farop_GetIids, farop_GetName, farop_GetTrust,
  farop_put_Completed, farop_get_Completed, farop_GetResults };
static HRESULT WINAPI faropi_QI(IAsyncInfo *i, REFIID iid, void **out) { return farop_QI(farop_from_info(i), iid, out); }
static ULONG WINAPI faropi_AddRef(IAsyncInfo *i) { return farop_AddRef(farop_from_info(i)); }
static ULONG WINAPI faropi_Release(IAsyncInfo *i) { return farop_Release(farop_from_info(i)); }
static const IAsyncInfoVtbl farop_info_vtbl =
{ faropi_QI, faropi_AddRef, faropi_Release, api_GetIids, api_GetName, api_GetTrust,
  api_get_Id, api_get_Status, api_get_ErrorCode, api_Cancel, api_Close };

static HRESULT make_find_all_accounts_op(IInspectable **out)
{
    IAsyncOp_FAR *op = calloc(1, sizeof(*op));
    if (!op) return E_OUTOFMEMORY;
    op->lpVtbl = &farop_vtbl;
    op->info_iface.lpVtbl = &farop_info_vtbl;
    op->ref = 1;
    *out = (IInspectable *)op;
    return S_OK;
}

/* ==================== WebAccountMonitor ==================== */

typedef struct IWebAccountMonitor_local IWebAccountMonitor_local;
typedef struct IWebAccountMonitor_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebAccountMonitor_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebAccountMonitor_local *);
    ULONG (WINAPI *Release)(IWebAccountMonitor_local *);
    HRESULT (WINAPI *GetIids)(IWebAccountMonitor_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebAccountMonitor_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebAccountMonitor_local *, TrustLevel *);
    HRESULT (WINAPI *add_Updated)(IWebAccountMonitor_local *, IUnknown *, EventRegistrationToken *);
    HRESULT (WINAPI *remove_Updated)(IWebAccountMonitor_local *, EventRegistrationToken);
    HRESULT (WINAPI *add_Removed)(IWebAccountMonitor_local *, IUnknown *, EventRegistrationToken *);
    HRESULT (WINAPI *remove_Removed)(IWebAccountMonitor_local *, EventRegistrationToken);
    HRESULT (WINAPI *add_DefaultSignInAccountChanged)(IWebAccountMonitor_local *, IUnknown *, EventRegistrationToken *);
    HRESULT (WINAPI *remove_DefaultSignInAccountChanged)(IWebAccountMonitor_local *, EventRegistrationToken);
} IWebAccountMonitor_localVtbl;
struct IWebAccountMonitor_local { const IWebAccountMonitor_localVtbl *lpVtbl; };

static HRESULT WINAPI wam_mon_QI(IWebAccountMonitor_local *i, REFIID iid, void **out)
{
    if (IsEqualGUID(iid, &IID_IUnknown) || IsEqualGUID(iid, &IID_IInspectable) ||
        IsEqualGUID(iid, &IID_IAgileObject) || IsEqualGUID(iid, &IID_IWebAccountMonitor_local))
    { *out = i; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI wam_mon_AddRef(IWebAccountMonitor_local *i) { return 2; }
static ULONG WINAPI wam_mon_Release(IWebAccountMonitor_local *i) { return 1; }
static HRESULT WINAPI wam_mon_GetIids(IWebAccountMonitor_local *i, ULONG *c, IID **ids) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wam_mon_GetName(IWebAccountMonitor_local *i, HSTRING *n) { *n = NULL; return S_OK; }
static HRESULT WINAPI wam_mon_GetTrust(IWebAccountMonitor_local *i, TrustLevel *l) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wam_mon_add(IWebAccountMonitor_local *i, IUnknown *h, EventRegistrationToken *tok) { tok->value = 1; return S_OK; }
static HRESULT WINAPI wam_mon_rem(IWebAccountMonitor_local *i, EventRegistrationToken tok) { return S_OK; }
static const IWebAccountMonitor_localVtbl wam_mon_vtbl =
{ wam_mon_QI, wam_mon_AddRef, wam_mon_Release, wam_mon_GetIids, wam_mon_GetName, wam_mon_GetTrust,
  wam_mon_add, wam_mon_rem, wam_mon_add, wam_mon_rem, wam_mon_add, wam_mon_rem };
static IWebAccountMonitor_local wam_monitor_obj = { &wam_mon_vtbl };

/* ==================== WebAuthenticationCoreManagerStatics (1..4) ==================== */

typedef struct IWebAuthStatics2_local IWebAuthStatics2_local;
typedef struct IWebAuthStatics2_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebAuthStatics2_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebAuthStatics2_local *);
    ULONG (WINAPI *Release)(IWebAuthStatics2_local *);
    HRESULT (WINAPI *GetIids)(IWebAuthStatics2_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebAuthStatics2_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebAuthStatics2_local *, TrustLevel *);
    HRESULT (WINAPI *FindAccountProviderWithAuthorityForUserAsync)(IWebAuthStatics2_local *, HSTRING, HSTRING, IInspectable *, IAsyncOperation_WebAccountProvider **);
} IWebAuthStatics2_localVtbl;
struct IWebAuthStatics2_local { const IWebAuthStatics2_localVtbl *lpVtbl; };

typedef struct IWebAuthStatics3_local IWebAuthStatics3_local;
typedef struct IWebAuthStatics3_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebAuthStatics3_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebAuthStatics3_local *);
    ULONG (WINAPI *Release)(IWebAuthStatics3_local *);
    HRESULT (WINAPI *GetIids)(IWebAuthStatics3_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebAuthStatics3_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebAuthStatics3_local *, TrustLevel *);
    HRESULT (WINAPI *CreateWebAccountMonitor)(IWebAuthStatics3_local *, IInspectable *, IWebAccountMonitor_local **);
} IWebAuthStatics3_localVtbl;
struct IWebAuthStatics3_local { const IWebAuthStatics3_localVtbl *lpVtbl; };

typedef struct IWebAuthStatics4_local IWebAuthStatics4_local;
typedef struct IWebAuthStatics4_localVtbl
{
    HRESULT (WINAPI *QueryInterface)(IWebAuthStatics4_local *, REFIID, void **);
    ULONG (WINAPI *AddRef)(IWebAuthStatics4_local *);
    ULONG (WINAPI *Release)(IWebAuthStatics4_local *);
    HRESULT (WINAPI *GetIids)(IWebAuthStatics4_local *, ULONG *, IID **);
    HRESULT (WINAPI *GetRuntimeClassName)(IWebAuthStatics4_local *, HSTRING *);
    HRESULT (WINAPI *GetTrustLevel)(IWebAuthStatics4_local *, TrustLevel *);
    HRESULT (WINAPI *FindAllAccountsAsync)(IWebAuthStatics4_local *, IWebAccountProvider *, IInspectable **);
    HRESULT (WINAPI *FindAllAccountsWithClientIdAsync)(IWebAuthStatics4_local *, IWebAccountProvider *, HSTRING, IInspectable **);
    HRESULT (WINAPI *FindSystemAccountProviderAsync)(IWebAuthStatics4_local *, HSTRING, IAsyncOperation_WebAccountProvider **);
    HRESULT (WINAPI *FindSystemAccountProviderWithAuthorityAsync)(IWebAuthStatics4_local *, HSTRING, HSTRING, IAsyncOperation_WebAccountProvider **);
    HRESULT (WINAPI *FindSystemAccountProviderWithAuthorityForUserAsync)(IWebAuthStatics4_local *, HSTRING, HSTRING, IInspectable *, IAsyncOperation_WebAccountProvider **);
} IWebAuthStatics4_localVtbl;
struct IWebAuthStatics4_local { const IWebAuthStatics4_localVtbl *lpVtbl; };

struct wam_statics
{
    IActivationFactory IActivationFactory_iface;
    IWebAuthenticationCoreManagerStatics statics_iface;
    IWebAuthStatics2_local statics2_iface;
    IWebAuthStatics3_local statics3_iface;
    IWebAuthStatics4_local statics4_iface;
};

static HRESULT WINAPI wam_QI( IActivationFactory *i, REFIID iid, void **out );
static ULONG WINAPI wam_AddRef( IActivationFactory *i ) { return 2; }
static ULONG WINAPI wam_Release( IActivationFactory *i ) { return 1; }
static HRESULT WINAPI wam_GetIids( IActivationFactory *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wam_GetName( IActivationFactory *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebAuthenticationCoreManager", 69, n ); }
static HRESULT WINAPI wam_GetTrust( IActivationFactory *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wam_Activate( IActivationFactory *i, IInspectable **out ) { *out = NULL; return E_NOTIMPL; }

static const IActivationFactoryVtbl wam_factory_vtbl =
{
    wam_QI, wam_AddRef, wam_Release, wam_GetIids, wam_GetName, wam_GetTrust, wam_Activate,
};

static HRESULT WINAPI wams_QI( IWebAuthenticationCoreManagerStatics *i, REFIID iid, void **out );
static ULONG WINAPI wams_AddRef( IWebAuthenticationCoreManagerStatics *i ) { return 2; }
static ULONG WINAPI wams_Release( IWebAuthenticationCoreManagerStatics *i ) { return 1; }
static HRESULT WINAPI wams_GetIids( IWebAuthenticationCoreManagerStatics *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wams_GetName( IWebAuthenticationCoreManagerStatics *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebAuthenticationCoreManager", 69, n ); }
static HRESULT WINAPI wams_GetTrust( IWebAuthenticationCoreManagerStatics *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT wam_acquire_token_via_xodus( IWebTokenRequest *req, IWebAccount *acc_in,
                                            WebTokenRequestStatus fallback_status,
                                            IAsyncOperation_WebTokenRequestResult **op )
{
    HSTRING h_scope = NULL, h_cid = NULL;
    IWebAccountProvider *prov = NULL;
    char *scope = NULL, *cid = NULL;
    char *xuid = NULL, *gt = NULL, *uhs = NULL;
    char *resp_xml = NULL, *token_str = NULL;
    HRESULT hr;

    if (req)
    {
        IWebTokenRequest_get_Scope( req, &h_scope );
        IWebTokenRequest_get_ClientId( req, &h_cid );
        IWebTokenRequest_get_WebAccountProvider( req, &prov );
    }
    scope = wam_hstring_to_utf8( h_scope );
    cid = wam_hstring_to_utf8( h_cid );
    TRACE( "xodus token request scope=%s client_id=%s\n", debugstr_a(scope), debugstr_a(cid) );

    if (!wam_xodus_get_user( &xuid, &gt, &uhs ))
    {
        TRACE( "xodus-service has no signed-in user -> status %d\n", fallback_status );
        goto fail;
    }

    /* Check if caller asks for an XSTS relying party directly or an MSA scope */
    if ((strstr( scope, "http://xboxlive.com" ) || strstr( scope, "https://xboxlive.com" ) ||
         strstr( scope, "rp://" )) && !strstr( scope, "service::" ))
    {
        char *esc_rp = wam_xml_escape( scope );
        char req_xml[1024];
        snprintf( req_xml, sizeof(req_xml),
                  "<XstsRpRequest><RelyingParty>%s</RelyingParty><ForceRefresh>false</ForceRefresh></XstsRpRequest>",
                  esc_rp ? esc_rp : "" );
        free( esc_rp );
        if (SUCCEEDED( FavorXodusRequest( XODUS_MSG_XSTS_RP_REQ, req_xml, &resp_xml ) ) && resp_xml)
            token_str = wam_xml_tag( resp_xml, "Token" );
    }
    else
    {
        char *esc_scope = wam_xml_escape( scope );
        char *esc_cid = wam_xml_escape( cid );
        char req_xml[2048];
        snprintf( req_xml, sizeof(req_xml),
                  "<WamTokenRequest><Scope>%s</Scope><ClientId>%s</ClientId><ForceRefresh>false</ForceRefresh></WamTokenRequest>",
                  esc_scope ? esc_scope : "", esc_cid ? esc_cid : "" );
        free( esc_scope );
        free( esc_cid );
        if (SUCCEEDED( FavorXodusRequest( XODUS_MSG_WAM_TOKEN_REQ, req_xml, &resp_xml ) ) && resp_xml)
            token_str = wam_xml_tag( resp_xml, "Token" );
    }

    if (token_str && *token_str)
    {
        struct web_token_resp *wresp = calloc( 1, sizeof(*wresp) );
        if (wresp)
        {
            wresp->IWebTokenResponse_iface.lpVtbl = &wresp_vtbl;
            wresp->ref = 1;
            wam_utf8_to_hstring( token_str, &wresp->token );
            if (acc_in)
            {
                wresp->account = acc_in;
                IWebAccount_AddRef( acc_in );
            }
            else
            {
                wresp->account = create_xodus_web_account( prov, xuid, gt, uhs );
            }
            wresp->props = create_hstring_map();
            if (wresp->props)
            {
                smap_put_utf8( wresp->props, L"DisplayName", gt );
                smap_put_utf8( wresp->props, L"Xuid", xuid );
                if (uhs && *uhs) smap_put_utf8( wresp->props, L"UserHash", uhs );
            }
            hr = make_token_result_op_ex( WebTokenRequestStatus_Success, &wresp->IWebTokenResponse_iface, op );
            IWebTokenResponse_Release( &wresp->IWebTokenResponse_iface );
            goto cleanup;
        }
    }

fail:
    hr = make_token_result_op( fallback_status, op );

cleanup:
    free( token_str );
    free( resp_xml );
    free( xuid );
    free( gt );
    free( uhs );
    free( scope );
    free( cid );
    if (prov) IWebAccountProvider_Release( prov );
    WindowsDeleteString( h_scope );
    WindowsDeleteString( h_cid );
    return hr;
}

static HRESULT WINAPI wams_GetTokenSilentlyAsync( IWebAuthenticationCoreManagerStatics *i, IWebTokenRequest *req,
                                                  IAsyncOperation_WebTokenRequestResult **op )
{
    return wam_acquire_token_via_xodus( req, NULL, WebTokenRequestStatus_UserInteractionRequired, op );
}

static HRESULT WINAPI wams_GetTokenSilentlyWithAccountAsync( IWebAuthenticationCoreManagerStatics *i, IWebTokenRequest *req,
                                                             IWebAccount *acc, IAsyncOperation_WebTokenRequestResult **op )
{
    return wam_acquire_token_via_xodus( req, acc, WebTokenRequestStatus_UserInteractionRequired, op );
}

static HRESULT WINAPI wams_RequestTokenAsync( IWebAuthenticationCoreManagerStatics *i, IWebTokenRequest *req,
                                              IAsyncOperation_WebTokenRequestResult **op )
{
    return wam_acquire_token_via_xodus( req, NULL, WebTokenRequestStatus_AccountProviderNotAvailable, op );
}

static HRESULT WINAPI wams_RequestTokenWithAccountAsync( IWebAuthenticationCoreManagerStatics *i, IWebTokenRequest *req,
                                                         IWebAccount *acc, IAsyncOperation_WebTokenRequestResult **op )
{
    return wam_acquire_token_via_xodus( req, acc, WebTokenRequestStatus_AccountProviderNotAvailable, op );
}

struct async_account_op
{
    IAsyncOperation_WebAccount op_iface;
    IAsyncInfo info_iface;
    IAsyncOperationCompletedHandler_WebAccount *cb;
    IWebAccount *result;
    LONG ref;
};
static inline struct async_account_op *aaop_from( IAsyncOperation_WebAccount *i ) { return CONTAINING_RECORD( i, struct async_account_op, op_iface ); }
static inline struct async_account_op *aaop_from_info( IAsyncInfo *i ) { return CONTAINING_RECORD( i, struct async_account_op, info_iface ); }
static HRESULT WINAPI aaop_QI( IAsyncOperation_WebAccount *i, REFIID iid, void **out )
{
    struct async_account_op *impl = aaop_from( i );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IAsyncOperation_WebAccount ))
    { InterlockedIncrement( &impl->ref ); *out = &impl->op_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IAsyncInfo ))
    { InterlockedIncrement( &impl->ref ); *out = &impl->info_iface; return S_OK; }
    *out = NULL; return E_NOINTERFACE;
}
static ULONG WINAPI aaop_AddRef( IAsyncOperation_WebAccount *i ) { return InterlockedIncrement( &aaop_from( i )->ref ); }
static ULONG WINAPI aaop_Release( IAsyncOperation_WebAccount *i )
{
    struct async_account_op *impl = aaop_from( i );
    ULONG r = InterlockedDecrement( &impl->ref );
    if (!r)
    {
        if (impl->result) IWebAccount_Release( impl->result );
        if (impl->cb) IAsyncOperationCompletedHandler_WebAccount_Release( impl->cb );
        free( impl );
    }
    return r;
}
static HRESULT WINAPI aaop_GetIids( IAsyncOperation_WebAccount *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI aaop_GetName( IAsyncOperation_WebAccount *i, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI aaop_GetTrust( IAsyncOperation_WebAccount *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI aaop_put_Completed( IAsyncOperation_WebAccount *i, IAsyncOperationCompletedHandler_WebAccount *h )
{
    struct async_account_op *impl = aaop_from( i );
    if (impl->cb) IAsyncOperationCompletedHandler_WebAccount_Release( impl->cb );
    impl->cb = h;
    if (h)
    {
        IAsyncOperationCompletedHandler_WebAccount_AddRef( h );
        IAsyncOperationCompletedHandler_WebAccount_Invoke( h, i, Completed );
    }
    return S_OK;
}
static HRESULT WINAPI aaop_get_Completed( IAsyncOperation_WebAccount *i, IAsyncOperationCompletedHandler_WebAccount **h )
{
    struct async_account_op *impl = aaop_from( i );
    *h = impl->cb;
    if (*h) IAsyncOperationCompletedHandler_WebAccount_AddRef( *h );
    return S_OK;
}
static HRESULT WINAPI aaop_GetResults( IAsyncOperation_WebAccount *i, IWebAccount **res )
{
    *res = aaop_from( i )->result;
    if (*res) IWebAccount_AddRef( *res );
    return S_OK;
}
static const IAsyncOperation_WebAccountVtbl aaop_vtbl =
{ aaop_QI, aaop_AddRef, aaop_Release, aaop_GetIids, aaop_GetName, aaop_GetTrust,
  aaop_put_Completed, aaop_get_Completed, aaop_GetResults };
static HRESULT WINAPI aaopi_QI( IAsyncInfo *i, REFIID iid, void **out ) { return aaop_QI( &aaop_from_info( i )->op_iface, iid, out ); }
static ULONG WINAPI aaopi_AddRef( IAsyncInfo *i ) { return aaop_AddRef( &aaop_from_info( i )->op_iface ); }
static ULONG WINAPI aaopi_Release( IAsyncInfo *i ) { return aaop_Release( &aaop_from_info( i )->op_iface ); }
static const IAsyncInfoVtbl aaop_info_vtbl =
{ aaopi_QI, aaopi_AddRef, aaopi_Release, api_GetIids, api_GetName, api_GetTrust,
  api_get_Id, api_get_Status, api_get_ErrorCode, api_Cancel, api_Close };

static HRESULT WINAPI wams_FindAccountAsync( IWebAuthenticationCoreManagerStatics *i, IWebAccountProvider *prov,
                                             HSTRING acc_id, IAsyncOperation_WebAccount **op )
{
    struct async_account_op *aop;
    char *xuid = NULL, *gt = NULL, *uhs = NULL;
    TRACE( "FindAccountAsync prov=%p acc_id=%s\n", prov, debugstr_hstring( acc_id ) );
    if (!op) return E_POINTER;
    if (!(aop = calloc( 1, sizeof(*aop) ))) return E_OUTOFMEMORY;
    aop->op_iface.lpVtbl = &aaop_vtbl;
    aop->info_iface.lpVtbl = &aaop_info_vtbl;
    aop->ref = 1;
    if (wam_xodus_get_user( &xuid, &gt, &uhs ))
    {
        aop->result = create_xodus_web_account( prov, xuid, gt, uhs );
        free( xuid ); free( gt ); free( uhs );
    }
    *op = &aop->op_iface;
    return S_OK;
}

static HRESULT make_provider_op( HSTRING prov_id, HSTRING authority, IInspectable *user, boolean is_system,
                                 IAsyncOperation_WebAccountProvider **op )
{
    const WCHAR *pid = prov_id ? WindowsGetStringRawBuffer( prov_id, NULL ) : NULL;
    struct web_provider *prov;
    struct async_provider_op *aop;

    TRACE( "make_provider_op id=%s authority=%s user=%p sys=%d\n",
           debugstr_w(pid), debugstr_hstring(authority), user, is_system );
    if (!op) return E_POINTER;
    prov = create_web_provider_ex( (pid && pid[0]) ? pid : L"https://login.microsoft.com",
                                   L"Microsoft Account", authority, user, is_system );
    if (!prov) return E_OUTOFMEMORY;
    if (!(aop = calloc( 1, sizeof(*aop) ))) { IWebAccountProvider_Release( &prov->IWebAccountProvider_iface ); return E_OUTOFMEMORY; }
    aop->op_iface.lpVtbl = &ap_op_vtbl;
    aop->info_iface.lpVtbl = &ap_info_vtbl;
    aop->ref = 1;
    aop->result = &prov->IWebAccountProvider_iface;
    *op = &aop->op_iface;
    return S_OK;
}

static HRESULT WINAPI wams_FindAccountProviderWithAuthorityAsync( IWebAuthenticationCoreManagerStatics *i,
                                                                  HSTRING prov_id, HSTRING authority,
                                                                  IAsyncOperation_WebAccountProvider **op )
{
    return make_provider_op( prov_id, authority, NULL, FALSE, op );
}

static HRESULT WINAPI wams_FindAccountProviderAsync( IWebAuthenticationCoreManagerStatics *i, HSTRING prov_id,
                                                     IAsyncOperation_WebAccountProvider **op )
{
    return make_provider_op( prov_id, NULL, NULL, FALSE, op );
}

static const IWebAuthenticationCoreManagerStaticsVtbl wam_statics_vtbl =
{
    wams_QI, wams_AddRef, wams_Release, wams_GetIids, wams_GetName, wams_GetTrust,
    wams_GetTokenSilentlyAsync, wams_GetTokenSilentlyWithAccountAsync,
    wams_RequestTokenAsync, wams_RequestTokenWithAccountAsync,
    wams_FindAccountAsync, wams_FindAccountProviderAsync, wams_FindAccountProviderWithAuthorityAsync,
};

static HRESULT WINAPI wams2_QI( IWebAuthStatics2_local *i, REFIID iid, void **out );
static ULONG WINAPI wams2_AddRef( IWebAuthStatics2_local *i ) { return 2; }
static ULONG WINAPI wams2_Release( IWebAuthStatics2_local *i ) { return 1; }
static HRESULT WINAPI wams2_GetIids( IWebAuthStatics2_local *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wams2_GetName( IWebAuthStatics2_local *i, HSTRING *n ) { return wam_GetName( NULL, n ); }
static HRESULT WINAPI wams2_GetTrust( IWebAuthStatics2_local *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wams2_FindForUser( IWebAuthStatics2_local *i, HSTRING id, HSTRING auth, IInspectable *user,
                                         IAsyncOperation_WebAccountProvider **op )
{ return make_provider_op( id, auth, user, FALSE, op ); }
static const IWebAuthStatics2_localVtbl wam_statics2_vtbl =
{ wams2_QI, wams2_AddRef, wams2_Release, wams2_GetIids, wams2_GetName, wams2_GetTrust, wams2_FindForUser };

static HRESULT WINAPI wams3_QI( IWebAuthStatics3_local *i, REFIID iid, void **out );
static ULONG WINAPI wams3_AddRef( IWebAuthStatics3_local *i ) { return 2; }
static ULONG WINAPI wams3_Release( IWebAuthStatics3_local *i ) { return 1; }
static HRESULT WINAPI wams3_GetIids( IWebAuthStatics3_local *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wams3_GetName( IWebAuthStatics3_local *i, HSTRING *n ) { return wam_GetName( NULL, n ); }
static HRESULT WINAPI wams3_GetTrust( IWebAuthStatics3_local *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wams3_CreateMonitor( IWebAuthStatics3_local *i, IInspectable *accs, IWebAccountMonitor_local **out )
{ *out = &wam_monitor_obj; return S_OK; }
static const IWebAuthStatics3_localVtbl wam_statics3_vtbl =
{ wams3_QI, wams3_AddRef, wams3_Release, wams3_GetIids, wams3_GetName, wams3_GetTrust, wams3_CreateMonitor };

static HRESULT WINAPI wams4_QI( IWebAuthStatics4_local *i, REFIID iid, void **out );
static ULONG WINAPI wams4_AddRef( IWebAuthStatics4_local *i ) { return 2; }
static ULONG WINAPI wams4_Release( IWebAuthStatics4_local *i ) { return 1; }
static HRESULT WINAPI wams4_GetIids( IWebAuthStatics4_local *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wams4_GetName( IWebAuthStatics4_local *i, HSTRING *n ) { return wam_GetName( NULL, n ); }
static HRESULT WINAPI wams4_GetTrust( IWebAuthStatics4_local *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI wams4_FindAllAccountsAsync( IWebAuthStatics4_local *i, IWebAccountProvider *prov, IInspectable **op )
{ TRACE("FindAllAccountsAsync prov=%p\n", prov); return make_find_all_accounts_op( op ); }
static HRESULT WINAPI wams4_FindAllAccountsWithClientIdAsync( IWebAuthStatics4_local *i, IWebAccountProvider *prov, HSTRING cid, IInspectable **op )
{ TRACE("FindAllAccountsWithClientIdAsync prov=%p cid=%s\n", prov, debugstr_hstring(cid)); return make_find_all_accounts_op( op ); }
static HRESULT WINAPI wams4_FindSystemProvider( IWebAuthStatics4_local *i, HSTRING id, IAsyncOperation_WebAccountProvider **op )
{ return make_provider_op( id, NULL, NULL, TRUE, op ); }
static HRESULT WINAPI wams4_FindSystemProviderAuth( IWebAuthStatics4_local *i, HSTRING id, HSTRING auth, IAsyncOperation_WebAccountProvider **op )
{ return make_provider_op( id, auth, NULL, TRUE, op ); }
static HRESULT WINAPI wams4_FindSystemProviderAuthUser( IWebAuthStatics4_local *i, HSTRING id, HSTRING auth, IInspectable *u, IAsyncOperation_WebAccountProvider **op )
{ return make_provider_op( id, auth, u, TRUE, op ); }
static const IWebAuthStatics4_localVtbl wam_statics4_vtbl =
{
    wams4_QI, wams4_AddRef, wams4_Release, wams4_GetIids, wams4_GetName, wams4_GetTrust,
    wams4_FindAllAccountsAsync, wams4_FindAllAccountsWithClientIdAsync,
    wams4_FindSystemProvider, wams4_FindSystemProviderAuth, wams4_FindSystemProviderAuthUser,
};

static struct wam_statics wam_manager =
{
    { &wam_factory_vtbl },
    { &wam_statics_vtbl },
    { &wam_statics2_vtbl },
    { &wam_statics3_vtbl },
    { &wam_statics4_vtbl },
};

static HRESULT WINAPI wam_QI( IActivationFactory *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IActivationFactory ))
    { *out = &wam_manager.IActivationFactory_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IWebAuthenticationCoreManagerStatics ))
    { *out = &wam_manager.statics_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IWebAuthStatics2_local ))
    { *out = &wam_manager.statics2_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IWebAuthStatics3_local ))
    { *out = &wam_manager.statics3_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IWebAuthStatics4_local ))
    { *out = &wam_manager.statics4_iface; return S_OK; }
    FIXME( "WebAuthenticationCoreManager unhandled iid %s\n", debugstr_guid( iid ) );
    *out = NULL;
    return E_NOINTERFACE;
}
static HRESULT WINAPI wams_QI( IWebAuthenticationCoreManagerStatics *i, REFIID iid, void **out )
{ return wam_QI( &wam_manager.IActivationFactory_iface, iid, out ); }
static HRESULT WINAPI wams2_QI( IWebAuthStatics2_local *i, REFIID iid, void **out )
{ return wam_QI( &wam_manager.IActivationFactory_iface, iid, out ); }
static HRESULT WINAPI wams3_QI( IWebAuthStatics3_local *i, REFIID iid, void **out )
{ return wam_QI( &wam_manager.IActivationFactory_iface, iid, out ); }
static HRESULT WINAPI wams4_QI( IWebAuthStatics4_local *i, REFIID iid, void **out )
{ return wam_QI( &wam_manager.IActivationFactory_iface, iid, out ); }

/* ==================== WebTokenRequestFactory ==================== */

struct wtr_factory
{
    IActivationFactory IActivationFactory_iface;
    IWebTokenRequestFactory factory_iface;
};

static HRESULT WINAPI wtrf_QI( IActivationFactory *i, REFIID iid, void **out );
static HRESULT WINAPI wtrf_GetName( IActivationFactory *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebTokenRequest", 56, n ); }
static const IActivationFactoryVtbl wtrf_act_vtbl =
{
    wtrf_QI, wam_AddRef, wam_Release, wam_GetIids, wtrf_GetName, wam_GetTrust, wam_Activate,
};

static HRESULT WINAPI wtrf2_QI( IWebTokenRequestFactory *i, REFIID iid, void **out );
static ULONG WINAPI wtrf2_AddRef( IWebTokenRequestFactory *i ) { return 2; }
static ULONG WINAPI wtrf2_Release( IWebTokenRequestFactory *i ) { return 1; }
static HRESULT WINAPI wtrf2_GetIids( IWebTokenRequestFactory *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI wtrf2_GetName( IWebTokenRequestFactory *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Security.Authentication.Web.Core.WebTokenRequest", 56, n ); }
static HRESULT WINAPI wtrf2_GetTrust( IWebTokenRequestFactory *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT WINAPI wtrf2_CreateWithPromptType( IWebTokenRequestFactory *i, IWebAccountProvider *prov,
                                                  HSTRING scope, HSTRING client_id, UINT32 prompt, IWebTokenRequest **out )
{
    struct web_token_req *r;
    if (!out) return E_POINTER;
    if (!(r = calloc( 1, sizeof(*r) ))) return E_OUTOFMEMORY;
    r->IWebTokenRequest_iface.lpVtbl = &wtr_vtbl;
    r->req2_iface.lpVtbl = &wtr2_vtbl;
    r->req3_iface.lpVtbl = &wtr3_vtbl;
    r->ref = 1;
    r->provider = prov;
    if (prov) IWebAccountProvider_AddRef( prov );
    WindowsDuplicateString( scope, &r->scope );
    WindowsDuplicateString( client_id, &r->client_id );
    r->prompt_type = prompt;
    *out = &r->IWebTokenRequest_iface;
    return S_OK;
}
static HRESULT WINAPI wtrf2_Create( IWebTokenRequestFactory *i, IWebAccountProvider *prov,
                                    HSTRING scope, HSTRING client_id, IWebTokenRequest **out )
{
    return wtrf2_CreateWithPromptType( i, prov, scope, client_id, 0, out );
}
static HRESULT WINAPI wtrf2_CreateFallback( IWebTokenRequestFactory *i, IWebAccountProvider *prov, IWebTokenRequest **out )
{
    return wtrf2_CreateWithPromptType( i, prov, NULL, NULL, 0, out );
}
static const IWebTokenRequestFactoryVtbl wtrf_vtbl =
{
    wtrf2_QI, wtrf2_AddRef, wtrf2_Release, wtrf2_GetIids, wtrf2_GetName, wtrf2_GetTrust,
    wtrf2_Create, wtrf2_CreateWithPromptType, wtrf2_CreateFallback,
};
static struct wtr_factory wtr_factory_obj = { { &wtrf_act_vtbl }, { &wtrf_vtbl } };

static HRESULT WINAPI wtrf_QI( IActivationFactory *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IActivationFactory ))
    { *out = &wtr_factory_obj.IActivationFactory_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IWebTokenRequestFactory ))
    { *out = &wtr_factory_obj.factory_iface; return S_OK; }
    *out = NULL;
    return E_NOINTERFACE;
}
static HRESULT WINAPI wtrf2_QI( IWebTokenRequestFactory *i, REFIID iid, void **out )
{
    return wtrf_QI( &wtr_factory_obj.IActivationFactory_iface, iid, out );
}

HRESULT WINAPI DllGetClassObject( REFCLSID clsid, REFIID riid, void **out )
{
    *out = NULL;
    return CLASS_E_CLASSNOTAVAILABLE;
}

HRESULT WINAPI DllGetActivationFactory( HSTRING classid, IActivationFactory **factory )
{
    const WCHAR *buf = WindowsGetStringRawBuffer( classid, NULL );
    TRACE( "%s, %p\n", debugstr_w(buf), factory );
    if (!wcscmp( buf, RuntimeClass_Windows_Security_Authentication_Web_Core_WebAuthenticationCoreManager ))
    {
        *factory = &wam_manager.IActivationFactory_iface;
        return S_OK;
    }
    if (!wcscmp( buf, RuntimeClass_Windows_Security_Authentication_Web_Core_WebTokenRequest ))
    {
        *factory = &wtr_factory_obj.IActivationFactory_iface;
        return S_OK;
    }
    *factory = NULL;
    return CLASS_E_CLASSNOTAVAILABLE;
}

HRESULT WINAPI DllCanUnloadNow( void )
{
    return S_FALSE;
}
