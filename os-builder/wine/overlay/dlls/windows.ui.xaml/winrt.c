/* Classes outside of Windows.UI.Xaml that store applications expect: asynchronous results, cryptography, dialogs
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

#define COBJMACROS
#define WIDL_using_Windows_Storage_Streams
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include "xamlobj.h"
#include "wine/debug.h"
#include "winuser.h"
#include "winreg.h"
#include "bcrypt.h"
#include "windows.storage.streams.h"
#include "robuffer.h"

WINE_DEFAULT_DEBUG_CHANNEL(xaml);

extern LONG WINAPI RtlGetVersion( RTL_OSVERSIONINFOEXW *info );

LOCAL_GUID( IID_async_info, 0x00000036, 0x0000, 0x0000, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46 );
LOCAL_GUID( IID_buffer_factory, 0x71af914d, 0xc10f, 0x484b, 0xbc, 0x50, 0x14, 0xbc, 0x62, 0x3b, 0x3a, 0x27 );
LOCAL_GUID( IID_buffer_access, 0x905a0fef, 0xbc53, 0x11df, 0x8c, 0x49, 0x00, 0x1e, 0x4f, 0xc6, 0x86, 0xda );

/* ==================== asynchronous operations ==================== */

struct async
{
    const void *const *vtbl;
    const void *const *info_vtbl;
    LONG ref;
    const struct xaml_type *type, *result_type;
    CRITICAL_SECTION cs;
    AsyncStatus status;
    HRESULT hr;
    IUnknown *handler;
    BYTE result[40];
};

static struct async *async_from_info( void *iface ) { return CONTAINING_RECORD( iface, struct async, info_vtbl ); }

static HRESULT WINAPI async_QueryInterface( struct async *op, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_async_info )) *out = &op->info_vtbl;
    else if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
             IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &op->type->iid )) *out = op;
    else
    {
        WARN( "%s has no %s\n", debugstr_w(op->type->name), debugstr_guid(iid) );
        *out = NULL;
        return E_NOINTERFACE;
    }
    InterlockedIncrement( &op->ref );
    return S_OK;
}
static ULONG WINAPI async_AddRef( struct async *op ) { return InterlockedIncrement( &op->ref ); }
static ULONG WINAPI async_Release( struct async *op )
{
    ULONG ref = InterlockedDecrement( &op->ref );
    if (ref) return ref;
    if (op->handler) IUnknown_Release( op->handler );
    if (op->result_type && op->result_type->kind == XT_OBJECT && *(IUnknown **)op->result) IUnknown_Release( *(IUnknown **)op->result );
    if (op->result_type && op->result_type->kind == XT_STRING) WindowsDeleteString( *(HSTRING *)op->result );
    DeleteCriticalSection( &op->cs );
    free( op );
    return 0;
}
static HRESULT WINAPI async_GetIids( void *iface, ULONG *count, IID **iids ) { *count = 0; *iids = NULL; return S_OK; }
static HRESULT WINAPI async_GetRuntimeClassName( struct async *op, HSTRING *name )
{
    return WindowsCreateString( op->type->name, wcslen( op->type->name ), name );
}
static HRESULT WINAPI async_GetTrustLevel( void *iface, TrustLevel *level ) { *level = BaseTrust; return S_OK; }

static void async_notify( struct async *op, IUnknown *handler, AsyncStatus status )
{
    ((HRESULT (WINAPI *)( void *, void *, AsyncStatus ))(*(void ***)handler)[3])( handler, op, status );
}

static HRESULT WINAPI async_put_Completed( struct async *op, IUnknown *handler )
{
    AsyncStatus status;
    EnterCriticalSection( &op->cs );
    if (op->handler) { LeaveCriticalSection( &op->cs ); return E_ILLEGAL_DELEGATE_ASSIGNMENT; }
    if ((op->handler = handler)) IUnknown_AddRef( handler );
    status = op->status;
    LeaveCriticalSection( &op->cs );
    if (handler && status != Started) async_notify( op, handler, status );
    return S_OK;
}
static HRESULT WINAPI async_get_Completed( struct async *op, IUnknown **handler )
{
    if ((*handler = op->handler)) IUnknown_AddRef( *handler );
    return S_OK;
}
static HRESULT WINAPI async_GetResults( struct async *op, void *result )
{
    if (op->status == Started) return E_ILLEGAL_METHOD_CALL;
    if (op->status == Error) return op->hr;
    if (!op->result_type) return S_OK;
    memcpy( result, op->result, op->result_type->size );
    if (op->result_type->kind == XT_OBJECT && *(IUnknown **)result) IUnknown_AddRef( *(IUnknown **)result );
    if (op->result_type->kind == XT_STRING) return WindowsDuplicateString( *(HSTRING *)op->result, result );
    return S_OK;
}
/* without a result the method has no such argument */
static HRESULT WINAPI action_GetResults( struct async *op ) { return async_GetResults( op, NULL ); }

#define ASYNC_INSPECTABLE async_QueryInterface, async_AddRef, async_Release, async_GetIids, async_GetRuntimeClassName, async_GetTrustLevel
static const void *const async_vtbl[] = { ASYNC_INSPECTABLE, async_put_Completed, async_get_Completed, async_GetResults };
static const void *const action_vtbl[] = { ASYNC_INSPECTABLE, async_put_Completed, async_get_Completed, action_GetResults };

static HRESULT WINAPI info_QueryInterface( void *iface, REFIID iid, void **out ) { return async_QueryInterface( async_from_info( iface ), iid, out ); }
static ULONG WINAPI info_AddRef( void *iface ) { return async_AddRef( async_from_info( iface ) ); }
static ULONG WINAPI info_Release( void *iface ) { return async_Release( async_from_info( iface ) ); }
static HRESULT WINAPI info_GetRuntimeClassName( void *iface, HSTRING *name ) { return async_GetRuntimeClassName( async_from_info( iface ), name ); }
static HRESULT WINAPI info_get_Id( void *iface, UINT32 *id ) { *id = 1; return S_OK; }
static HRESULT WINAPI info_get_Status( void *iface, AsyncStatus *status ) { *status = async_from_info( iface )->status; return S_OK; }
static HRESULT WINAPI info_get_ErrorCode( void *iface, HRESULT *hr ) { *hr = async_from_info( iface )->hr; return S_OK; }
static HRESULT WINAPI info_Cancel( void *iface ) { return S_OK; }
static HRESULT WINAPI info_Close( void *iface ) { return S_OK; }
static const void *const info_vtbl[] =
{
    info_QueryInterface, info_AddRef, info_Release, async_GetIids, info_GetRuntimeClassName, async_GetTrustLevel,
    info_get_Id, info_get_Status, info_get_ErrorCode, info_Cancel, info_Close
};

static void async_set( struct async *op, HRESULT hr, const void *result )
{
    op->hr = hr;
    if (SUCCEEDED(hr) && result && op->result_type)
    {
        memcpy( op->result, result, op->result_type->size );
        if (op->result_type->kind == XT_OBJECT && *(IUnknown **)result) IUnknown_AddRef( *(IUnknown **)result );
        if (op->result_type->kind == XT_STRING) WindowsDuplicateString( *(HSTRING *)result, (HSTRING *)op->result );
    }
    op->status = SUCCEEDED(hr) ? Completed : Error;
}

HRESULT xaml_async( const struct xaml_type *type, const struct xaml_type *result_type, HRESULT hr, const void *result, void **out )
{
    struct async *op;

    *out = NULL;
    if (!(op = calloc( 1, sizeof(*op) ))) return E_OUTOFMEMORY;
    op->vtbl = result_type ? async_vtbl : action_vtbl;
    op->info_vtbl = info_vtbl;
    op->ref = 1;
    op->type = type;
    op->result_type = result_type;
    InitializeCriticalSection( &op->cs );
    if (hr != E_PENDING) async_set( op, hr, result );
    *out = op;
    return S_OK;
}

void xaml_async_finish( void *async, HRESULT hr, const void *result )
{
    struct async *op = async;
    IUnknown *handler;

    EnterCriticalSection( &op->cs );
    async_set( op, hr, result );
    handler = op->handler;
    LeaveCriticalSection( &op->cs );
    if (handler) async_notify( op, handler, op->status );
}

/* ==================== buffers ==================== */

static HRESULT buffer_create( const void *data, UINT32 size, void **out )
{
    static const WCHAR name[] = L"Windows.Storage.Streams.Buffer";
    IBufferByteAccess *access;
    IBufferFactory *factory;
    HSTRING_HEADER hdr;
    IBuffer *buffer;
    HSTRING str;
    HRESULT hr;
    BYTE *dst;

    *out = NULL;
    WindowsCreateStringReference( name, ARRAY_SIZE(name) - 1, &hdr, &str );
    if (FAILED(hr = RoGetActivationFactory( str, &IID_buffer_factory, (void **)&factory ))) return hr;
    hr = IBufferFactory_Create( factory, size, &buffer );
    IBufferFactory_Release( factory );
    if (FAILED(hr)) return hr;
    if (SUCCEEDED(hr = IBuffer_QueryInterface( buffer, &IID_buffer_access, (void **)&access )))
    {
        if (SUCCEEDED(hr = IBufferByteAccess_Buffer( access, &dst )) && size) memcpy( dst, data, size );
        IBufferByteAccess_Release( access );
    }
    if (SUCCEEDED(hr)) hr = IBuffer_put_Length( buffer, size );
    if (FAILED(hr)) IBuffer_Release( buffer );
    else *out = buffer;
    return hr;
}

static HRESULT buffer_data( void *buffer, BYTE **data, UINT32 *size )
{
    IBufferByteAccess *access;
    HRESULT hr;

    *data = NULL;
    *size = 0;
    if (!buffer) return S_OK;
    if (FAILED(hr = IBuffer_get_Length( (IBuffer *)buffer, size )) || !*size) return hr;
    if (FAILED(hr = IBuffer_QueryInterface( (IBuffer *)buffer, &IID_buffer_access, (void **)&access ))) return hr;
    hr = IBufferByteAccess_Buffer( access, data );
    IBufferByteAccess_Release( access );
    return hr;
}

/* ==================== Windows.Security.Cryptography.Core ==================== */

struct crypto { BCRYPT_ALG_HANDLE alg; BCRYPT_HASH_HANDLE hash; BCRYPT_KEY_HANDLE key; UINT32 size; BOOL padding; };

static void crypto_free( void *native )
{
    struct crypto *c = native;
    if (c->hash) BCryptDestroyHash( c->hash );
    if (c->key) BCryptDestroyKey( c->key );
    if (c->alg) BCryptCloseAlgorithmProvider( c->alg, 0 );
    free( c );
}

static struct crypto *crypto_attach( struct xaml_object *obj )
{
    struct crypto *c = calloc( 1, sizeof(*c) );
    obj->native = c;
    obj->native_free = c ? crypto_free : NULL;
    return c;
}

static HRESULT crypto_hash_open( HSTRING name, struct crypto *c )
{
    ULONG len;
    NTSTATUS status = BCryptOpenAlgorithmProvider( &c->alg, WindowsGetStringRawBuffer( name, NULL ), NULL, 0 );
    if (!status) status = BCryptGetProperty( c->alg, BCRYPT_HASH_LENGTH, (UCHAR *)&c->size, sizeof(c->size), &len, 0 );
    return status ? HRESULT_FROM_NT( status ) : S_OK;
}

HRESULT WINAPI IHashAlgorithmProviderStatics_OpenAlgorithm( void *iface, HSTRING arg_algorithm, void **result )
{
    struct xaml_object *obj;
    struct crypto *c;
    HRESULT hr;

    TRACE( "%s\n", debugstr_hstring(arg_algorithm) );
    *result = NULL;
    if (!(obj = xaml_new( &xaml_class_HashAlgorithmProvider )) || !(c = crypto_attach( obj ))) return E_OUTOFMEMORY;
    if (FAILED(hr = crypto_hash_open( arg_algorithm, c ))) { xaml_Release( xaml_default_iface( obj ) ); return hr; }
    xaml_set( obj, PROP_AlgorithmName, &arg_algorithm );
    xaml_set( obj, PROP_HashLength, &c->size );
    *result = xaml_default_iface( obj );
    return S_OK;
}

HRESULT WINAPI IHashAlgorithmProvider_HashData( void *iface, void *arg_data, void **result )
{
    struct crypto *c = xaml_from_iface( iface )->native;
    BYTE *data, hash[64];
    NTSTATUS status;
    UINT32 size;
    HRESULT hr;

    *result = NULL;
    if (FAILED(hr = buffer_data( arg_data, &data, &size ))) return hr;
    if ((status = BCryptHash( c->alg, NULL, 0, data, size, hash, c->size ))) return HRESULT_FROM_NT( status );
    return buffer_create( hash, c->size, result );
}

HRESULT WINAPI IHashAlgorithmProvider_CreateHash( void *iface, void **result )
{
    struct xaml_object *obj;
    HSTRING name = NULL;
    struct crypto *c;
    HRESULT hr;

    *result = NULL;
    if (!(obj = xaml_new( &xaml_class_CryptographicHash )) || !(c = crypto_attach( obj ))) return E_OUTOFMEMORY;
    IHashAlgorithmProvider_get_AlgorithmName_( iface, &name );
    if (SUCCEEDED(hr = crypto_hash_open( name, c )) && BCryptCreateHash( c->alg, &c->hash, NULL, 0, NULL, 0, 0 )) hr = E_FAIL;
    WindowsDeleteString( name );
    if (FAILED(hr)) { xaml_Release( xaml_default_iface( obj ) ); return hr; }
    *result = xaml_default_iface( obj );
    return S_OK;
}

HRESULT WINAPI IHashComputation_Append( void *iface, void *arg_data )
{
    struct crypto *c = xaml_from_iface( iface )->native;
    UINT32 size;
    BYTE *data;
    HRESULT hr;

    if (FAILED(hr = buffer_data( arg_data, &data, &size )) || !size) return hr;
    return BCryptHashData( c->hash, data, size, 0 ) ? E_FAIL : S_OK;
}

HRESULT WINAPI IHashComputation_GetValueAndReset( void *iface, void **result )
{
    struct crypto *c = xaml_from_iface( iface )->native;
    BYTE hash[64];

    *result = NULL;
    if (BCryptFinishHash( c->hash, hash, c->size, 0 )) return E_FAIL;
    BCryptDestroyHash( c->hash );
    c->hash = NULL;
    if (BCryptCreateHash( c->alg, &c->hash, NULL, 0, NULL, 0, 0 )) return E_FAIL;
    return buffer_create( hash, c->size, result );
}

/* names look like AES_CBC_PKCS7 */
static HRESULT cipher_open( HSTRING name, struct crypto *c )
{
    const WCHAR *str = WindowsGetStringRawBuffer( name, NULL ), *mode = wcschr( str, '_' );
    WCHAR alg[16] = L"";
    NTSTATUS status;
    ULONG len;

    if ((mode ? mode - str : wcslen( str )) >= ARRAY_SIZE(alg)) return E_INVALIDARG;
    memcpy( alg, str, (mode ? mode - str : wcslen( str )) * sizeof(WCHAR) );
    c->padding = !!wcsstr( str, L"_PKCS7" );
    if ((status = BCryptOpenAlgorithmProvider( &c->alg, alg, NULL, 0 ))) return HRESULT_FROM_NT( status );
    if (mode)
    {
        const WCHAR *chain = !wcsncmp( mode, L"_ECB", 4 ) ? BCRYPT_CHAIN_MODE_ECB : !wcsncmp( mode, L"_GCM", 4 ) ? BCRYPT_CHAIN_MODE_GCM :
                             !wcsncmp( mode, L"_CCM", 4 ) ? BCRYPT_CHAIN_MODE_CCM : BCRYPT_CHAIN_MODE_CBC;
        if ((status = BCryptSetProperty( c->alg, BCRYPT_CHAINING_MODE, (UCHAR *)chain, (wcslen( chain ) + 1) * sizeof(WCHAR), 0 )))
            return HRESULT_FROM_NT( status );
    }
    if (BCryptGetProperty( c->alg, BCRYPT_BLOCK_LENGTH, (UCHAR *)&c->size, sizeof(c->size), &len, 0 )) c->size = 1;
    return S_OK;
}

HRESULT WINAPI ISymmetricKeyAlgorithmProviderStatics_OpenAlgorithm( void *iface, HSTRING arg_algorithm, void **result )
{
    struct xaml_object *obj;
    struct crypto *c;
    HRESULT hr;

    TRACE( "%s\n", debugstr_hstring(arg_algorithm) );
    *result = NULL;
    if (!(obj = xaml_new( &xaml_class_SymmetricKeyAlgorithmProvider )) || !(c = crypto_attach( obj ))) return E_OUTOFMEMORY;
    if (FAILED(hr = cipher_open( arg_algorithm, c ))) { xaml_Release( xaml_default_iface( obj ) ); return hr; }
    xaml_set( obj, PROP_AlgorithmName, &arg_algorithm );
    xaml_set( obj, PROP_BlockLength, &c->size );
    *result = xaml_default_iface( obj );
    return S_OK;
}

HRESULT WINAPI ISymmetricKeyAlgorithmProvider_CreateSymmetricKey( void *iface, void *arg_keyMaterial, void **result )
{
    struct xaml_object *obj;
    UINT32 size, bits;
    HSTRING name = NULL;
    struct crypto *c;
    BYTE *data;
    HRESULT hr;

    *result = NULL;
    if (FAILED(hr = buffer_data( arg_keyMaterial, &data, &size ))) return hr;
    if (!size) return E_INVALIDARG;
    if (!(obj = xaml_new( &xaml_class_CryptographicKey )) || !(c = crypto_attach( obj ))) return E_OUTOFMEMORY;
    ISymmetricKeyAlgorithmProvider_get_AlgorithmName_( iface, &name );
    if (SUCCEEDED(hr = cipher_open( name, c )))
    {
        BCRYPT_KEY_LENGTHS_STRUCT lengths;
        NTSTATUS status;
        ULONG len;

        /* what is longer than the key is ignored */
        if (!BCryptGetProperty( c->alg, BCRYPT_KEY_LENGTHS, (UCHAR *)&lengths, sizeof(lengths), &len, 0 ) && size * 8 > lengths.dwMaxLength)
            size = lengths.dwMaxLength / 8;
        else if (!wcsncmp( WindowsGetStringRawBuffer( name, NULL ), L"DES_", 4 )) size = min( size, 8 );
        if ((status = BCryptGenerateSymmetricKey( c->alg, &c->key, NULL, 0, data, size, 0 )))
        {
            WARN( "%s, %u bytes: %#lx\n", debugstr_hstring(name), size, status );
            hr = E_INVALIDARG;
        }
    }
    WindowsDeleteString( name );
    if (FAILED(hr)) { xaml_Release( xaml_default_iface( obj ) ); return hr; }
    bits = size * 8;
    xaml_set( obj, PROP_KeySize, &bits );
    *result = xaml_default_iface( obj );
    return S_OK;
}

static HRESULT crypt( BOOL encrypt, void *key, void *buffer, void *iv_buffer, void **result )
{
    struct xaml_object *obj = key ? xaml_from_iface( key ) : NULL;
    BYTE *data, *iv_data, *out, iv[32] = {0};
    UINT32 size, iv_size;
    struct crypto *c;
    NTSTATUS status;
    ULONG len = 0;
    HRESULT hr;

    *result = NULL;
    if (!obj || !(c = obj->native) || !c->key) return E_INVALIDARG;
    if (FAILED(hr = buffer_data( buffer, &data, &size ))) return hr;
    if (FAILED(hr = buffer_data( iv_buffer, &iv_data, &iv_size ))) return hr;
    if (iv_size > sizeof(iv)) return E_INVALIDARG;
    if (iv_size) memcpy( iv, iv_data, iv_size );    /* bcrypt changes it */
    if (!(out = malloc( size + 64 ))) return E_OUTOFMEMORY;
    status = (encrypt ? BCryptEncrypt : BCryptDecrypt)( c->key, data, size, NULL, iv_size ? iv : NULL, iv_size, out, size + 64, &len,
                                                        c->padding ? BCRYPT_BLOCK_PADDING : 0 );
    hr = status ? HRESULT_FROM_NT( status ) : buffer_create( out, len, result );
    free( out );
    return hr;
}

HRESULT WINAPI ICryptographicEngineStatics_Encrypt( void *iface, void *arg_key, void *arg_data, void *arg_iv, void **result )
{
    return crypt( TRUE, arg_key, arg_data, arg_iv, result );
}
HRESULT WINAPI ICryptographicEngineStatics_Decrypt( void *iface, void *arg_key, void *arg_data, void *arg_iv, void **result )
{
    return crypt( FALSE, arg_key, arg_data, arg_iv, result );
}

/* ==================== the display ==================== */

HRESULT WINAPI IDisplayRequest_RequestActive( void *iface )
{
    struct xaml_object *obj = xaml_from_iface( iface );
    obj->native = (void *)((ULONG_PTR)obj->native + 1);
    SetThreadExecutionState( ES_CONTINUOUS | ES_DISPLAY_REQUIRED );
    return S_OK;
}
HRESULT WINAPI IDisplayRequest_RequestRelease( void *iface )
{
    struct xaml_object *obj = xaml_from_iface( iface );
    if (!obj->native) return E_ILLEGAL_METHOD_CALL;
    obj->native = (void *)((ULONG_PTR)obj->native - 1);
    if (!obj->native) SetThreadExecutionState( ES_CONTINUOUS );
    return S_OK;
}

HRESULT WINAPI IDisplayPropertiesStatics_get_CurrentOrientation( void *iface, INT32 *result )
{
    *result = GetSystemMetrics( SM_CXSCREEN ) >= GetSystemMetrics( SM_CYSCREEN ) ? 1 : 2;  /* Landscape, Portrait */
    return S_OK;
}
HRESULT WINAPI IDisplayPropertiesStatics_get_NativeOrientation( void *iface, INT32 *result )
{
    return IDisplayPropertiesStatics_get_CurrentOrientation( iface, result );
}
HRESULT WINAPI IDisplayPropertiesStatics_get_LogicalDpi( void *iface, FLOAT *result ) { *result = 96; return S_OK; }
HRESULT WINAPI IDisplayPropertiesStatics_get_ResolutionScale( void *iface, INT32 *result ) { *result = 100; return S_OK; }

/* there is no such sensor */
HRESULT WINAPI IGyrometerStatics_GetDefault( void *iface, void **result ) { *result = NULL; return S_OK; }

/* ==================== objects there is one of ==================== */

static HRESULT singleton( const struct xaml_class *cls, struct xaml_object **obj, void **result )
{
    *result = NULL;
    if (!*obj)
    {
        struct xaml_object *created = xaml_new( cls );
        if (!created) return E_OUTOFMEMORY;
        if (InterlockedCompareExchangePointer( (void **)obj, created, NULL )) xaml_Release( xaml_default_iface( created ) );
    }
    *result = xaml_default_iface( *obj );
    xaml_AddRef( *result );
    return S_OK;
}

HRESULT WINAPI ISettingsPaneStatics_GetForCurrentView( void *iface, void **result )
{
    static struct xaml_object *pane;
    return singleton( &xaml_class_SettingsPane, &pane, result );
}

static struct xaml_object *tile_updater, *badge_updater;
HRESULT WINAPI ITileUpdateManagerStatics_CreateTileUpdaterForApplication( void *iface, void **result )
{
    return singleton( &xaml_class_TileUpdater, &tile_updater, result );
}
HRESULT WINAPI IBadgeUpdateManagerStatics_CreateBadgeUpdaterForApplication( void *iface, void **result )
{
    return singleton( &xaml_class_BadgeUpdater, &badge_updater, result );
}

/* templates of tiles and badges: the text of the documents does not matter, nothing shows them */
static HRESULT template_create( const WCHAR *xml, void **result )
{
    static const WCHAR name[] = L"Windows.Data.Xml.Dom.XmlDocument";
    static const GUID iid_io = { 0x6cd0e74e, 0xee65, 0x4489, { 0x9e, 0xbf, 0xca, 0x43, 0xe8, 0x7b, 0xa6, 0x37 } };
    static const GUID iid_doc = { 0xf7f3a506, 0x1e87, 0x42d6, { 0xbc, 0xfb, 0xb8, 0xc8, 0x09, 0xfa, 0x54, 0x94 } };
    IInspectable *doc;
    HSTRING str;
    HRESULT hr;
    void *io;

    *result = NULL;
    WindowsCreateString( name, ARRAY_SIZE(name) - 1, &str );
    hr = RoActivateInstance( str, &doc );
    WindowsDeleteString( str );
    if (FAILED(hr)) return hr;
    if (SUCCEEDED(hr = IInspectable_QueryInterface( doc, &iid_io, &io )))
    {
        WindowsCreateString( xml, wcslen( xml ), &str );
        hr = ((HRESULT (WINAPI *)( void *, HSTRING ))(*(void ***)io)[6])( io, str );
        WindowsDeleteString( str );
        IUnknown_Release( (IUnknown *)io );
    }
    if (SUCCEEDED(hr)) hr = IInspectable_QueryInterface( doc, &iid_doc, result );
    IInspectable_Release( doc );
    return hr;
}

HRESULT WINAPI ITileUpdateManagerStatics_GetTemplateContent( void *iface, INT32 arg_type, void **result )
{
    return template_create( L"<tile><visual><binding template=\"TileSquareImage\"><image id=\"1\" src=\"\"/><text id=\"1\"></text><text id=\"2\"></text>"
                            L"<text id=\"3\"></text></binding></visual></tile>", result );
}
HRESULT WINAPI IBadgeUpdateManagerStatics_GetTemplateContent( void *iface, INT32 arg_type, void **result )
{
    return template_create( L"<badge value=\"\"/>", result );
}

HRESULT WINAPI IBackgroundExecutionManagerStatics_GetAccessStatus( void *iface, INT32 *result ) { *result = 4; return S_OK; } /* Denied */
HRESULT WINAPI IBackgroundExecutionManagerStatics_RequestAccessAsync( void *iface, void **result )
{
    INT32 status = 4;
    return xaml_async( RT_IBackgroundExecutionManagerStatics_RequestAccessAsync, RV_IBackgroundExecutionManagerStatics_RequestAccessAsync,
                       S_OK, &status, result );
}

/* ==================== MessageDialog ==================== */

struct dialog { struct xaml_object *obj; void *async; HSTRING text, title, labels[3]; UINT count, chosen; };
static __thread struct dialog *shown_dialog;

static LRESULT CALLBACK dialog_hook( int code, WPARAM wp, LPARAM lp )
{
    static const UINT ids[4][3] = { {0}, { IDOK }, { IDYES, IDNO }, { IDYES, IDNO, IDCANCEL } };
    struct dialog *d = shown_dialog;
    UINT i;

    if (code == HCBT_ACTIVATE && d)
    {
        for (i = 0; i < d->count; i++) SetDlgItemTextW( (HWND)wp, ids[d->count][i], WindowsGetStringRawBuffer( d->labels[i], NULL ) );
        if (d->count == 1) SetDlgItemTextW( (HWND)wp, IDCANCEL, WindowsGetStringRawBuffer( d->labels[0], NULL ) );
        shown_dialog = NULL;
    }
    return CallNextHookEx( NULL, code, wp, lp );
}

static void dialog_done( void *arg )
{
    struct xaml_object *commands, *cmd = NULL;
    struct dialog *d = arg;
    void *command = NULL, *handler = NULL;
    UINT i;

    if ((commands = xaml_get_object( d->obj, PROP_Commands )) && d->chosen < commands->item_count)
    {
        command = commands->items[d->chosen];
        cmd = xaml_from_iface( command );
    }
    /* the label is what the application asks for when there were no commands */
    if (!command && (cmd = xaml_new( &xaml_class_UICommand )))
    {
        xaml_set( cmd, PROP_Label, &d->labels[0] );
        command = xaml_default_iface( cmd );
    }
    else if (command) IUnknown_AddRef( (IUnknown *)command );
    if (cmd) IUICommand_get_Invoked_( command, &handler );
    if (handler)
    {
        ((HRESULT (WINAPI *)( void *, void * ))(*(void ***)handler)[3])( handler, command );
        IUnknown_Release( (IUnknown *)handler );
    }
    xaml_async_finish( d->async, S_OK, &command );
    if (command) IUnknown_Release( (IUnknown *)command );
    IUnknown_Release( (IUnknown *)d->async );
    IInspectable_Release( xaml_identity( d->obj ) );
    WindowsDeleteString( d->text );
    WindowsDeleteString( d->title );
    for (i = 0; i < ARRAY_SIZE(d->labels); i++) WindowsDeleteString( d->labels[i] );
    free( d );
}

static DWORD WINAPI dialog_thread( void *arg )
{
    static const UINT styles[] = { MB_OK, MB_OK, MB_YESNO, MB_YESNOCANCEL };
    struct dialog *d = arg;
    HHOOK hook = SetWindowsHookExW( WH_CBT, dialog_hook, NULL, GetCurrentThreadId() );
    int ret;

    shown_dialog = d;
    ret = MessageBoxW( xaml_hwnd(), WindowsGetStringRawBuffer( d->text, NULL ), WindowsGetStringRawBuffer( d->title, NULL ), styles[d->count] );
    UnhookWindowsHookEx( hook );
    d->chosen = ret == IDNO ? 1 : ret == IDCANCEL && d->count == 3 ? 2 : 0;
    xaml_run_on_ui( dialog_done, d );
    return 0;
}

HRESULT WINAPI IMessageDialog_ShowAsync( void *iface, void **result )
{
    struct xaml_object *commands, *cmd;
    struct dialog *d;
    HANDLE thread;
    HRESULT hr;
    UINT i;

    *result = NULL;
    if (!(d = calloc( 1, sizeof(*d) ))) return E_OUTOFMEMORY;
    if (FAILED(hr = xaml_async( RT_IMessageDialog_ShowAsync, RV_IMessageDialog_ShowAsync, E_PENDING, NULL, &d->async ))) { free( d ); return hr; }
    d->obj = xaml_from_iface( iface );
    IInspectable_AddRef( xaml_identity( d->obj ) );
    IMessageDialog_get_Content_( iface, &d->text );
    IMessageDialog_get_Title_( iface, &d->title );
    if ((commands = xaml_get_object( d->obj, PROP_Commands ))) d->count = min( commands->item_count, 3 );
    for (i = 0; i < d->count; i++)
        if ((cmd = xaml_from_iface( commands->items[i] ))) IUICommand_get_Label_( commands->items[i], &d->labels[i] );
    if (!d->count) { d->count = 1; WindowsCreateString( L"OK", 2, &d->labels[0] ); }
    FIXME( "%s: %s\n", debugstr_hstring(d->title), debugstr_hstring(d->text) );
    *result = d->async;
    IUnknown_AddRef( (IUnknown *)d->async );
    if ((thread = CreateThread( NULL, 0, dialog_thread, d, 0, NULL ))) CloseHandle( thread );
    return S_OK;
}

/* ==================== Windows.System.Profile.HardwareIdentification ==================== */

HRESULT WINAPI IHardwareIdentificationStatics_GetPackageSpecificToken( void *iface, void *arg_nonce, void **result )
{
    static const WCHAR name[] = L"Windows.Security.Cryptography.CryptographicBuffer";
    static const GUID iid_statics = { 0x320b7e22, 0x3cb0, 0x4cdf, { 0x86, 0x63, 0x1d, 0x28, 0x91, 0x00, 0x65, 0xeb } };
    struct xaml_object *token;
    IUnknown *statics = NULL;
    /* component ids as Windows gives them: a kind and a hash, two bytes each; made from the machine's id */
    UINT16 id[8] = { 1, 0, 3, 0, 5, 0, 9, 0 };
    WCHAR guid[64] = L"";
    DWORD size = sizeof(guid), hash = 2166136261u;
    HSTRING str;
    UINT i, j;

    *result = NULL;
    RegGetValueW( HKEY_LOCAL_MACHINE, L"Software\\Microsoft\\Cryptography", L"MachineGuid", RRF_RT_REG_SZ, NULL, guid, &size );
    for (j = 0; j < 4; j++)
    {
        for (i = 0; guid[i]; i++) hash = (hash ^ guid[i]) * 16777619;
        id[j * 2 + 1] = hash ^ (hash >> 16);
    }
    if (!(token = xaml_new( &xaml_class_HardwareToken ))) return E_OUTOFMEMORY;
    WindowsCreateString( name, ARRAY_SIZE(name) - 1, &str );
    if (SUCCEEDED(RoGetActivationFactory( str, &iid_statics, (void **)&statics )))
    {
        static const UINT props[] = { PROP_Id, PROP_Signature, PROP_Certificate };
        for (i = 0; i < ARRAY_SIZE(props); i++)
        {
            void *buffer = NULL;
            /* ICryptographicBufferStatics::CreateFromByteArray */
            ((HRESULT (WINAPI *)( void *, UINT32, BYTE *, void ** ))(*(void ***)statics)[9])( statics, i ? 0 : sizeof(id), (BYTE *)id, &buffer );
            if (!buffer) continue;
            xaml_set( token, props[i], &buffer );
            IUnknown_Release( (IUnknown *)buffer );
        }
        IUnknown_Release( statics );
    }
    WindowsDeleteString( str );
    *result = &token->slots[6];
    return S_OK;
}

/* ==================== Windows.Devices.Enumeration.Pnp.PnpObject ==================== */

/* Applications ask this class for the kind of the computer and, by the driver of its root device, for the version of Windows */

static const WCHAR computer_class[] = L"{4d36e966-e325-11ce-bfc1-08002be10318}";

static void add_property( void *map, HSTRING key, BOOL device )
{
    static const WCHAR name[] = L"Windows.Foundation.PropertyValue";
    static const GUID iid_statics = { 0x629bdbc8, 0xd932, 0x4ff4, { 0x96, 0xb9, 0x8d, 0x96, 0xc5, 0xc1, 0xe8, 0x58 } };
    const WCHAR *str = WindowsGetStringRawBuffer( key, NULL );
    RTL_OSVERSIONINFOEXW version = { .dwOSVersionInfoSize = sizeof(version) };
    WCHAR text[256] = L"";
    void *statics, *value = NULL;
    DWORD size = sizeof(text);
    boolean replaced;
    HSTRING hstr;
    GUID guid;

    WindowsCreateString( name, ARRAY_SIZE(name) - 1, &hstr );
    if (FAILED(RoGetActivationFactory( hstr, &iid_statics, &statics ))) { WindowsDeleteString( hstr ); return; }
    WindowsDeleteString( hstr );

#define BIOS_VALUE(x) RegGetValueW( HKEY_LOCAL_MACHINE, L"Hardware\\Description\\System\\BIOS", x, RRF_RT_REG_SZ, NULL, text, &size )
    if (!wcsnicmp( str, L"{a45c254e-df1c-4efd-8020-67d146a850e0}", 38 ) && wcsstr( str, L"10" ))    /* DEVPKEY_Device_ClassGuid */
    {
        CLSIDFromString( computer_class, &guid );
        if (device) ((HRESULT (WINAPI *)( void *, GUID, void ** ))(*(void ***)statics)[20])( statics, guid, &value );
    }
    else
    {
        if (!wcsnicmp( str, L"{a8b865dd-2e3d-4094-ad97-e593a70c75d6}", 38 ))        /* DEVPKEY_Device_DriverVersion */
        {
            RtlGetVersion( &version );
            if (device) swprintf( text, ARRAY_SIZE(text), L"%lu.%lu.%lu.1", version.dwMajorVersion, version.dwMinorVersion, version.dwBuildNumber );
        }
        else if (!wcsnicmp( str, L"{78c34fc8-104a-4aca-9ea4-524d52996e57}", 38 ) || !wcsicmp( str, L"System.Devices.PrimaryCategory" ))
            wcscpy( text, L"Computer.Desktop" );
        else if (!wcsicmp( str, L"System.Devices.ModelName" )) BIOS_VALUE( L"SystemProductName" );
        else if (!wcsicmp( str, L"System.Devices.Manufacturer" )) BIOS_VALUE( L"SystemManufacturer" );
        else if (!wcsicmp( str, L"System.ItemNameDisplay" ) ||
                 !wcsicmp( str, L"{b725f130-47ef-101a-a5f1-02608c9eebac} 10" ))     /* PKEY_ItemNameDisplay */
        { size = ARRAY_SIZE(text); GetComputerNameW( text, &size ); }
        else FIXME( "property %s\n", debugstr_w(str) );
        WindowsCreateString( text, wcslen( text ), &hstr );
        if (text[0]) ((HRESULT (WINAPI *)( void *, HSTRING, void ** ))(*(void ***)statics)[18])( statics, hstr, &value );
        WindowsDeleteString( hstr );
    }
#undef BIOS_VALUE
    /* A property the computer does not have is left out of the set, as on Windows (Wine's map
     * cannot hold a null value: inserting one crashed Unity games such as Cuphead). */
    if (value)
    {
        ((HRESULT (WINAPI *)( void *, HSTRING, void *, boolean * ))(*(void ***)map)[10])( map, key, value, &replaced );
        IUnknown_Release( (IUnknown *)value );
    }
    IUnknown_Release( (IUnknown *)statics );
}

static HRESULT pnp_object( INT32 type, HSTRING id, void *props, BOOL device, struct xaml_object **out )
{
    static const WCHAR name[] = L"Windows.Foundation.Collections.PropertySet";
    static const GUID iid_map = { 0x1b0d3570, 0x0877, 0x5ec2, { 0x8a, 0x2c, 0x3b, 0x95, 0x39, 0x50, 0x6a, 0xca } };
    struct xaml_object *obj;
    void *map, *it, *view;
    IInspectable *set;
    boolean more;
    HSTRING str;
    HRESULT hr;

    *out = NULL;
    WindowsCreateString( name, ARRAY_SIZE(name) - 1, &str );
    hr = RoActivateInstance( str, &set );
    WindowsDeleteString( str );
    if (FAILED(hr)) return hr;
    hr = IInspectable_QueryInterface( set, &iid_map, &map );
    IInspectable_Release( set );
    if (FAILED(hr)) return hr;
    if (props && SUCCEEDED(((HRESULT (WINAPI *)( void *, void ** ))(*(void ***)props)[6])( props, &it )))
    {
        void **vtbl = *(void ***)it;
        ((HRESULT (WINAPI *)( void *, boolean * ))vtbl[7])( it, &more );
        while (more)
        {
            if (FAILED(((HRESULT (WINAPI *)( void *, HSTRING * ))vtbl[6])( it, &str ))) break;
            TRACE( "%s\n", debugstr_hstring(str) );
            add_property( map, str, device );
            WindowsDeleteString( str );
            if (FAILED(((HRESULT (WINAPI *)( void *, boolean * ))vtbl[8])( it, &more ))) break;
        }
        IUnknown_Release( (IUnknown *)it );
    }
    hr = ((HRESULT (WINAPI *)( void *, void ** ))(*(void ***)map)[9])( map, &view );
    IUnknown_Release( (IUnknown *)map );
    if (FAILED(hr)) return hr;
    if (!(obj = xaml_new( &xaml_class_PnpObject ))) hr = E_OUTOFMEMORY;
    else
    {
        xaml_set( obj, PROP_Type, &type );
        xaml_set( obj, PROP_Id, &id );
        xaml_set( obj, PROP_Properties, &view );
    }
    IUnknown_Release( (IUnknown *)view );
    *out = obj;
    return hr;
}

HRESULT WINAPI IPnpObjectStatics_CreateFromIdAsync( void *iface, INT32 arg_type, HSTRING arg_id, void *arg_requestedProperties, void **result )
{
    struct xaml_object *obj;
    void *ptr = NULL;
    HRESULT hr;

    TRACE( "type %d, id %s\n", arg_type, debugstr_hstring(arg_id) );
    if (SUCCEEDED(hr = pnp_object( arg_type, arg_id, arg_requestedProperties, FALSE, &obj ))) ptr = xaml_default_iface( obj );
    hr = xaml_async( RT_IPnpObjectStatics_CreateFromIdAsync, RV_IPnpObjectStatics_CreateFromIdAsync, hr, &ptr, result );
    if (ptr) xaml_Release( ptr );
    return hr;
}

HRESULT WINAPI IPnpObjectStatics_FindAllAsyncAqsFilter( void *iface, INT32 arg_type, void *arg_requestedProperties, HSTRING arg_aqsFilter, void **result )
{
    struct xaml_object *list = xaml_new( &xaml_class_PnpObjectCollection ), *obj;
    void *ptr;
    HSTRING id;
    HRESULT hr;

    FIXME( "type %d, filter %s: only the computer itself\n", arg_type, debugstr_hstring(arg_aqsFilter) );
    if (!list) return E_OUTOFMEMORY;
    if (arg_type == 3)      /* Device */
    {
        WindowsCreateString( L"ROOT\\ACPI_HAL\\0000", 18, &id );
        if (SUCCEEDED(pnp_object( arg_type, id, arg_requestedProperties, TRUE, &obj )))
        {
            xaml_vector_append( list, xaml_identity( obj ) );
            xaml_Release( xaml_default_iface( obj ) );
        }
        WindowsDeleteString( id );
    }
    ptr = xaml_default_iface( list );
    hr = xaml_async( RT_IPnpObjectStatics_FindAllAsyncAqsFilter, RV_IPnpObjectStatics_FindAllAsyncAqsFilter, S_OK, &ptr, result );
    xaml_Release( ptr );
    return hr;
}

HRESULT WINAPI IPnpObjectStatics_FindAllAsync( void *iface, INT32 arg_type, void *arg_requestedProperties, void **result )
{
    return IPnpObjectStatics_FindAllAsyncAqsFilter( iface, arg_type, arg_requestedProperties, NULL, result );
}

/* windows.devices.enumeration.dll has the watchers */
HRESULT WINAPI IPnpObjectStatics_CreateWatcherAqsFilter( void *iface, INT32 arg_type, void *arg_requestedProperties, HSTRING arg_aqsFilter, void **result )
{
    static const WCHAR name[] = L"Windows.Devices.Enumeration.Pnp.PnpObject";
    static const GUID iid_statics = { 0xb3c32a3d, 0xd168, 0x4660, { 0xbb, 0xf3, 0xa7, 0x33, 0xb1, 0x4b, 0x6e, 0x01 } };
    HRESULT (WINAPI *get_factory)( HSTRING, IActivationFactory ** );
    IActivationFactory *factory;
    void *statics;
    HMODULE dll;
    HSTRING str;
    HRESULT hr;

    *result = NULL;
    if (!(dll = LoadLibraryW( L"windows.devices.enumeration.dll" )) ||
        !(get_factory = (void *)GetProcAddress( dll, "DllGetActivationFactory" ))) return E_NOTIMPL;
    WindowsCreateString( name, ARRAY_SIZE(name) - 1, &str );
    hr = get_factory( str, &factory );
    WindowsDeleteString( str );
    if (FAILED(hr)) return hr;
    if (SUCCEEDED(hr = IActivationFactory_QueryInterface( factory, &iid_statics, &statics )))
    {
        hr = ((HRESULT (WINAPI *)( void *, INT32, void *, HSTRING, void ** ))(*(void ***)statics)[10])( statics, arg_type, arg_requestedProperties, arg_aqsFilter, result );
        IUnknown_Release( (IUnknown *)statics );
    }
    IActivationFactory_Release( factory );
    return hr;
}
HRESULT WINAPI IPnpObjectStatics_CreateWatcher( void *iface, INT32 arg_type, void *arg_requestedProperties, void **result )
{
    return IPnpObjectStatics_CreateWatcherAqsFilter( iface, arg_type, arg_requestedProperties, NULL, result );
}
