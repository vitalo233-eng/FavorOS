/*
 * Xbox Game runtime Library
 *  GDK Component: System API -> XUser
 *
 * Copyright 2026 Olivia Ryan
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

/* The one signed-in user, backed by xodus-service. Handles are references to it. */
struct XUser
{
    LONG ref;
    UINT64 xuid;
    XUserLocalId local_id;
    char gamertag[64];
    XUserAgeGroup age_group;
};

static CRITICAL_SECTION user_cs;
static CRITICAL_SECTION_DEBUG user_cs_debug =
{
    0, 0, &user_cs,
    { &user_cs_debug.ProcessLocksList, &user_cs_debug.ProcessLocksList },
      0, 0, { (DWORD_PTR)(__FILE__ ": user_cs") }
};
static CRITICAL_SECTION user_cs = { &user_cs_debug, -1, 0, 0, 0, 0 };
static struct XUser *current_user;

static XUserHandle user_ref( struct XUser *user )
{
    InterlockedIncrement( &user->ref );
    return user;
}

static void user_unref( struct XUser *user )
{
    if (!InterlockedDecrement( &user->ref )) free( user );
}

static XUserAgeGroup parse_age_group( const char *str )
{
    if (!str) return XUserAgeGroup_Unknown;
    if (!_stricmp( str, "Adult" )) return XUserAgeGroup_Adult;
    if (!_stricmp( str, "Teen" )) return XUserAgeGroup_Teen;
    if (!_stricmp( str, "Child" )) return XUserAgeGroup_Child;
    return XUserAgeGroup_Unknown;
}

/* Signs the default user in through xodus-service; returns a new handle reference. */
static HRESULT sign_in_default_user( XUserHandle *handle )
{
    char *resp = NULL, *xuid = NULL, *gamertag = NULL, *age = NULL;
    struct XUser *user;
    HRESULT hr;

    EnterCriticalSection( &user_cs );
    if (current_user)
    {
        *handle = user_ref( current_user );
        LeaveCriticalSection( &user_cs );
        return S_OK;
    }
    LeaveCriticalSection( &user_cs );

    if (FAILED(hr = xodus_request( XODUS_XBL_USER_REQUEST, NULL, &resp ))) return E_GAMEUSER_NO_DEFAULT_USER;
    xuid = xml_tag( resp, "Xuid" );
    gamertag = xml_tag( resp, "Gamertag" );
    age = xml_tag( resp, "AgeGroup" );
    if (!xuid || !*xuid || !gamertag)
    {
        WARN( "xodus-service has no signed-in user: %s.\n", debugstr_a( resp ) );
        hr = E_GAMEUSER_NO_DEFAULT_USER;
        goto done;
    }
    if (!(user = calloc( 1, sizeof(*user) )))
    {
        hr = E_OUTOFMEMORY;
        goto done;
    }
    user->ref = 1;
    user->xuid = _strtoui64( xuid, NULL, 10 );
    user->local_id.value = 1;
    lstrcpynA( user->gamertag, gamertag, sizeof(user->gamertag) );
    user->age_group = parse_age_group( age );
    TRACE( "signed in %s, xuid %s.\n", debugstr_a( user->gamertag ), wine_dbgstr_longlong( user->xuid ) );

    EnterCriticalSection( &user_cs );
    if (!current_user) current_user = user; /* the global keeps the initial reference */
    else user_unref( user );
    *handle = user_ref( current_user );
    LeaveCriticalSection( &user_cs );
    hr = S_OK;

done:
    free( xuid );
    free( gamertag );
    free( age );
    free( resp );
    return hr;
}

static HRESULT WINAPI user_add_provider( XAsyncOp op, const XAsyncProviderData *data )
{
    XUserHandle *result = data->context;
    HRESULT hr;

    switch (op)
    {
    case XAsyncOp_Begin:
        return x_async_schedule( data->async, 0 );
    case XAsyncOp_DoWork:
        if (FAILED(hr = sign_in_default_user( result ))) return hr;
        x_async_complete( data->async, S_OK, sizeof(XUserHandle) );
        return S_OK;
    case XAsyncOp_GetResult:
        memcpy( data->buffer, result, sizeof(XUserHandle) );
        *result = NULL; /* reference moves to the caller */
        return S_OK;
    case XAsyncOp_Cleanup:
        if (*result) user_unref( *result );
        free( result );
        return S_OK;
    default:
        return S_OK;
    }
}

struct token_request
{
    char *url;
    BOOL force;
    BOOL utf16;
    char *token;
    char *signature;
};

static HRESULT WINAPI token_provider( XAsyncOp op, const XAsyncProviderData *data )
{
    struct token_request *req = data->context;
    char *escaped, *xml, *resp;
    SIZE_T needed;
    HRESULT hr;

    switch (op)
    {
    case XAsyncOp_Begin:
        return x_async_schedule( data->async, 0 );

    case XAsyncOp_DoWork:
        if (!(escaped = xml_escape( req->url ))) return E_OUTOFMEMORY;
        if (!(xml = malloc( strlen( escaped ) + 160 )))
        {
            free( escaped );
            return E_OUTOFMEMORY;
        }
        sprintf( xml, "<XblTokenRequest><Url>%s</Url><TitleId>%u</TitleId><ForceRefresh>%s</ForceRefresh></XblTokenRequest>",
                 escaped, game_title_id(), req->force ? "true" : "false" );
        free( escaped );
        hr = xodus_request( XODUS_XBL_TOKEN_REQUEST, xml, &resp );
        free( xml );
        if (FAILED(hr)) return E_GAMEUSER_FAILED_TO_GET_TOKEN;
        req->token = xml_tag( resp, "Token" );
        req->signature = xml_tag( resp, "Signature" );
        free( resp );
        if (!req->token) return E_GAMEUSER_FAILED_TO_GET_TOKEN;
        if (!req->signature) req->signature = strdup( "" );
        TRACE( "%s -> token %s.\n", debugstr_a( req->url ), *req->token ? "yes" : "none" );
        if (req->utf16)
            needed = sizeof(XUserGetTokenAndSignatureUtf16Data) +
                     (MultiByteToWideChar( CP_UTF8, 0, req->token, -1, NULL, 0 ) +
                      MultiByteToWideChar( CP_UTF8, 0, req->signature, -1, NULL, 0 )) * sizeof(WCHAR);
        else
            needed = sizeof(XUserGetTokenAndSignatureData) + strlen( req->token ) + 1 + strlen( req->signature ) + 1;
        x_async_complete( data->async, S_OK, needed );
        return S_OK;

    case XAsyncOp_GetResult:
        if (req->utf16)
        {
            XUserGetTokenAndSignatureUtf16Data *out = data->buffer;
            WCHAR *str = (WCHAR *)(out + 1);
            int len;

            len = MultiByteToWideChar( CP_UTF8, 0, req->token, -1, str, (data->bufferSize - sizeof(*out)) / sizeof(WCHAR) );
            out->token = str;
            out->tokenCount = len;
            str += len;
            len = MultiByteToWideChar( CP_UTF8, 0, req->signature, -1, str,
                                       (data->bufferSize - sizeof(*out)) / sizeof(WCHAR) - out->tokenCount );
            out->signature = str;
            out->signatureCount = len;
        }
        else
        {
            XUserGetTokenAndSignatureData *out = data->buffer;
            char *str = (char *)(out + 1);

            out->tokenSize = strlen( req->token ) + 1;
            memcpy( str, req->token, out->tokenSize );
            out->token = str;
            str += out->tokenSize;
            out->signatureSize = strlen( req->signature ) + 1;
            memcpy( str, req->signature, out->signatureSize );
            out->signature = str;
        }
        return S_OK;

    case XAsyncOp_Cleanup:
        free( req->url );
        free( req->token );
        free( req->signature );
        free( req );
        return S_OK;

    default:
        return S_OK;
    }
}

static HRESULT begin_token_request( XUserHandle user, XUserGetTokenAndSignatureOptions options, char *url, BOOL utf16,
                                    const void *identity, XAsyncBlock *async )
{
    struct token_request *req;
    HRESULT hr;

    if (!url) return E_OUTOFMEMORY;
    if (!user || !async)
    {
        free( url );
        return E_INVALIDARG;
    }
    if (!(req = calloc( 1, sizeof(*req) )))
    {
        free( url );
        return E_OUTOFMEMORY;
    }
    req->url = url;
    req->force = !!(options & XUserGetTokenAndSignatureOptions_ForceRefresh);
    req->utf16 = utf16;
    if (FAILED(hr = x_async_begin( async, req, identity, "XUserGetTokenAndSignature", token_provider ))) return hr;
    return hr;
}

static char *strdupWtoUtf8( const WCHAR *str )
{
    int len;
    char *ret;

    if (!str) return NULL;
    len = WideCharToMultiByte( CP_UTF8, 0, str, -1, NULL, 0, NULL, NULL );
    if ((ret = malloc( len ))) WideCharToMultiByte( CP_UTF8, 0, str, -1, ret, len, NULL, NULL );
    return ret;
}

struct x_user
{
    IXUserImpl6 IXUserImpl6_iface;
    IXUserGamertagImpl IXUserGamertagImpl_iface;
    IXUserDeviceImpl2 IXUserDeviceImpl2_iface;
    LONG ref;
};

static inline struct x_user *impl_from_IXUserImpl6( IXUserImpl6 *iface )
{
    return CONTAINING_RECORD( iface, struct x_user, IXUserImpl6_iface );
}

static HRESULT WINAPI x_user_QueryInterface( IXUserImpl6 *iface, REFIID iid, void **out )
{
    struct x_user *impl = impl_from_IXUserImpl6( iface );

    TRACE( "iface %p, iid %s, out %p.\n", iface, debugstr_guid( iid ), out );

    if (IsEqualGUID( iid, &IID_IUnknown    ) ||
        IsEqualGUID( iid, &IID_IXUserImpl  ) ||
        IsEqualGUID( iid, &IID_IXUserImpl2 ) ||
        IsEqualGUID( iid, &IID_IXUserImpl3 ) ||
        IsEqualGUID( iid, &IID_IXUserImpl4 ) ||
        IsEqualGUID( iid, &IID_IXUserImpl5 ) ||
        IsEqualGUID( iid, &IID_IXUserImpl6 ))
    {
        IXUserImpl6_AddRef( *out = &impl->IXUserImpl6_iface );
        return S_OK;
    }

    if (IsEqualGUID( iid, &IID_IXUserGamertagImpl ))
    {
        IXUserGamertagImpl_AddRef( *out = &impl->IXUserGamertagImpl_iface );
        return S_OK;
    }

    FIXME( "%s not implemented, returning E_NOINTERFACE.\n", debugstr_guid( iid ) );
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI x_user_AddRef( IXUserImpl6 *iface )
{
    struct x_user *impl = impl_from_IXUserImpl6( iface );
    ULONG ref = InterlockedIncrement( &impl->ref );
    TRACE( "iface %p increasing refcount to %lu.\n", iface, ref );
    return ref;
}

static ULONG WINAPI x_user_Release( IXUserImpl6 *iface )
{
    struct x_user *impl = impl_from_IXUserImpl6( iface );
    ULONG ref = InterlockedDecrement( &impl->ref );
    TRACE( "iface %p decreasing refcount to %lu.\n", iface, ref );
    return ref;
}

static HRESULT WINAPI x_user_XUserDuplicateHandle( IXUserImpl6 *iface, XUserHandle handle, XUserHandle *duplicatedHandle )
{
    TRACE( "iface %p, handle %p, duplicatedHandle %p.\n", iface, handle, duplicatedHandle );
    if (!handle || !duplicatedHandle) return E_INVALIDARG;
    *duplicatedHandle = user_ref( handle );
    return S_OK;
}

static void WINAPI x_user_XUserCloseHandle( IXUserImpl6 *iface, XUserHandle user )
{
    TRACE( "iface %p, user %p.\n", iface, user );
    if (user) user_unref( user );
}

static INT32 WINAPI x_user_XUserCompare( IXUserImpl6 *iface, XUserHandle user1, XUserHandle user2 )
{
    TRACE( "iface %p, user1 %p, user2 %p.\n", iface, user1, user2 );
    if (user1 == user2) return 0;
    if (!user1 || !user2) return user1 ? 1 : -1;
    return user1->xuid < user2->xuid ? -1 : user1->xuid > user2->xuid ? 1 : 0;
}

static HRESULT WINAPI x_user_XUserGetMaxUsers( IXUserImpl6 *iface, UINT32 *maxUsers )
{
    TRACE( "iface %p, maxUsers %p.\n", iface, maxUsers );
    *maxUsers = 1;
    return S_OK;
}

static HRESULT WINAPI x_user_XUserAddAsync( IXUserImpl6 *iface, XUserAddOptions options, XAsyncBlock *async )
{
    XUserHandle *result;
    HRESULT hr;

    TRACE( "iface %p, options %#x, async %p.\n", iface, options, async );
    if (!async) return E_INVALIDARG;
    if (!(result = calloc( 1, sizeof(*result) ))) return E_OUTOFMEMORY;
    hr = x_async_begin( async, result, (const void *)x_user_XUserAddAsync, "XUserAddAsync", user_add_provider );
    return hr;
}

static HRESULT WINAPI x_user_XUserAddResult( IXUserImpl6 *iface, XAsyncBlock *async, XUserHandle *newUser )
{
    TRACE( "iface %p, async %p, newUser %p.\n", iface, async, newUser );
    if (!newUser) return E_INVALIDARG;
    *newUser = NULL;
    return x_async_get_result( async, (const void *)x_user_XUserAddAsync, sizeof(*newUser), newUser, NULL );
}

static HRESULT WINAPI x_user_XUserGetLocalId( IXUserImpl6 *iface, XUserHandle user, XUserLocalId *userLocalId )
{
    TRACE( "iface %p, user %p, userLocalId %p.\n", iface, user, userLocalId );
    if (!user || !userLocalId) return E_INVALIDARG;
    *userLocalId = user->local_id;
    return S_OK;
}

static HRESULT WINAPI x_user_XUserFindUserByLocalId( IXUserImpl6 *iface, XUserLocalId userLocalId, XUserHandle *handle )
{
    TRACE( "iface %p, userLocalId %s, handle %p.\n", iface, wine_dbgstr_longlong( userLocalId.value ), handle );
    if (!handle) return E_INVALIDARG;
    EnterCriticalSection( &user_cs );
    *handle = current_user && current_user->local_id.value == userLocalId.value ? user_ref( current_user ) : NULL;
    LeaveCriticalSection( &user_cs );
    return *handle ? S_OK : E_GAMEUSER_USER_NOT_FOUND;
}

static HRESULT WINAPI x_user_XUserGetId( IXUserImpl6 *iface, XUserHandle user, UINT64 *userId )
{
    TRACE( "iface %p, user %p, userId %p.\n", iface, user, userId );
    if (!user || !userId) return E_INVALIDARG;
    *userId = user->xuid;
    return S_OK;
}

static HRESULT WINAPI x_user_XUserFindUserById( IXUserImpl6 *iface, UINT64 userId, XUserHandle *handle )
{
    TRACE( "iface %p, userId %s, handle %p.\n", iface, wine_dbgstr_longlong( userId ), handle );
    if (!handle) return E_INVALIDARG;
    EnterCriticalSection( &user_cs );
    *handle = current_user && current_user->xuid == userId ? user_ref( current_user ) : NULL;
    LeaveCriticalSection( &user_cs );
    return *handle ? S_OK : E_GAMEUSER_USER_NOT_FOUND;
}

static HRESULT WINAPI x_user_XUserGetIsGuest( IXUserImpl6 *iface, XUserHandle user, BOOLEAN *isGuest )
{
    TRACE( "iface %p, user %p, isGuest %p.\n", iface, user, isGuest );
    if (!user || !isGuest) return E_INVALIDARG;
    *isGuest = FALSE;
    return S_OK;
}

static HRESULT WINAPI x_user_XUserGetState( IXUserImpl6 *iface, XUserHandle user, XUserState *state )
{
    TRACE( "iface %p, user %p, state %p.\n", iface, user, state );
    if (!user || !state) return E_INVALIDARG;
    *state = XUserState_SignedIn;
    return S_OK;
}

static HRESULT WINAPI __PADDING__( IXUserImpl6 *iface )
{
    WARN( "iface %p padding function called! It's unknown what this function does.\n", iface );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserGetGamerPictureAsync( IXUserImpl6 *iface, XUserHandle user, XUserGamerPictureSize pictureSize, XAsyncBlock *async )
{
    FIXME( "iface %p, user %p, pictureSize %d, async %p stub!\n", iface, user, pictureSize, async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserGetGamerPictureResultSize( IXUserImpl6 *iface, XAsyncBlock *async, SIZE_T *bufferSize )
{
    FIXME( "iface %p, async %p, bufferSize %p stub!\n", iface, async, bufferSize );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserGetGamerPictureResult( IXUserImpl6 *iface, XAsyncBlock *async, SIZE_T bufferSize, void *buffer, SIZE_T *bufferUsed )
{
    FIXME( "iface %p, async %p, bufferSize %Iu, buffer %p, bufferUsed %p stub!\n", iface, async, bufferSize, buffer, bufferUsed );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserGetAgeGroup( IXUserImpl6 *iface, XUserHandle user, XUserAgeGroup *ageGroup )
{
    TRACE( "iface %p, user %p, ageGroup %p.\n", iface, user, ageGroup );
    if (!user || !ageGroup) return E_INVALIDARG;
    *ageGroup = user->age_group;
    return S_OK;
}

static HRESULT WINAPI x_user_XUserCheckPrivilege( IXUserImpl6 *iface, XUserHandle user, XUserPrivilegeOptions options, XUserPrivilege privilege, BOOLEAN *hasPrivilege, XUserPrivilegeDenyReason *reason )
{
    TRACE( "iface %p, user %p, options %d, privilege %d, hasPrivilege %p, reason %p.\n", iface, user, options, privilege, hasPrivilege, reason );
    if (!hasPrivilege) return E_INVALIDARG;
    /* privileges come with the account; the services enforce them */
    *hasPrivilege = TRUE;
    if (reason) *reason = XUserPrivilegeDenyReason_None;
    return S_OK;
}

static HRESULT WINAPI x_user_XUserResolvePrivilegeWithUiAsync( IXUserImpl6 *iface, XUserHandle user, XUserPrivilegeOptions options, XUserPrivilege privilege, XAsyncBlock *async )
{
    FIXME( "iface %p, user %p, options %d, privilege %d, async %p stub!\n", iface, user, options, privilege, async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserResolvePrivilegeWithUiResult( IXUserImpl6 *iface, XAsyncBlock *async )
{
    FIXME( "iface %p, async %p stub!\n", iface, async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserGetTokenAndSignatureAsync( IXUserImpl6 *iface, XUserHandle user, XUserGetTokenAndSignatureOptions options, const char *method, const char *url, SIZE_T headerCount, const XUserGetTokenAndSignatureHttpHeader *headers, SIZE_T bodySize, const void *bodyBuffer, XAsyncBlock *async )
{
    TRACE( "iface %p, user %p, options %#x, method %s, url %s, headerCount %Iu, async %p.\n", iface, user, options, debugstr_a( method ), debugstr_a( url ), headerCount, async );
    if (!url) return E_INVALIDARG;
    return begin_token_request( user, options, strdup( url ), FALSE, (const void *)x_user_XUserGetTokenAndSignatureAsync, async );
}

static HRESULT WINAPI x_user_XUserGetTokenAndSignatureResultSize( IXUserImpl6 *iface, XAsyncBlock *async, SIZE_T *bufferSize )
{
    TRACE( "iface %p, async %p, bufferSize %p.\n", iface, async, bufferSize );
    return x_async_get_result_size( async, bufferSize );
}

static HRESULT WINAPI x_user_XUserGetTokenAndSignatureResult( IXUserImpl6 *iface, XAsyncBlock *async, SIZE_T bufferSize, void *buffer, XUserGetTokenAndSignatureData **ptrToBuffer, SIZE_T *bufferUsed )
{
    HRESULT hr;

    TRACE( "iface %p, async %p, bufferSize %Iu, buffer %p, ptrToBuffer %p, bufferUsed %p.\n", iface, async, bufferSize, buffer, ptrToBuffer, bufferUsed );
    hr = x_async_get_result( async, (const void *)x_user_XUserGetTokenAndSignatureAsync, bufferSize, buffer, bufferUsed );
    if (ptrToBuffer) *ptrToBuffer = SUCCEEDED(hr) ? buffer : NULL;
    return hr;
}

static HRESULT WINAPI x_user_XUserGetTokenAndSignatureUtf16Async( IXUserImpl6 *iface, XUserHandle user, XUserGetTokenAndSignatureOptions options, const WCHAR *method, const WCHAR *url, SIZE_T headerCount, const XUserGetTokenAndSignatureUtf16HttpHeader *headers, SIZE_T bodySize, const void *bodyBuffer, XAsyncBlock *async )
{
    TRACE( "iface %p, user %p, options %#x, method %s, url %s, headerCount %Iu, async %p.\n", iface, user, options, debugstr_w( method ), debugstr_w( url ), headerCount, async );
    if (!url) return E_INVALIDARG;
    return begin_token_request( user, options, strdupWtoUtf8( url ), TRUE, (const void *)x_user_XUserGetTokenAndSignatureUtf16Async, async );
}

static HRESULT WINAPI x_user_XUserGetTokenAndSignatureUtf16ResultSize( IXUserImpl6 *iface, XAsyncBlock *async, SIZE_T *bufferSize )
{
    TRACE( "iface %p, async %p, bufferSize %p.\n", iface, async, bufferSize );
    return x_async_get_result_size( async, bufferSize );
}

static HRESULT WINAPI x_user_XUserGetTokenAndSignatureUtf16Result( IXUserImpl6 *iface, XAsyncBlock *async, SIZE_T bufferSize, void *buffer, XUserGetTokenAndSignatureUtf16Data **ptrToBuffer, SIZE_T *bufferUsed )
{
    HRESULT hr;

    TRACE( "iface %p, async %p, bufferSize %Iu, buffer %p, ptrToBuffer %p, bufferUsed %p.\n", iface, async, bufferSize, buffer, ptrToBuffer, bufferUsed );
    hr = x_async_get_result( async, (const void *)x_user_XUserGetTokenAndSignatureUtf16Async, bufferSize, buffer, bufferUsed );
    if (ptrToBuffer) *ptrToBuffer = SUCCEEDED(hr) ? buffer : NULL;
    return hr;
}

static HRESULT WINAPI x_user_XUserResolveIssueWithUiAsync( IXUserImpl6 *iface, XUserHandle user, const char *url, XAsyncBlock *async )
{
    FIXME( "iface %p, user %p, url %s, async %p stub!\n", iface, user, debugstr_a( url ), async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserResolveIssueWithUiResult( IXUserImpl6 *iface, XAsyncBlock *async )
{
    FIXME( "iface %p, async %p stub!\n", iface, async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserResolveIssueWithUiUtf16Async( IXUserImpl6 *iface, XUserHandle user, const WCHAR *url, XAsyncBlock *async )
{
    FIXME( "iface %p, user %p, url %s, async %p stub!\n", iface, user, debugstr_w( url ), async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserResolveIssueWithUiUtf16Result( IXUserImpl6 *iface, XAsyncBlock *async )
{
    FIXME( "iface %p, async %p stub!\n", iface, async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserRegisterForChangeEvent( IXUserImpl6 *iface, XTaskQueueHandle queue, void *context, XUserChangeEventCallback *callback, XTaskQueueRegistrationToken *token )
{
    static LONG next_token;

    TRACE( "iface %p, queue %p, context %p, callback %p, token %p.\n", iface, queue, context, callback, token );
    if (!callback || !token) return E_INVALIDARG;
    /* the user never changes while the game runs */
    token->token = InterlockedIncrement( &next_token );
    return S_OK;
}

static BOOLEAN WINAPI x_user_XUserUnregisterForChangeEvent( IXUserImpl6 *iface, XTaskQueueRegistrationToken token, BOOLEAN wait )
{
    TRACE( "iface %p, token %s, wait %d.\n", iface, wine_dbgstr_longlong( token.token ), wait );
    return TRUE;
}

static HRESULT WINAPI x_user_XUserGetSignOutDeferral( IXUserImpl6 *iface, XUserSignOutDeferralHandle *deferral )
{
    TRACE( "iface %p, deferral %p.\n", iface, deferral );
    *deferral = NULL;
    return E_GAMEUSER_DEFERRAL_NOT_AVAILABLE;
}

static void WINAPI x_user_XUserCloseSignOutDeferralHandle( IXUserImpl6 *iface, XUserSignOutDeferralHandle deferral )
{
    TRACE( "iface %p, deferral %p.\n", iface, deferral );
}

static HRESULT WINAPI x_user_XUserAddByIdWithUiAsync( IXUserImpl6 *iface, UINT64 userId, XAsyncBlock *async )
{
    FIXME( "iface %p, userId %llu, async %p stub!\n", iface, userId, async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserAddByIdWithUiResult( IXUserImpl6 *iface, XAsyncBlock *async, XUserHandle *newUser )
{
    FIXME( "iface %p, async %p, newUser %p stub!\n", iface, async, newUser );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserGetMsaTokenSilentlyAsync( IXUserImpl6 *iface, XUserHandle user, XUserGetMsaTokenSilentlyOptions options, const char *scope, XAsyncBlock *async )
{
    FIXME( "iface %p, user %p, options %u, scope %s, async %p stub!\n", iface, user, options, debugstr_a( scope ), async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserGetMsaTokenSilentlyResult( IXUserImpl6 *iface, XAsyncBlock *async, SIZE_T resultTokenSize, char *resultToken, SIZE_T *resultTokenUsed )
{
    FIXME( "iface %p, async %p, resultTokenSize %Iu, resultToken %p, resultTokenUsed %p stub!\n", iface, async, resultTokenSize, resultToken, resultTokenUsed );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserGetMsaTokenSilentlyResultSize( IXUserImpl6 *iface, XAsyncBlock *async, SIZE_T *tokenSize )
{
    FIXME( "iface %p, async %p, tokenSize %p stub!\n", iface, async, tokenSize );
    return E_NOTIMPL;
}

static BOOLEAN WINAPI x_user_XUserIsStoreUser( IXUserImpl6 *iface, XUserHandle user )
{
    TRACE( "iface %p, user %p.\n", iface, user );
    return TRUE;
}

static HRESULT WINAPI x_user_XUserPlatformRemoteConnectSetEventHandlers( IXUserImpl6 *iface, XTaskQueueHandle queue, XUserPlatformRemoteConnectEventHandlers *handlers )
{
    FIXME( "iface %p, queue %p, handlers %p stub!\n", iface, queue, handlers );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserPlatformRemoteConnectCancelPrompt( IXUserImpl6 *iface, XUserPlatformOperation operation )
{
    FIXME( "iface %p, operation %p stub!\n", iface, operation );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserPlatformSpopPromptSetEventHandlers( IXUserImpl6 *iface, XTaskQueueHandle queue, XUserPlatformSpopPromptEventHandler *handler, void *context )
{
    FIXME( "iface %p, queue %p, handler %p, context %p stub!\n", iface, queue, handler, context );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserPlatformSpopPromptComplete( IXUserImpl6 *iface, XUserPlatformOperation operation, XUserPlatformOperationResult result )
{
    FIXME( "iface %p, operation %p, result %d stub!\n", iface, operation, result );
    return E_NOTIMPL;
}

static BOOLEAN WINAPI x_user_XUserIsSignOutPresent( IXUserImpl6 *iface )
{
    TRACE( "iface %p.\n", iface );
    return FALSE;
}

static HRESULT WINAPI x_user_XUserSignOutAsync( IXUserImpl6 *iface, XUserHandle user, XAsyncBlock *async )
{
    FIXME( "iface %p, user %p, async %p stub!\n", iface, user, async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_XUserSignOutResult( IXUserImpl6 *iface, XAsyncBlock *async )
{
    FIXME( "iface %p, async %p stub!\n", iface, async );
    return E_NOTIMPL;
}

static const struct IXUserImpl6Vtbl x_user_vtbl =
{
    x_user_QueryInterface,
    x_user_AddRef,
    x_user_Release,
    /* IXUserImpl methods */
    x_user_XUserDuplicateHandle,
    x_user_XUserCloseHandle,
    x_user_XUserCompare,
    x_user_XUserGetMaxUsers,
    x_user_XUserAddAsync,
    x_user_XUserAddResult,
    x_user_XUserGetLocalId,
    x_user_XUserFindUserByLocalId,
    x_user_XUserGetId,
    x_user_XUserFindUserById,
    x_user_XUserGetIsGuest,
    x_user_XUserGetState,
    __PADDING__,
    x_user_XUserGetGamerPictureAsync,
    x_user_XUserGetGamerPictureResultSize,
    x_user_XUserGetGamerPictureResult,
    x_user_XUserGetAgeGroup,
    x_user_XUserCheckPrivilege,
    x_user_XUserResolvePrivilegeWithUiAsync,
    x_user_XUserResolvePrivilegeWithUiResult,
    x_user_XUserGetTokenAndSignatureAsync,
    x_user_XUserGetTokenAndSignatureResultSize,
    x_user_XUserGetTokenAndSignatureResult,
    x_user_XUserGetTokenAndSignatureUtf16Async,
    x_user_XUserGetTokenAndSignatureUtf16ResultSize,
    x_user_XUserGetTokenAndSignatureUtf16Result,
    x_user_XUserResolveIssueWithUiAsync,
    x_user_XUserResolveIssueWithUiResult,
    x_user_XUserResolveIssueWithUiUtf16Async,
    x_user_XUserResolveIssueWithUiUtf16Result,
    x_user_XUserRegisterForChangeEvent,
    x_user_XUserUnregisterForChangeEvent,
    x_user_XUserGetSignOutDeferral,
    x_user_XUserCloseSignOutDeferralHandle,
    /* IXUserImpl2 methods */
    x_user_XUserAddByIdWithUiAsync,
    x_user_XUserAddByIdWithUiResult,
    /* IXUserImpl3 methods */
    x_user_XUserGetMsaTokenSilentlyAsync,
    x_user_XUserGetMsaTokenSilentlyResult,
    x_user_XUserGetMsaTokenSilentlyResultSize,
    /* IXUserImpl4 methods */
    x_user_XUserIsStoreUser,
    /* IXUserImpl5 methods */
    x_user_XUserPlatformRemoteConnectSetEventHandlers,
    x_user_XUserPlatformRemoteConnectCancelPrompt,
    x_user_XUserPlatformSpopPromptSetEventHandlers,
    x_user_XUserPlatformSpopPromptComplete,
    /* IXUserImpl6 methods */
    x_user_XUserIsSignOutPresent,
    x_user_XUserSignOutAsync,
    x_user_XUserSignOutResult,
};

static inline struct x_user *impl_from_IXUserGamertagImpl( IXUserGamertagImpl *iface )
{
    return CONTAINING_RECORD( iface, struct x_user, IXUserGamertagImpl_iface );
}

static HRESULT WINAPI x_user_gamertag_QueryInterface( IXUserGamertagImpl *iface, REFIID riid, void **out )
{
    struct x_user *impl = impl_from_IXUserGamertagImpl( iface );
    return IXUserImpl6_QueryInterface( &impl->IXUserImpl6_iface, riid, out );
}

static ULONG WINAPI x_user_gamertag_AddRef( IXUserGamertagImpl *iface )
{
    struct x_user *impl = impl_from_IXUserGamertagImpl( iface );
    return IXUserImpl6_AddRef( &impl->IXUserImpl6_iface );
}

static ULONG WINAPI x_user_gamertag_Release( IXUserGamertagImpl *iface )
{
    struct x_user *impl = impl_from_IXUserGamertagImpl( iface );
    return IXUserImpl6_Release( &impl->IXUserImpl6_iface );
}

static HRESULT WINAPI x_user_gamertag_XUserGetGamertag( IXUserGamertagImpl *iface, XUserHandle user, XUserGamertagComponent gamertagComponent, SIZE_T gamertagSize, char *gamertag, SIZE_T *gamertagUsed )
{
    const char *value;
    SIZE_T len;

    TRACE( "iface %p, user %p, gamertagComponent %d, gamertagSize %Iu, gamertag %p, gamertagUsed %p.\n", iface, user, gamertagComponent, gamertagSize, gamertag, gamertagUsed );
    if (!user || !gamertag) return E_INVALIDARG;
    value = gamertagComponent == XUserGamertagComponent_ModernSuffix ? "" : user->gamertag;
    len = strlen( value ) + 1;
    if (gamertagSize < len) return E_NOT_SUFFICIENT_BUFFER;
    memcpy( gamertag, value, len );
    if (gamertagUsed) *gamertagUsed = len;
    return S_OK;
}

static const struct IXUserGamertagImplVtbl x_user_gamertag_vtbl =
{
    x_user_gamertag_QueryInterface,
    x_user_gamertag_AddRef,
    x_user_gamertag_Release,
    /* IXUserGamertag methods */
    x_user_gamertag_XUserGetGamertag,
};

static inline struct x_user *impl_from_IXUserDeviceImpl2( IXUserDeviceImpl2 *iface )
{
    return CONTAINING_RECORD( iface, struct x_user, IXUserDeviceImpl2_iface );
}

static HRESULT WINAPI x_user_device_QueryInterface( IXUserDeviceImpl2 *iface, REFIID iid, void **out )
{
    struct x_user *impl = impl_from_IXUserDeviceImpl2( iface );

    TRACE( "iface %p, iid %s, out %p.\n", iface, debugstr_guid( iid ), out );

    if (IsEqualGUID( iid, &IID_IUnknown          ) ||
        IsEqualGUID( iid, &IID_IXUserDeviceImpl  ) ||
        IsEqualGUID( iid, &IID_IXUserDeviceImpl2 ))
    {
        IXUserDeviceImpl2_AddRef( *out = &impl->IXUserDeviceImpl2_iface );
        return S_OK;
    }

    FIXME( "%s not implemented, returning E_NOINTERFACE.\n", debugstr_guid( iid ) );
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI x_user_device_AddRef( IXUserDeviceImpl2 *iface )
{
    struct x_user *impl = impl_from_IXUserDeviceImpl2( iface );
    return IXUserImpl6_AddRef( &impl->IXUserImpl6_iface );
}

static ULONG WINAPI x_user_device_Release( IXUserDeviceImpl2 *iface )
{
    struct x_user *impl = impl_from_IXUserDeviceImpl2( iface );
    return IXUserImpl6_Release( &impl->IXUserImpl6_iface );
}

static LONG next_device_assoc_token;

static HRESULT WINAPI x_user_device_XUserFindForDevice( IXUserDeviceImpl2 *iface, const APP_LOCAL_DEVICE_ID *deviceId, XUserHandle *handle )
{
    TRACE( "iface %p, deviceId %p, handle %p.\n", iface, deviceId, handle );
    if (!deviceId || !handle) return E_INVALIDARG;

    EnterCriticalSection( &user_cs );
    if (current_user)
    {
        *handle = user_ref( current_user );
        LeaveCriticalSection( &user_cs );
        return S_OK;
    }
    LeaveCriticalSection( &user_cs );

    *handle = NULL;
    return E_GAMEUSER_USER_NOT_FOUND;
}

static HRESULT WINAPI x_user_device_XUserRegisterForDeviceAssociationChanged( IXUserDeviceImpl2 *iface, XTaskQueueHandle queue, void *context, XUserDeviceAssociationChangedCallback *callback, XTaskQueueRegistrationToken *token )
{
    TRACE( "iface %p, queue %p, context %p, callback %p, token %p.\n", iface, queue, context, callback, token );
    if (!callback || !token) return E_INVALIDARG;
    token->token = InterlockedIncrement( &next_device_assoc_token );
    return S_OK;
}

static BOOLEAN WINAPI x_user_device_XUserUnregisterForDeviceAssociationChanged( IXUserDeviceImpl2 *iface, XTaskQueueRegistrationToken token, BOOLEAN wait )
{
    TRACE( "iface %p, token %s, wait %d.\n", iface, wine_dbgstr_longlong( token.token ), wait );
    return TRUE;
}

static HRESULT WINAPI x_user_device_XUserGetDefaultAudioEndpointUtf16( IXUserDeviceImpl2 *iface, XUserLocalId user, XUserDefaultAudioEndpointKind defaultAudioEndpointKind, SIZE_T endpointIdUtf16Count, WCHAR *endpointIdUtf16, SIZE_T *endpointIdUtf16Used )
{
    FIXME( "iface %p, user %p, defaultAudioEndpointKind %d, endpointIdUtf16Count %Iu, endpointIdUtf16 %p, endpointIdUtf16Used %p stub!\n", iface, &user, defaultAudioEndpointKind, endpointIdUtf16Count, endpointIdUtf16, endpointIdUtf16Used );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_device_XUserRegisterForDefaultAudioEndpointUtf16Changed( IXUserDeviceImpl2 *iface, XTaskQueueHandle queue, void *context, XUserDefaultAudioEndpointUtf16ChangedCallback *callback, XTaskQueueRegistrationToken *token )
{
    FIXME( "iface %p, queue %p, context %p, callback %p, token %p stub!\n", iface, queue, context, callback, token );
    return E_NOTIMPL;
}

static BOOLEAN WINAPI x_user_device_XUserUnregisterForDefaultAudioEndpointUtf16Changed( IXUserDeviceImpl2 *iface, XTaskQueueRegistrationToken token, BOOLEAN wait )
{
    FIXME( "iface %p, token %p, wait %d stub!\n", iface, &token, wait );
    return FALSE;
}

static HRESULT WINAPI x_user_device_XUserFindControllerForUserWithUiAsync( IXUserDeviceImpl2 *iface, XUserHandle user, XAsyncBlock *async )
{
    FIXME( "iface %p, user %p, async %p stub!\n", iface, user, async );
    return E_NOTIMPL;
}

static HRESULT WINAPI x_user_device_XUserFindControllerForUserWithUiResult( IXUserDeviceImpl2 *iface, XAsyncBlock *async, APP_LOCAL_DEVICE_ID *deviceId )
{
    FIXME( "iface %p, async %p, deviceId %p stub!\n", iface, async, deviceId );
    return E_NOTIMPL;
}

static const struct IXUserDeviceImpl2Vtbl x_user_device_vtbl =
{
    x_user_device_QueryInterface,
    x_user_device_AddRef,
    x_user_device_Release,
    /* IXUserDeviceImpl/IXUserDeviceImpl2 methods */
    x_user_device_XUserFindForDevice,
    x_user_device_XUserRegisterForDeviceAssociationChanged,
    x_user_device_XUserUnregisterForDeviceAssociationChanged,
    x_user_device_XUserGetDefaultAudioEndpointUtf16,
    x_user_device_XUserRegisterForDefaultAudioEndpointUtf16Changed,
    x_user_device_XUserUnregisterForDefaultAudioEndpointUtf16Changed,
    x_user_device_XUserFindControllerForUserWithUiAsync,
    x_user_device_XUserFindControllerForUserWithUiResult,
};

static struct x_user x_user =
{
    {&x_user_vtbl},
    {&x_user_gamertag_vtbl},
    {&x_user_device_vtbl},
    0,
};

IXUserImpl *x_user_impl = (IXUserImpl *)&x_user.IXUserImpl6_iface;
IXUserDeviceImpl *x_user_device_impl = (IXUserDeviceImpl *)&x_user.IXUserDeviceImpl2_iface;
