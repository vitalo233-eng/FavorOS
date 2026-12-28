/*
 * FavorOS clean-room webauthn.dll implementation (Windows 11 WebAuthn v7 ABI).
 *
 * This library is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 */

#include <stdarg.h>
#include <stdlib.h>

#include "windef.h"
#include "winbase.h"
#include "winerror.h"
#include "objbase.h"
#include "webauthn.h"
#include "wine/debug.h"

WINE_DEFAULT_DEBUG_CHANNEL(webauthn);

static GUID last_cancelled_id;
static BOOL has_cancelled_id;

DWORD WINAPI WebAuthNGetApiVersionNumber( void )
{
    return WEBAUTHN_API_CURRENT_VERSION;
}

HRESULT WINAPI WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable( BOOL *available )
{
    if (!available) return E_INVALIDARG;
    *available = FALSE;
    return S_OK;
}

HRESULT WINAPI WebAuthNGetCancellationId( GUID *cancellation_id )
{
    if (!cancellation_id) return E_INVALIDARG;
    return CoCreateGuid( cancellation_id );
}

HRESULT WINAPI WebAuthNCancelCurrentOperation( const GUID *cancellation_id )
{
    if (!cancellation_id) return E_INVALIDARG;
    last_cancelled_id = *cancellation_id;
    has_cancelled_id = TRUE;
    return S_OK;
}

HRESULT WINAPI WebAuthNAuthenticatorMakeCredential(
    HWND hwnd,
    PCWEBAUTHN_RP_ENTITY_INFORMATION rp,
    PCWEBAUTHN_USER_ENTITY_INFORMATION user,
    PCWEBAUTHN_COSE_CREDENTIAL_PARAMETERS params,
    PCWEBAUTHN_CLIENT_DATA client_data,
    PCWEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS options,
    PWEBAUTHN_CREDENTIAL_ATTESTATION *attestation )
{
    TRACE( "(%p, %p, %p, %p, %p, %p, %p)\n", hwnd, rp, user, params, client_data, options, attestation );

    if (!rp || !user || !params || !client_data || !attestation)
        return E_INVALIDARG;
    *attestation = NULL;

    if (options && options->pCancellationId && has_cancelled_id &&
        IsEqualGUID( options->pCancellationId, &last_cancelled_id ))
        return HRESULT_FROM_WIN32( ERROR_CANCELLED );

    return NTE_DEVICE_NOT_FOUND;
}

HRESULT WINAPI WebAuthNAuthenticatorGetAssertion(
    HWND hwnd,
    PCWSTR rp_id,
    PCWEBAUTHN_CLIENT_DATA client_data,
    PCWEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS options,
    PWEBAUTHN_ASSERTION *assertion )
{
    TRACE( "(%p, %s, %p, %p, %p)\n", hwnd, debugstr_w(rp_id), client_data, options, assertion );

    if (!rp_id || !client_data || !assertion)
        return E_INVALIDARG;
    *assertion = NULL;

    if (options && options->pCancellationId && has_cancelled_id &&
        IsEqualGUID( options->pCancellationId, &last_cancelled_id ))
        return HRESULT_FROM_WIN32( ERROR_CANCELLED );

    return NTE_DEVICE_NOT_FOUND;
}

void WINAPI WebAuthNFreeCredentialAttestation( PWEBAUTHN_CREDENTIAL_ATTESTATION attestation )
{
    if (!attestation) return;
    free( attestation->pbAuthenticatorData );
    free( attestation->pbAttestation );
    free( attestation->pbAttestationObject );
    free( attestation->pbCredentialId );
    free( attestation );
}

void WINAPI WebAuthNFreeAssertion( PWEBAUTHN_ASSERTION assertion )
{
    if (!assertion) return;
    free( assertion->pbAuthenticatorData );
    free( assertion->pbSignature );
    free( assertion->Credential.pbId );
    free( assertion->pbUserId );
    free( assertion );
}

HRESULT WINAPI WebAuthNGetPlatformCredentialList(
    PCWEBAUTHN_GET_CREDENTIALS_OPTIONS options,
    PWEBAUTHN_CREDENTIAL_DETAILS_LIST *list )
{
    PWEBAUTHN_CREDENTIAL_DETAILS_LIST out;
    if (!list) return E_INVALIDARG;
    if (!(out = calloc( 1, sizeof(*out) ))) return E_OUTOFMEMORY;
    *list = out;
    return S_OK;
}

void WINAPI WebAuthNFreePlatformCredentialList( PWEBAUTHN_CREDENTIAL_DETAILS_LIST list )
{
    if (!list) return;
    free( list->ppCredentialDetails );
    free( list );
}

PCWSTR WINAPI WebAuthNGetErrorName( HRESULT hr )
{
    if (hr == HRESULT_FROM_WIN32(ERROR_CANCELLED)) return L"NotAllowedError";
    switch (hr)
    {
    case S_OK:                                 return L"Success";
    case E_INVALIDARG:                         return L"InvalidStateError";
    case NTE_EXISTS:                           return L"InvalidStateError";
    case NTE_NOT_FOUND:
    case NTE_DEVICE_NOT_FOUND:                 return L"NotAllowedError";
    case NTE_NOT_SUPPORTED:                    return L"NotSupportedError";
    case NTE_TOKEN_KEYSET_STORAGE_FULL:        return L"ConstraintError";
    default:                                   return L"UnknownError";
    }
}

HRESULT WINAPI WebAuthNGetW3CExceptionDOMError( HRESULT hr )
{
    return hr;
}
