/*
 * FavorOS WinRT Windows.Security.Credentials (PasswordVault + PasswordCredential)
 * Backed by Windows Credential Manager (advapi32 CredWriteW/CredReadW/CredEnumerateW/CredDeleteW)
 * so Windows 10/11 apps and launchers persist credentials across reboots.
 *
 * This library is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 */

#include <stdarg.h>
#include <stdlib.h>
#include <string.h>

#define COBJMACROS
#define WIDL_using_Windows_Foundation
#define WIDL_using_Windows_Foundation_Collections
#define WIDL_using_Windows_Security_Credentials

#include "windef.h"
#include "winbase.h"
#include "wincred.h"
#include "winstring.h"
#include "initguid.h"
#include "activation.h"
#include "windows.security.credentials.h"
#include "wine/debug.h"

WINE_DEFAULT_DEBUG_CHANNEL(credentials);

static const WCHAR vault_prefix[] = L"FavorVault:";

static WCHAR *build_target_name( const WCHAR *resource, const WCHAR *username )
{
    size_t rlen = resource ? wcslen(resource) : 0;
    size_t ulen = username ? wcslen(username) : 0;
    size_t plen = ARRAY_SIZE(vault_prefix) - 1;
    WCHAR *out = malloc( (plen + rlen + 1 + ulen + 1) * sizeof(WCHAR) );
    if (!out) return NULL;
    memcpy( out, vault_prefix, plen * sizeof(WCHAR) );
    if (rlen) memcpy( out + plen, resource, rlen * sizeof(WCHAR) );
    out[plen + rlen] = '|';
    if (ulen) memcpy( out + plen + rlen + 1, username, ulen * sizeof(WCHAR) );
    out[plen + rlen + 1 + ulen] = 0;
    return out;
}

/* ==================== PasswordCredential ==================== */

struct password_cred
{
    IPasswordCredential IPasswordCredential_iface;
    LONG ref;
    HSTRING resource;
    HSTRING username;
    HSTRING password;
};

static inline struct password_cred *impl_from_IPasswordCredential( IPasswordCredential *iface )
{
    return CONTAINING_RECORD( iface, struct password_cred, IPasswordCredential_iface );
}

static HRESULT create_password_cred( const WCHAR *res, const WCHAR *user, const WCHAR *pass,
                                     IPasswordCredential **out );

static HRESULT WINAPI cred_QueryInterface( IPasswordCredential *iface, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IPasswordCredential ))
    {
        *out = iface;
        IPasswordCredential_AddRef( iface );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI cred_AddRef( IPasswordCredential *iface )
{
    return InterlockedIncrement( &impl_from_IPasswordCredential( iface )->ref );
}

static ULONG WINAPI cred_Release( IPasswordCredential *iface )
{
    struct password_cred *impl = impl_from_IPasswordCredential( iface );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        if (impl->resource) WindowsDeleteString( impl->resource );
        if (impl->username) WindowsDeleteString( impl->username );
        if (impl->password) WindowsDeleteString( impl->password );
        free( impl );
    }
    return ref;
}

static HRESULT WINAPI cred_GetIids( IPasswordCredential *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI cred_GetRuntimeClassName( IPasswordCredential *iface, HSTRING *n )
{
    return WindowsCreateString( RuntimeClass_Windows_Security_Credentials_PasswordCredential,
                                ARRAY_SIZE(RuntimeClass_Windows_Security_Credentials_PasswordCredential) - 1, n );
}
static HRESULT WINAPI cred_GetTrustLevel( IPasswordCredential *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT dup_hstring_or_empty( HSTRING src, HSTRING *dst )
{
    if (!dst) return E_INVALIDARG;
    if (!src) return WindowsCreateString( L"", 0, dst );
    return WindowsDuplicateString( src, dst );
}

static HRESULT replace_hstring( HSTRING *slot, HSTRING src )
{
    HSTRING copy = NULL;
    if (src)
    {
        HRESULT hr = WindowsDuplicateString( src, &copy );
        if (FAILED(hr)) return hr;
    }
    if (*slot) WindowsDeleteString( *slot );
    *slot = copy;
    return S_OK;
}

static HRESULT WINAPI cred_get_Resource( IPasswordCredential *iface, HSTRING *v )
{
    return dup_hstring_or_empty( impl_from_IPasswordCredential( iface )->resource, v );
}
static HRESULT WINAPI cred_put_Resource( IPasswordCredential *iface, HSTRING v )
{
    return replace_hstring( &impl_from_IPasswordCredential( iface )->resource, v );
}
static HRESULT WINAPI cred_get_UserName( IPasswordCredential *iface, HSTRING *v )
{
    return dup_hstring_or_empty( impl_from_IPasswordCredential( iface )->username, v );
}
static HRESULT WINAPI cred_put_UserName( IPasswordCredential *iface, HSTRING v )
{
    return replace_hstring( &impl_from_IPasswordCredential( iface )->username, v );
}
static HRESULT WINAPI cred_get_Password( IPasswordCredential *iface, HSTRING *v )
{
    return dup_hstring_or_empty( impl_from_IPasswordCredential( iface )->password, v );
}
static HRESULT WINAPI cred_put_Password( IPasswordCredential *iface, HSTRING v )
{
    return replace_hstring( &impl_from_IPasswordCredential( iface )->password, v );
}

static HRESULT WINAPI cred_RetrievePassword( IPasswordCredential *iface )
{
    struct password_cred *impl = impl_from_IPasswordCredential( iface );
    const WCHAR *res = impl->resource ? WindowsGetStringRawBuffer( impl->resource, NULL ) : L"";
    const WCHAR *usr = impl->username ? WindowsGetStringRawBuffer( impl->username, NULL ) : L"";
    WCHAR *target = build_target_name( res, usr );
    PCREDENTIALW pcred = NULL;
    HRESULT hr = S_OK;

    if (!target) return E_OUTOFMEMORY;
    if (CredReadW( target, CRED_TYPE_GENERIC, 0, &pcred ))
    {
        HSTRING pass = NULL;
        UINT32 wlen = (UINT32)(pcred->CredentialBlobSize / sizeof(WCHAR));
        if (pcred->CredentialBlob && wlen > 0)
            hr = WindowsCreateString( (const WCHAR *)pcred->CredentialBlob, wlen, &pass );
        if (SUCCEEDED(hr))
        {
            if (impl->password) WindowsDeleteString( impl->password );
            impl->password = pass;
        }
        CredFree( pcred );
    }
    free( target );
    return hr;
}

static HRESULT WINAPI cred_get_Properties( IPasswordCredential *iface, IPropertySet **props )
{
    if (props) *props = NULL;
    return E_NOTIMPL;
}

static const IPasswordCredentialVtbl cred_vtbl =
{
    cred_QueryInterface,
    cred_AddRef,
    cred_Release,
    cred_GetIids,
    cred_GetRuntimeClassName,
    cred_GetTrustLevel,
    cred_get_Resource,
    cred_put_Resource,
    cred_get_UserName,
    cred_put_UserName,
    cred_get_Password,
    cred_put_Password,
    cred_RetrievePassword,
    cred_get_Properties,
};

static HRESULT create_password_cred( const WCHAR *res, const WCHAR *user, const WCHAR *pass,
                                     IPasswordCredential **out )
{
    struct password_cred *impl;
    if (!out) return E_INVALIDARG;
    if (!(impl = calloc( 1, sizeof(*impl) ))) return E_OUTOFMEMORY;
    impl->IPasswordCredential_iface.lpVtbl = &cred_vtbl;
    impl->ref = 1;
    if (res && *res) WindowsCreateString( res, (UINT32)wcslen(res), &impl->resource );
    if (user && *user) WindowsCreateString( user, (UINT32)wcslen(user), &impl->username );
    if (pass && *pass) WindowsCreateString( pass, (UINT32)wcslen(pass), &impl->password );
    *out = &impl->IPasswordCredential_iface;
    return S_OK;
}

/* ==================== IVectorView<PasswordCredential *> ==================== */

struct cred_vector_view
{
    IVectorView_PasswordCredential IVectorView_iface;
    LONG ref;
    IPasswordCredential **items;
    UINT32 count;
};

static inline struct cred_vector_view *impl_from_IVectorView( IVectorView_PasswordCredential *iface )
{
    return CONTAINING_RECORD( iface, struct cred_vector_view, IVectorView_iface );
}

static HRESULT WINAPI vec_QueryInterface( IVectorView_PasswordCredential *iface, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IVectorView_PasswordCredential ))
    {
        *out = iface;
        IVectorView_PasswordCredential_AddRef( iface );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI vec_AddRef( IVectorView_PasswordCredential *iface )
{
    return InterlockedIncrement( &impl_from_IVectorView( iface )->ref );
}

static ULONG WINAPI vec_Release( IVectorView_PasswordCredential *iface )
{
    struct cred_vector_view *impl = impl_from_IVectorView( iface );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        UINT32 i;
        for (i = 0; i < impl->count; i++)
            if (impl->items[i]) IPasswordCredential_Release( impl->items[i] );
        free( impl->items );
        free( impl );
    }
    return ref;
}

static HRESULT WINAPI vec_GetIids( IVectorView_PasswordCredential *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI vec_GetRuntimeClassName( IVectorView_PasswordCredential *iface, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI vec_GetTrustLevel( IVectorView_PasswordCredential *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT WINAPI vec_GetAt( IVectorView_PasswordCredential *iface, UINT32 index, IPasswordCredential **out )
{
    struct cred_vector_view *impl = impl_from_IVectorView( iface );
    if (!out) return E_INVALIDARG;
    if (index >= impl->count) return E_BOUNDS;
    *out = impl->items[index];
    IPasswordCredential_AddRef( *out );
    return S_OK;
}

static HRESULT WINAPI vec_get_Size( IVectorView_PasswordCredential *iface, UINT32 *size )
{
    if (!size) return E_INVALIDARG;
    *size = impl_from_IVectorView( iface )->count;
    return S_OK;
}

static HRESULT WINAPI vec_IndexOf( IVectorView_PasswordCredential *iface, IPasswordCredential *val, UINT32 *idx, boolean *found )
{
    struct cred_vector_view *impl = impl_from_IVectorView( iface );
    UINT32 i;
    if (!idx || !found) return E_INVALIDARG;
    for (i = 0; i < impl->count; i++)
    {
        if (impl->items[i] == val)
        {
            *idx = i;
            *found = TRUE;
            return S_OK;
        }
    }
    *idx = 0;
    *found = FALSE;
    return S_OK;
}

static HRESULT WINAPI vec_GetMany( IVectorView_PasswordCredential *iface, UINT32 start, UINT32 cap,
                                   IPasswordCredential **out, UINT32 *actual )
{
    struct cred_vector_view *impl = impl_from_IVectorView( iface );
    UINT32 n = 0;
    if (!actual) return E_INVALIDARG;
    if (start < impl->count)
    {
        while (n < cap && start + n < impl->count)
        {
            out[n] = impl->items[start + n];
            IPasswordCredential_AddRef( out[n] );
            n++;
        }
    }
    *actual = n;
    return S_OK;
}

static const IVectorView_PasswordCredentialVtbl vec_vtbl =
{
    vec_QueryInterface,
    vec_AddRef,
    vec_Release,
    vec_GetIids,
    vec_GetRuntimeClassName,
    vec_GetTrustLevel,
    vec_GetAt,
    vec_get_Size,
    vec_IndexOf,
    vec_GetMany,
};

/* ==================== PasswordVault ==================== */

struct password_vault
{
    IPasswordVault IPasswordVault_iface;
    LONG ref;
};

static inline struct password_vault *impl_from_IPasswordVault( IPasswordVault *iface )
{
    return CONTAINING_RECORD( iface, struct password_vault, IPasswordVault_iface );
}

static HRESULT WINAPI vault_QueryInterface( IPasswordVault *iface, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IPasswordVault ))
    {
        *out = iface;
        IPasswordVault_AddRef( iface );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI vault_AddRef( IPasswordVault *iface )
{
    return InterlockedIncrement( &impl_from_IPasswordVault( iface )->ref );
}

static ULONG WINAPI vault_Release( IPasswordVault *iface )
{
    struct password_vault *impl = impl_from_IPasswordVault( iface );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref) free( impl );
    return ref;
}

static HRESULT WINAPI vault_GetIids( IPasswordVault *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI vault_GetRuntimeClassName( IPasswordVault *iface, HSTRING *n )
{
    return WindowsCreateString( RuntimeClass_Windows_Security_Credentials_PasswordVault,
                                ARRAY_SIZE(RuntimeClass_Windows_Security_Credentials_PasswordVault) - 1, n );
}
static HRESULT WINAPI vault_GetTrustLevel( IPasswordVault *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT WINAPI vault_Add( IPasswordVault *iface, IPasswordCredential *cred )
{
    HSTRING hres = NULL, husr = NULL, hpass = NULL;
    const WCHAR *res, *usr, *pass;
    WCHAR *target;
    CREDENTIALW c;
    BOOL ok;

    if (!cred) return E_INVALIDARG;
    IPasswordCredential_get_Resource( cred, &hres );
    IPasswordCredential_get_UserName( cred, &husr );
    IPasswordCredential_get_Password( cred, &hpass );
    res  = hres  ? WindowsGetStringRawBuffer( hres, NULL )  : L"";
    usr  = husr  ? WindowsGetStringRawBuffer( husr, NULL )  : L"";
    pass = hpass ? WindowsGetStringRawBuffer( hpass, NULL ) : L"";

    target = build_target_name( res, usr );
    if (!target)
    {
        if (hres) WindowsDeleteString( hres );
        if (husr) WindowsDeleteString( husr );
        if (hpass) WindowsDeleteString( hpass );
        return E_OUTOFMEMORY;
    }

    memset( &c, 0, sizeof(c) );
    c.Type = CRED_TYPE_GENERIC;
    c.TargetName = target;
    c.UserName = (LPWSTR)usr;
    c.CredentialBlob = (LPBYTE)pass;
    c.CredentialBlobSize = (DWORD)(wcslen(pass) * sizeof(WCHAR));
    c.Persist = CRED_PERSIST_LOCAL_MACHINE;
    ok = CredWriteW( &c, 0 );

    free( target );
    if (hres) WindowsDeleteString( hres );
    if (husr) WindowsDeleteString( husr );
    if (hpass) WindowsDeleteString( hpass );
    return ok ? S_OK : HRESULT_FROM_WIN32( GetLastError() );
}

static HRESULT WINAPI vault_Remove( IPasswordVault *iface, IPasswordCredential *cred )
{
    HSTRING hres = NULL, husr = NULL;
    const WCHAR *res, *usr;
    WCHAR *target;
    BOOL ok;

    if (!cred) return E_INVALIDARG;
    IPasswordCredential_get_Resource( cred, &hres );
    IPasswordCredential_get_UserName( cred, &husr );
    res = hres ? WindowsGetStringRawBuffer( hres, NULL ) : L"";
    usr = husr ? WindowsGetStringRawBuffer( husr, NULL ) : L"";
    target = build_target_name( res, usr );
    if (hres) WindowsDeleteString( hres );
    if (husr) WindowsDeleteString( husr );
    if (!target) return E_OUTOFMEMORY;

    ok = CredDeleteW( target, CRED_TYPE_GENERIC, 0 );
    free( target );
    return ok ? S_OK : HRESULT_FROM_WIN32( ERROR_NOT_FOUND );
}

static HRESULT WINAPI vault_Retrieve( IPasswordVault *iface, HSTRING resource, HSTRING username,
                                      IPasswordCredential **out )
{
    const WCHAR *res = resource ? WindowsGetStringRawBuffer( resource, NULL ) : L"";
    const WCHAR *usr = username ? WindowsGetStringRawBuffer( username, NULL ) : L"";
    WCHAR *target;
    PCREDENTIALW pcred = NULL;
    HRESULT hr;

    if (!out) return E_INVALIDARG;
    *out = NULL;
    target = build_target_name( res, usr );
    if (!target) return E_OUTOFMEMORY;

    if (!CredReadW( target, CRED_TYPE_GENERIC, 0, &pcred ))
    {
        free( target );
        return HRESULT_FROM_WIN32( ERROR_NOT_FOUND );
    }
    free( target );

    {
        UINT32 wlen = (UINT32)(pcred->CredentialBlobSize / sizeof(WCHAR));
        WCHAR *pass_buf = calloc( wlen + 1, sizeof(WCHAR) );
        if (pass_buf && pcred->CredentialBlob && wlen > 0)
            memcpy( pass_buf, pcred->CredentialBlob, wlen * sizeof(WCHAR) );
        hr = create_password_cred( res, usr, pass_buf ? pass_buf : L"", out );
        free( pass_buf );
    }
    CredFree( pcred );
    return hr;
}

static HRESULT enumerate_vault( const WCHAR *filter_res, const WCHAR *filter_user,
                                IVectorView_PasswordCredential **out )
{
    DWORD count = 0, i;
    PCREDENTIALW *creds = NULL;
    struct cred_vector_view *vec;
    size_t plen = ARRAY_SIZE(vault_prefix) - 1;

    if (!out) return E_INVALIDARG;
    *out = NULL;
    if (!(vec = calloc( 1, sizeof(*vec) ))) return E_OUTOFMEMORY;
    vec->IVectorView_iface.lpVtbl = &vec_vtbl;
    vec->ref = 1;

    if (CredEnumerateW( L"FavorVault:*", 0, &count, &creds ) && count > 0)
    {
        vec->items = calloc( count, sizeof(IPasswordCredential *) );
        if (vec->items)
        {
            for (i = 0; i < count; i++)
            {
                const WCHAR *tn = creds[i]->TargetName;
                const WCHAR *bar;
                WCHAR res_buf[256];
                size_t rlen;
                if (!tn || wcsncmp( tn, vault_prefix, plen )) continue;
                bar = wcschr( tn + plen, '|' );
                if (!bar) continue;
                rlen = (size_t)(bar - (tn + plen));
                if (rlen >= ARRAY_SIZE(res_buf)) rlen = ARRAY_SIZE(res_buf) - 1;
                memcpy( res_buf, tn + plen, rlen * sizeof(WCHAR) );
                res_buf[rlen] = 0;

                if (filter_res && wcscmp( res_buf, filter_res )) continue;
                if (filter_user && wcscmp( bar + 1, filter_user )) continue;

                if (SUCCEEDED(create_password_cred( res_buf, bar + 1, L"", &vec->items[vec->count] )))
                    vec->count++;
            }
        }
        CredFree( creds );
    }

    if ((filter_res || filter_user) && vec->count == 0)
    {
        IVectorView_PasswordCredential_Release( &vec->IVectorView_iface );
        return HRESULT_FROM_WIN32( ERROR_NOT_FOUND );
    }
    *out = &vec->IVectorView_iface;
    return S_OK;
}

static HRESULT WINAPI vault_FindAllByResource( IPasswordVault *iface, HSTRING resource,
                                               IVectorView_PasswordCredential **out )
{
    const WCHAR *res = resource ? WindowsGetStringRawBuffer( resource, NULL ) : L"";
    return enumerate_vault( res, NULL, out );
}

static HRESULT WINAPI vault_FindAllByUserName( IPasswordVault *iface, HSTRING username,
                                               IVectorView_PasswordCredential **out )
{
    const WCHAR *usr = username ? WindowsGetStringRawBuffer( username, NULL ) : L"";
    return enumerate_vault( NULL, usr, out );
}

static HRESULT WINAPI vault_RetrieveAll( IPasswordVault *iface, IVectorView_PasswordCredential **out )
{
    return enumerate_vault( NULL, NULL, out );
}

static const IPasswordVaultVtbl vault_vtbl =
{
    vault_QueryInterface,
    vault_AddRef,
    vault_Release,
    vault_GetIids,
    vault_GetRuntimeClassName,
    vault_GetTrustLevel,
    vault_Add,
    vault_Remove,
    vault_Retrieve,
    vault_FindAllByResource,
    vault_FindAllByUserName,
    vault_RetrieveAll,
};

/* ==================== Activation Factories ==================== */

struct cred_factory
{
    IActivationFactory IActivationFactory_iface;
    IPasswordCredentialFactory IPasswordCredentialFactory_iface;
};

static inline struct cred_factory *impl_from_cf_act( IActivationFactory *iface )
{
    return CONTAINING_RECORD( iface, struct cred_factory, IActivationFactory_iface );
}
static inline struct cred_factory *impl_from_cf_fac( IPasswordCredentialFactory *iface )
{
    return CONTAINING_RECORD( iface, struct cred_factory, IPasswordCredentialFactory_iface );
}

static HRESULT WINAPI cf_QueryInterface( IActivationFactory *iface, REFIID iid, void **out )
{
    struct cred_factory *impl = impl_from_cf_act( iface );
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IActivationFactory ))
    {
        *out = &impl->IActivationFactory_iface;
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IPasswordCredentialFactory ))
    {
        *out = &impl->IPasswordCredentialFactory_iface;
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI cf_AddRef( IActivationFactory *iface ) { return 2; }
static ULONG WINAPI cf_Release( IActivationFactory *iface ) { return 1; }
static HRESULT WINAPI cf_GetIids( IActivationFactory *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI cf_GetRuntimeClassName( IActivationFactory *iface, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI cf_GetTrustLevel( IActivationFactory *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI cf_ActivateInstance( IActivationFactory *iface, IInspectable **out )
{
    IPasswordCredential *c = NULL;
    HRESULT hr = create_password_cred( L"", L"", L"", &c );
    if (SUCCEEDED(hr)) *out = (IInspectable *)c;
    return hr;
}

static const IActivationFactoryVtbl cf_act_vtbl =
{
    cf_QueryInterface, cf_AddRef, cf_Release, cf_GetIids, cf_GetRuntimeClassName, cf_GetTrustLevel, cf_ActivateInstance
};

static HRESULT WINAPI pcf_QueryInterface( IPasswordCredentialFactory *iface, REFIID iid, void **out )
{
    return cf_QueryInterface( &impl_from_cf_fac( iface )->IActivationFactory_iface, iid, out );
}
static ULONG WINAPI pcf_AddRef( IPasswordCredentialFactory *iface ) { return 2; }
static ULONG WINAPI pcf_Release( IPasswordCredentialFactory *iface ) { return 1; }
static HRESULT WINAPI pcf_GetIids( IPasswordCredentialFactory *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI pcf_GetRuntimeClassName( IPasswordCredentialFactory *iface, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI pcf_GetTrustLevel( IPasswordCredentialFactory *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI pcf_CreatePasswordCredential( IPasswordCredentialFactory *iface,
    HSTRING res, HSTRING user, HSTRING pass, IPasswordCredential **out )
{
    return create_password_cred(
        res  ? WindowsGetStringRawBuffer( res, NULL )  : L"",
        user ? WindowsGetStringRawBuffer( user, NULL ) : L"",
        pass ? WindowsGetStringRawBuffer( pass, NULL ) : L"",
        out );
}

static const IPasswordCredentialFactoryVtbl pcf_vtbl =
{
    pcf_QueryInterface, pcf_AddRef, pcf_Release, pcf_GetIids, pcf_GetRuntimeClassName, pcf_GetTrustLevel, pcf_CreatePasswordCredential
};

static struct cred_factory cred_factory = { { &cf_act_vtbl }, { &pcf_vtbl } };

static HRESULT WINAPI vf_QueryInterface( IActivationFactory *iface, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IActivationFactory ))
    {
        *out = iface;
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI vf_AddRef( IActivationFactory *iface ) { return 2; }
static ULONG WINAPI vf_Release( IActivationFactory *iface ) { return 1; }
static HRESULT WINAPI vf_GetIids( IActivationFactory *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI vf_GetRuntimeClassName( IActivationFactory *iface, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI vf_GetTrustLevel( IActivationFactory *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI vf_ActivateInstance( IActivationFactory *iface, IInspectable **out )
{
    struct password_vault *impl;
    if (!out) return E_INVALIDARG;
    if (!(impl = calloc( 1, sizeof(*impl) ))) return E_OUTOFMEMORY;
    impl->IPasswordVault_iface.lpVtbl = &vault_vtbl;
    impl->ref = 1;
    *out = (IInspectable *)&impl->IPasswordVault_iface;
    return S_OK;
}

static const IActivationFactoryVtbl vf_vtbl =
{
    vf_QueryInterface, vf_AddRef, vf_Release, vf_GetIids, vf_GetRuntimeClassName, vf_GetTrustLevel, vf_ActivateInstance
};

static IActivationFactory vault_factory = { &vf_vtbl };

HRESULT WINAPI DllGetClassObject( REFCLSID clsid, REFIID riid, void **out )
{
    *out = NULL;
    return CLASS_E_CLASSNOTAVAILABLE;
}

HRESULT WINAPI DllGetActivationFactory( HSTRING classid, IActivationFactory **factory )
{
    const WCHAR *buf = WindowsGetStringRawBuffer( classid, NULL );
    TRACE( "%s, %p\n", debugstr_w(buf), factory );
    if (!wcscmp( buf, RuntimeClass_Windows_Security_Credentials_PasswordCredential ))
    {
        *factory = &cred_factory.IActivationFactory_iface;
        return S_OK;
    }
    if (!wcscmp( buf, RuntimeClass_Windows_Security_Credentials_PasswordVault ))
    {
        *factory = &vault_factory;
        return S_OK;
    }
    *factory = NULL;
    return CLASS_E_CLASSNOTAVAILABLE;
}

HRESULT WINAPI DllCanUnloadNow( void )
{
    return S_FALSE;
}
