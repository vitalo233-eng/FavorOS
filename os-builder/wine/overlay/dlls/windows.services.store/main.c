/*
 * FavorOS WinRT Windows.Services.Store implementation
 *
 * Provides StoreContext (GetDefault, GetForUser, GetAppLicenseAsync) so
 * modern Windows 10/11 apps and games querying StoreContext don't fail
 * with REGDB_E_CLASSNOTREG.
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
#define WIDL_using_Windows_System
#define WIDL_using_Windows_Services_Store

#include "windef.h"
#include "winbase.h"
#include "winstring.h"
#include "initguid.h"
#include "activation.h"
#include "windows.services.store.h"
#include "wine/debug.h"

WINE_DEFAULT_DEBUG_CHANNEL(store);

struct store_license
{
    IStoreAppLicense IStoreAppLicense_iface;
    LONG ref;
};

static inline struct store_license *sl_from( IStoreAppLicense *i ) { return CONTAINING_RECORD( i, struct store_license, IStoreAppLicense_iface ); }
static HRESULT WINAPI sl_QI( IStoreAppLicense *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IStoreAppLicense ))
    { *out = i; IStoreAppLicense_AddRef( i ); return S_OK; }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI sl_AddRef( IStoreAppLicense *i ) { return InterlockedIncrement( &sl_from( i )->ref ); }
static ULONG WINAPI sl_Release( IStoreAppLicense *i )
{
    struct store_license *impl = sl_from( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref) free( impl );
    return ref;
}
static HRESULT WINAPI sl_GetIids( IStoreAppLicense *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI sl_GetName( IStoreAppLicense *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Services.Store.StoreAppLicense", 38, n ); }
static HRESULT WINAPI sl_GetTrust( IStoreAppLicense *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI sl_get_SkuStoreId( IStoreAppLicense *i, HSTRING *v ) { return WindowsCreateString( L"", 0, v ); }
static HRESULT WINAPI sl_get_IsActive( IStoreAppLicense *i, boolean *v ) { *v = TRUE; return S_OK; }
static HRESULT WINAPI sl_get_IsTrial( IStoreAppLicense *i, boolean *v ) { *v = FALSE; return S_OK; }
static HRESULT WINAPI sl_get_ExpirationDate( IStoreAppLicense *i, DateTime *v ) { v->UniversalTime = 0x7fffffffffffffffLL; return S_OK; }
static HRESULT WINAPI sl_get_ExtendedJsonData( IStoreAppLicense *i, HSTRING *v ) { return WindowsCreateString( L"{}", 2, v ); }
static HRESULT WINAPI sl_get_AddOnLicenses( IStoreAppLicense *i, IInspectable **v ) { *v = NULL; return S_OK; }
static HRESULT WINAPI sl_get_TrialTimeRemaining( IStoreAppLicense *i, TimeSpan *v ) { v->Duration = 0; return S_OK; }
static HRESULT WINAPI sl_get_IsTrialOwned( IStoreAppLicense *i, boolean *v ) { *v = FALSE; return S_OK; }
static HRESULT WINAPI sl_get_TrialUniqueId( IStoreAppLicense *i, HSTRING *v ) { return WindowsCreateString( L"", 0, v ); }

static const IStoreAppLicenseVtbl sl_vtbl =
{
    sl_QI, sl_AddRef, sl_Release, sl_GetIids, sl_GetName, sl_GetTrust,
    sl_get_SkuStoreId, sl_get_IsActive, sl_get_IsTrial, sl_get_ExpirationDate,
    sl_get_ExtendedJsonData, sl_get_AddOnLicenses, sl_get_TrialTimeRemaining,
    sl_get_IsTrialOwned, sl_get_TrialUniqueId,
};

struct async_lic_op
{
    IAsyncOperation_StoreAppLicense op_iface;
    IAsyncInfo info_iface;
    LONG ref;
    IStoreAppLicense *result;
    IAsyncOperationCompletedHandler_StoreAppLicense *cb;
};

static inline struct async_lic_op *al_from_op( IAsyncOperation_StoreAppLicense *i ) { return CONTAINING_RECORD( i, struct async_lic_op, op_iface ); }
static inline struct async_lic_op *al_from_info( IAsyncInfo *i ) { return CONTAINING_RECORD( i, struct async_lic_op, info_iface ); }

static HRESULT WINAPI al_QI( IAsyncOperation_StoreAppLicense *i, REFIID iid, void **out )
{
    struct async_lic_op *impl = al_from_op( i );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IAsyncOperation_StoreAppLicense ))
    { *out = &impl->op_iface; IInspectable_AddRef( *out ); return S_OK; }
    if (IsEqualGUID( iid, &IID_IAsyncInfo )) { *out = &impl->info_iface; IInspectable_AddRef( *out ); return S_OK; }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI al_AddRef( IAsyncOperation_StoreAppLicense *i ) { return InterlockedIncrement( &al_from_op( i )->ref ); }
static ULONG WINAPI al_Release( IAsyncOperation_StoreAppLicense *i )
{
    struct async_lic_op *impl = al_from_op( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        if (impl->result) IStoreAppLicense_Release( impl->result );
        if (impl->cb) IAsyncOperationCompletedHandler_StoreAppLicense_Release( impl->cb );
        free( impl );
    }
    return ref;
}
static HRESULT WINAPI al_GetIids( IAsyncOperation_StoreAppLicense *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI al_GetName( IAsyncOperation_StoreAppLicense *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Foundation.IAsyncOperation`1", 36, n ); }
static HRESULT WINAPI al_GetTrust( IAsyncOperation_StoreAppLicense *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI al_put_Completed( IAsyncOperation_StoreAppLicense *i, IAsyncOperationCompletedHandler_StoreAppLicense *h )
{
    struct async_lic_op *impl = al_from_op( i );
    if (impl->cb) IAsyncOperationCompletedHandler_StoreAppLicense_Release( impl->cb );
    impl->cb = h;
    if (h) { IAsyncOperationCompletedHandler_StoreAppLicense_AddRef( h ); IAsyncOperationCompletedHandler_StoreAppLicense_Invoke( h, i, Completed ); }
    return S_OK;
}
static HRESULT WINAPI al_get_Completed( IAsyncOperation_StoreAppLicense *i, IAsyncOperationCompletedHandler_StoreAppLicense **h )
{
    *h = al_from_op( i )->cb;
    if (*h) IAsyncOperationCompletedHandler_StoreAppLicense_AddRef( *h );
    return S_OK;
}
static HRESULT WINAPI al_GetResults( IAsyncOperation_StoreAppLicense *i, IStoreAppLicense **res )
{
    *res = al_from_op( i )->result;
    if (*res) IStoreAppLicense_AddRef( *res );
    return S_OK;
}
static const IAsyncOperation_StoreAppLicenseVtbl al_op_vtbl =
{
    al_QI, al_AddRef, al_Release, al_GetIids, al_GetName, al_GetTrust,
    al_put_Completed, al_get_Completed, al_GetResults,
};

static HRESULT WINAPI ali_QI( IAsyncInfo *i, REFIID iid, void **out ) { return al_QI( &al_from_info( i )->op_iface, iid, out ); }
static ULONG WINAPI ali_AddRef( IAsyncInfo *i ) { return al_AddRef( &al_from_info( i )->op_iface ); }
static ULONG WINAPI ali_Release( IAsyncInfo *i ) { return al_Release( &al_from_info( i )->op_iface ); }
static HRESULT WINAPI ali_GetIids( IAsyncInfo *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI ali_GetName( IAsyncInfo *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Foundation.IAsyncInfo", 29, n ); }
static HRESULT WINAPI ali_GetTrust( IAsyncInfo *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI ali_get_Id( IAsyncInfo *i, UINT32 *id ) { *id = 1; return S_OK; }
static HRESULT WINAPI ali_get_Status( IAsyncInfo *i, AsyncStatus *st ) { *st = Completed; return S_OK; }
static HRESULT WINAPI ali_get_ErrorCode( IAsyncInfo *i, HRESULT *hr ) { *hr = S_OK; return S_OK; }
static HRESULT WINAPI ali_Cancel( IAsyncInfo *i ) { return S_OK; }
static HRESULT WINAPI ali_Close( IAsyncInfo *i ) { return S_OK; }
static const IAsyncInfoVtbl al_info_vtbl =
{
    ali_QI, ali_AddRef, ali_Release, ali_GetIids, ali_GetName, ali_GetTrust,
    ali_get_Id, ali_get_Status, ali_get_ErrorCode, ali_Cancel, ali_Close,
};

struct store_context
{
    IStoreContext IStoreContext_iface;
    LONG ref;
};

static inline struct store_context *sc_from( IStoreContext *i ) { return CONTAINING_RECORD( i, struct store_context, IStoreContext_iface ); }
static HRESULT WINAPI sc_QI( IStoreContext *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IStoreContext ))
    { *out = i; IStoreContext_AddRef( i ); return S_OK; }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI sc_AddRef( IStoreContext *i ) { return InterlockedIncrement( &sc_from( i )->ref ); }
static ULONG WINAPI sc_Release( IStoreContext *i )
{
    struct store_context *impl = sc_from( i );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref) free( impl );
    return ref;
}
static HRESULT WINAPI sc_GetIids( IStoreContext *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI sc_GetName( IStoreContext *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Services.Store.StoreContext", 35, n ); }
static HRESULT WINAPI sc_GetTrust( IStoreContext *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI sc_get_User( IStoreContext *i, IUser **v ) { *v = NULL; return S_OK; }
static HRESULT WINAPI sc_add_Offline( IStoreContext *i, ITypedEventHandler_StoreContext_IInspectable *h, EventRegistrationToken *tok ) { if (tok) tok->value = 1; return S_OK; }
static HRESULT WINAPI sc_rem_Offline( IStoreContext *i, EventRegistrationToken tok ) { return S_OK; }
static HRESULT WINAPI sc_GetCustPurch( IStoreContext *i, HSTRING a, HSTRING b, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }
static HRESULT WINAPI sc_GetCustColl( IStoreContext *i, HSTRING a, HSTRING b, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }

static HRESULT WINAPI sc_GetAppLicenseAsync( IStoreContext *i, IAsyncOperation_StoreAppLicense **op )
{
    struct store_license *lic;
    struct async_lic_op *ao;
    if (!op) return E_POINTER;
    if (!(lic = calloc( 1, sizeof(*lic) ))) return E_OUTOFMEMORY;
    lic->IStoreAppLicense_iface.lpVtbl = &sl_vtbl;
    lic->ref = 1;
    if (!(ao = calloc( 1, sizeof(*ao) ))) { free( lic ); return E_OUTOFMEMORY; }
    ao->op_iface.lpVtbl = &al_op_vtbl;
    ao->info_iface.lpVtbl = &al_info_vtbl;
    ao->ref = 1;
    ao->result = &lic->IStoreAppLicense_iface;
    *op = &ao->op_iface;
    return S_OK;
}
static HRESULT WINAPI sc_GetCurProd( IStoreContext *i, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }
static HRESULT WINAPI sc_GetProds( IStoreContext *i, IInspectable *a, IInspectable *b, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }
static HRESULT WINAPI sc_GetAssoc( IStoreContext *i, IInspectable *a, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }
static HRESULT WINAPI sc_GetAssocPage( IStoreContext *i, IInspectable *a, UINT32 m, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }
static HRESULT WINAPI sc_GetUserColl( IStoreContext *i, IInspectable *a, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }
static HRESULT WINAPI sc_GetUserCollPage( IStoreContext *i, IInspectable *a, UINT32 m, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }

static const IStoreContextVtbl sc_vtbl =
{
    sc_QI, sc_AddRef, sc_Release, sc_GetIids, sc_GetName, sc_GetTrust,
    sc_get_User, sc_add_Offline, sc_rem_Offline, sc_GetCustPurch, sc_GetCustColl,
    sc_GetAppLicenseAsync, sc_GetCurProd, sc_GetProds, sc_GetAssoc, sc_GetAssocPage,
    sc_GetUserColl, sc_GetUserCollPage,
};

struct sc_statics
{
    IActivationFactory IActivationFactory_iface;
    IStoreContextStatics statics_iface;
};

static HRESULT WINAPI scf_QI( IActivationFactory *i, REFIID iid, void **out );
static ULONG WINAPI scf_AddRef( IActivationFactory *i ) { return 2; }
static ULONG WINAPI scf_Release( IActivationFactory *i ) { return 1; }
static HRESULT WINAPI scf_GetIids( IActivationFactory *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI scf_GetName( IActivationFactory *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Services.Store.StoreContext", 35, n ); }
static HRESULT WINAPI scf_GetTrust( IActivationFactory *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI scf_Activate( IActivationFactory *i, IInspectable **out ) { *out = NULL; return E_NOTIMPL; }
static const IActivationFactoryVtbl scf_vtbl =
{
    scf_QI, scf_AddRef, scf_Release, scf_GetIids, scf_GetName, scf_GetTrust, scf_Activate,
};

static HRESULT WINAPI scs_QI( IStoreContextStatics *i, REFIID iid, void **out );
static ULONG WINAPI scs_AddRef( IStoreContextStatics *i ) { return 2; }
static ULONG WINAPI scs_Release( IStoreContextStatics *i ) { return 1; }
static HRESULT WINAPI scs_GetIids( IStoreContextStatics *i, ULONG *c, IID **ids ) { *c = 0; *ids = NULL; return S_OK; }
static HRESULT WINAPI scs_GetName( IStoreContextStatics *i, HSTRING *n ) { return WindowsCreateString( L"Windows.Services.Store.StoreContext", 35, n ); }
static HRESULT WINAPI scs_GetTrust( IStoreContextStatics *i, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI scs_GetDefault( IStoreContextStatics *i, IStoreContext **value )
{
    struct store_context *c;
    if (!value) return E_POINTER;
    if (!(c = calloc( 1, sizeof(*c) ))) return E_OUTOFMEMORY;
    c->IStoreContext_iface.lpVtbl = &sc_vtbl;
    c->ref = 1;
    *value = &c->IStoreContext_iface;
    return S_OK;
}
static HRESULT WINAPI scs_GetForUser( IStoreContextStatics *i, IUser *user, IStoreContext **value )
{
    return scs_GetDefault( i, value );
}
static const IStoreContextStaticsVtbl scs_vtbl =
{
    scs_QI, scs_AddRef, scs_Release, scs_GetIids, scs_GetName, scs_GetTrust,
    scs_GetDefault, scs_GetForUser,
};

static struct sc_statics store_statics = { { &scf_vtbl }, { &scs_vtbl } };

static HRESULT WINAPI scf_QI( IActivationFactory *i, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_IActivationFactory ))
    { *out = &store_statics.IActivationFactory_iface; return S_OK; }
    if (IsEqualGUID( iid, &IID_IStoreContextStatics ))
    { *out = &store_statics.statics_iface; return S_OK; }
    *out = NULL;
    return E_NOINTERFACE;
}
static HRESULT WINAPI scs_QI( IStoreContextStatics *i, REFIID iid, void **out )
{
    return scf_QI( &store_statics.IActivationFactory_iface, iid, out );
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
    if (!wcscmp( buf, RuntimeClass_Windows_Services_Store_StoreContext ))
    {
        *factory = &store_statics.IActivationFactory_iface;
        return S_OK;
    }
    *factory = NULL;
    return CLASS_E_CLASSNOTAVAILABLE;
}

HRESULT WINAPI DllCanUnloadNow( void )
{
    return S_FALSE;
}
