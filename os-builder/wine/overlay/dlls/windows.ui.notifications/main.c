/*
 * FavorOS WinRT Windows.UI.Notifications implementation
 * Forwards WinRT ToastNotificationManager::Show() notifications directly to
 * FavorOS's native notification daemon (`/usr/bin/favor-ctl notify`).
 *
 * This library is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 */

#include <stdarg.h>
#include <string.h>

#define COBJMACROS
#define WIDL_using_Windows_Foundation
#define WIDL_using_Windows_Foundation_Collections
#define WIDL_using_Windows_Data_Xml_Dom
#define WIDL_using_Windows_UI_Notifications

#include "windef.h"
#include "winbase.h"
#include "winternl.h"
#include "winstring.h"
#include "initguid.h"
#include "roapi.h"
#include "activation.h"
#include "windows.data.xml.dom.h"
#include "windows.ui.notifications.h"
#include "wine/debug.h"

WINE_DEFAULT_DEBUG_CHANNEL(toast);

static const WCHAR *toast_template_xml( ToastTemplateType type )
{
    switch (type)
    {
    case ToastTemplateType_ToastImageAndText01:
    case ToastTemplateType_ToastText01:
        return L"<toast><visual><binding template=\"ToastText01\"><text id=\"1\"></text></binding></visual></toast>";
    case ToastTemplateType_ToastImageAndText02:
    case ToastTemplateType_ToastText02:
    case ToastTemplateType_ToastImageAndText03:
    case ToastTemplateType_ToastText03:
        return L"<toast><visual><binding template=\"ToastText02\"><text id=\"1\"></text><text id=\"2\"></text></binding></visual></toast>";
    default:
        return L"<toast><visual><binding template=\"ToastText04\"><text id=\"1\"></text><text id=\"2\"></text><text id=\"3\"></text></binding></visual></toast>";
    }
}

/* Decode minimal XML entities in-place into UTF-8 output buffer. */
static size_t append_xml_decoded_utf8( char *dst, size_t cap, size_t len, const WCHAR *src, size_t wlen )
{
    WCHAR decoded[512];
    size_t d = 0, i = 0;
    int n;

    while (i < wlen && d + 1 < ARRAY_SIZE(decoded))
    {
        if (src[i] == '&')
        {
            if (i + 5 <= wlen && !wcsncmp( src + i, L"&amp;", 5 ))       { decoded[d++] = '&';  i += 5; continue; }
            if (i + 4 <= wlen && !wcsncmp( src + i, L"&lt;", 4 ))        { decoded[d++] = '<';  i += 4; continue; }
            if (i + 4 <= wlen && !wcsncmp( src + i, L"&gt;", 4 ))        { decoded[d++] = '>';  i += 4; continue; }
            if (i + 6 <= wlen && !wcsncmp( src + i, L"&quot;", 6 ))      { decoded[d++] = '"';  i += 6; continue; }
            if (i + 6 <= wlen && !wcsncmp( src + i, L"&apos;", 6 ))      { decoded[d++] = '\''; i += 6; continue; }
        }
        decoded[d++] = src[i++];
    }
    if (!d || len + 1 >= cap) return len;
    n = WideCharToMultiByte( CP_UTF8, 0, decoded, (int)d, dst + len, (int)(cap - len - 1), NULL, NULL );
    if (n > 0) len += (size_t)n;
    dst[len] = 0;
    return len;
}

/* Extracts <text ...>...</text> elements from Toast XML into title + body UTF-8 buffers. */
static void extract_toast_text( const WCHAR *xml, const WCHAR *fallback_app,
                                char *title, size_t title_cap, char *body, size_t body_cap )
{
    const WCHAR *p = xml;
    size_t tlen = 0, blen = 0;
    int field = 0;

    title[0] = 0;
    body[0] = 0;

    while (p && *p)
    {
        const WCHAR *tag = wcsstr( p, L"<text" );
        const WCHAR *gt, *end;
        if (!tag) break;
        if (tag[5] != '>' && tag[5] != ' ' && tag[5] != '\t' && tag[5] != '/')
        {
            p = tag + 5;
            continue;
        }
        gt = wcschr( tag, '>' );
        if (!gt) break;
        if (gt > tag && gt[-1] == '/')
        {
            p = gt + 1;
            continue;
        }
        end = wcsstr( gt + 1, L"</text>" );
        if (!end) break;
        if (end > gt + 1)
        {
            if (field == 0)
            {
                tlen = append_xml_decoded_utf8( title, title_cap, tlen, gt + 1, (size_t)(end - (gt + 1)) );
            }
            else
            {
                if (blen > 0 && blen + 2 < body_cap)
                {
                    body[blen++] = '\n';
                    body[blen] = 0;
                }
                blen = append_xml_decoded_utf8( body, body_cap, blen, gt + 1, (size_t)(end - (gt + 1)) );
            }
            field++;
        }
        p = end + 7;
    }

    if (!title[0])
    {
        const WCHAR *app = (fallback_app && fallback_app[0]) ? fallback_app : L"Windows";
        WideCharToMultiByte( CP_UTF8, 0, app, -1, title, (int)title_cap, NULL, NULL );
    }
    if (!body[0] && title[0])
    {
        /* Single-line toast: use app name as title and text as body when app name is known. */
        if (fallback_app && fallback_app[0])
        {
            lstrcpynA( body, title, (int)body_cap );
            WideCharToMultiByte( CP_UTF8, 0, fallback_app, -1, title, (int)title_cap, NULL, NULL );
        }
    }
}

/* ==================== ToastNotification ==================== */

struct toast_notification
{
    IToastNotification IToastNotification_iface;
    LONG ref;
    IXmlDocument *content;
    IReference_DateTime *expiration;
};

static inline struct toast_notification *impl_from_IToastNotification( IToastNotification *iface )
{
    return CONTAINING_RECORD( iface, struct toast_notification, IToastNotification_iface );
}

static HRESULT WINAPI toast_QueryInterface( IToastNotification *iface, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IToastNotification ))
    {
        *out = iface;
        IToastNotification_AddRef( iface );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI toast_AddRef( IToastNotification *iface )
{
    struct toast_notification *impl = impl_from_IToastNotification( iface );
    return InterlockedIncrement( &impl->ref );
}

static ULONG WINAPI toast_Release( IToastNotification *iface )
{
    struct toast_notification *impl = impl_from_IToastNotification( iface );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        if (impl->content) IXmlDocument_Release( impl->content );
        if (impl->expiration) IReference_DateTime_Release( impl->expiration );
        free( impl );
    }
    return ref;
}

static HRESULT WINAPI toast_GetIids( IToastNotification *iface, ULONG *count, IID **iids )
{
    *count = 0;
    *iids = NULL;
    return S_OK;
}

static HRESULT WINAPI toast_GetRuntimeClassName( IToastNotification *iface, HSTRING *name )
{
    return WindowsCreateString( RuntimeClass_Windows_UI_Notifications_ToastNotification,
                                ARRAY_SIZE(RuntimeClass_Windows_UI_Notifications_ToastNotification) - 1, name );
}

static HRESULT WINAPI toast_GetTrustLevel( IToastNotification *iface, TrustLevel *level )
{
    *level = BaseTrust;
    return S_OK;
}

static HRESULT WINAPI toast_get_Content( IToastNotification *iface, IXmlDocument **value )
{
    struct toast_notification *impl = impl_from_IToastNotification( iface );
    *value = impl->content;
    if (impl->content) IXmlDocument_AddRef( impl->content );
    return S_OK;
}

static HRESULT WINAPI toast_put_ExpirationTime( IToastNotification *iface, IReference_DateTime *value )
{
    struct toast_notification *impl = impl_from_IToastNotification( iface );
    if (impl->expiration) IReference_DateTime_Release( impl->expiration );
    impl->expiration = value;
    if (value) IReference_DateTime_AddRef( value );
    return S_OK;
}

static HRESULT WINAPI toast_get_ExpirationTime( IToastNotification *iface, IReference_DateTime **value )
{
    struct toast_notification *impl = impl_from_IToastNotification( iface );
    *value = impl->expiration;
    if (impl->expiration) IReference_DateTime_AddRef( impl->expiration );
    return S_OK;
}

static HRESULT WINAPI toast_add_Dismissed( IToastNotification *iface,
    ITypedEventHandler_ToastNotification_ToastDismissedEventArgs *handler, EventRegistrationToken *token )
{
    if (token) token->value = 1;
    return S_OK;
}

static HRESULT WINAPI toast_remove_Dismissed( IToastNotification *iface, EventRegistrationToken token )
{
    return S_OK;
}

static HRESULT WINAPI toast_add_Activated( IToastNotification *iface,
    ITypedEventHandler_ToastNotification_IInspectable *handler, EventRegistrationToken *token )
{
    if (token) token->value = 2;
    return S_OK;
}

static HRESULT WINAPI toast_remove_Activated( IToastNotification *iface, EventRegistrationToken token )
{
    return S_OK;
}

static HRESULT WINAPI toast_add_Failed( IToastNotification *iface,
    ITypedEventHandler_ToastNotification_ToastFailedEventArgs *handler, EventRegistrationToken *token )
{
    if (token) token->value = 3;
    return S_OK;
}

static HRESULT WINAPI toast_remove_Failed( IToastNotification *iface, EventRegistrationToken token )
{
    return S_OK;
}

static const IToastNotificationVtbl toast_vtbl =
{
    toast_QueryInterface,
    toast_AddRef,
    toast_Release,
    toast_GetIids,
    toast_GetRuntimeClassName,
    toast_GetTrustLevel,
    toast_get_Content,
    toast_put_ExpirationTime,
    toast_get_ExpirationTime,
    toast_add_Dismissed,
    toast_remove_Dismissed,
    toast_add_Activated,
    toast_remove_Activated,
    toast_add_Failed,
    toast_remove_Failed,
};

/* ==================== ToastNotifier ==================== */

struct toast_notifier
{
    IToastNotifier IToastNotifier_iface;
    LONG ref;
    WCHAR app_id[256];
};

static inline struct toast_notifier *impl_from_IToastNotifier( IToastNotifier *iface )
{
    return CONTAINING_RECORD( iface, struct toast_notifier, IToastNotifier_iface );
}

static HRESULT WINAPI notifier_QueryInterface( IToastNotifier *iface, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IToastNotifier ))
    {
        *out = iface;
        IToastNotifier_AddRef( iface );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI notifier_AddRef( IToastNotifier *iface )
{
    struct toast_notifier *impl = impl_from_IToastNotifier( iface );
    return InterlockedIncrement( &impl->ref );
}

static ULONG WINAPI notifier_Release( IToastNotifier *iface )
{
    struct toast_notifier *impl = impl_from_IToastNotifier( iface );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref) free( impl );
    return ref;
}

static HRESULT WINAPI notifier_GetIids( IToastNotifier *iface, ULONG *count, IID **iids )
{
    *count = 0;
    *iids = NULL;
    return S_OK;
}

static HRESULT WINAPI notifier_GetRuntimeClassName( IToastNotifier *iface, HSTRING *name )
{
    return WindowsCreateString( RuntimeClass_Windows_UI_Notifications_ToastNotifier,
                                ARRAY_SIZE(RuntimeClass_Windows_UI_Notifications_ToastNotifier) - 1, name );
}

static HRESULT WINAPI notifier_GetTrustLevel( IToastNotifier *iface, TrustLevel *level )
{
    *level = BaseTrust;
    return S_OK;
}

static HRESULT WINAPI notifier_Show( IToastNotifier *iface, IToastNotification *notification )
{
    struct toast_notifier *impl = impl_from_IToastNotifier( iface );
    IXmlDocument *doc = NULL;
    IXmlNodeSerializer *ser = NULL;
    HSTRING hxml = NULL;
    char title[256], body[1024];
    char *argv[5];

    if (!notification) return E_INVALIDARG;

    if (SUCCEEDED(IToastNotification_get_Content( notification, &doc )) && doc)
    {
        if (SUCCEEDED(IXmlDocument_QueryInterface( doc, &IID_IXmlNodeSerializer, (void **)&ser )) && ser)
        {
            if (FAILED(IXmlNodeSerializer_GetXml( ser, &hxml )) || !hxml)
                IXmlNodeSerializer_get_InnerText( ser, &hxml );
            IXmlNodeSerializer_Release( ser );
        }
        IXmlDocument_Release( doc );
    }

    if (hxml)
    {
        const WCHAR *wxml = WindowsGetStringRawBuffer( hxml, NULL );
        extract_toast_text( wxml, impl->app_id, title, sizeof(title), body, sizeof(body) );
        WindowsDeleteString( hxml );
    }
    else
    {
        const WCHAR *app = impl->app_id[0] ? impl->app_id : L"Windows";
        WideCharToMultiByte( CP_UTF8, 0, app, -1, title, sizeof(title), NULL, NULL );
        body[0] = 0;
    }

    if (title[0] || body[0])
    {
        argv[0] = (char *)"/usr/bin/favor-ctl";
        argv[1] = (char *)"notify";
        argv[2] = title;
        argv[3] = body[0] ? body : title;
        argv[4] = NULL;
        TRACE( "forwarding WinRT toast: title=%s body=%s\n", debugstr_a(argv[2]), debugstr_a(argv[3]) );
        __wine_unix_spawnvp( argv, FALSE );
    }
    return S_OK;
}

static HRESULT WINAPI notifier_Hide( IToastNotifier *iface, IToastNotification *notification )
{
    return S_OK;
}

static HRESULT WINAPI notifier_get_Setting( IToastNotifier *iface, NotificationSetting *value )
{
    if (!value) return E_INVALIDARG;
    *value = NotificationSetting_Enabled;
    return S_OK;
}

static HRESULT WINAPI notifier_AddToSchedule( IToastNotifier *iface, IScheduledToastNotification *toast )
{
    return S_OK;
}

static HRESULT WINAPI notifier_RemoveFromSchedule( IToastNotifier *iface, IScheduledToastNotification *toast )
{
    return S_OK;
}

static HRESULT WINAPI notifier_GetScheduledToastNotifications( IToastNotifier *iface,
    IVectorView_ScheduledToastNotification **result )
{
    if (result) *result = NULL;
    return E_NOTIMPL;
}

static const IToastNotifierVtbl notifier_vtbl =
{
    notifier_QueryInterface,
    notifier_AddRef,
    notifier_Release,
    notifier_GetIids,
    notifier_GetRuntimeClassName,
    notifier_GetTrustLevel,
    notifier_Show,
    notifier_Hide,
    notifier_get_Setting,
    notifier_AddToSchedule,
    notifier_RemoveFromSchedule,
    notifier_GetScheduledToastNotifications,
};

/* ==================== ToastNotificationManager Statics ==================== */

struct manager_statics
{
    IActivationFactory IActivationFactory_iface;
    IToastNotificationManagerStatics IToastNotificationManagerStatics_iface;
    LONG ref;
};

static inline struct manager_statics *impl_from_mgr_factory( IActivationFactory *iface )
{
    return CONTAINING_RECORD( iface, struct manager_statics, IActivationFactory_iface );
}

static inline struct manager_statics *impl_from_mgr_statics( IToastNotificationManagerStatics *iface )
{
    return CONTAINING_RECORD( iface, struct manager_statics, IToastNotificationManagerStatics_iface );
}

static HRESULT WINAPI mgr_factory_QueryInterface( IActivationFactory *iface, REFIID iid, void **out )
{
    struct manager_statics *impl = impl_from_mgr_factory( iface );
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IActivationFactory ))
    {
        *out = &impl->IActivationFactory_iface;
        IInspectable_AddRef( *out );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IToastNotificationManagerStatics ))
    {
        *out = &impl->IToastNotificationManagerStatics_iface;
        IInspectable_AddRef( *out );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI mgr_factory_AddRef( IActivationFactory *iface ) { return 2; }
static ULONG WINAPI mgr_factory_Release( IActivationFactory *iface ) { return 1; }
static HRESULT WINAPI mgr_factory_GetIids( IActivationFactory *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI mgr_factory_GetRuntimeClassName( IActivationFactory *iface, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI mgr_factory_GetTrustLevel( IActivationFactory *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI mgr_factory_ActivateInstance( IActivationFactory *iface, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }

static const IActivationFactoryVtbl mgr_factory_vtbl =
{
    mgr_factory_QueryInterface,
    mgr_factory_AddRef,
    mgr_factory_Release,
    mgr_factory_GetIids,
    mgr_factory_GetRuntimeClassName,
    mgr_factory_GetTrustLevel,
    mgr_factory_ActivateInstance,
};

static HRESULT WINAPI mgr_QueryInterface( IToastNotificationManagerStatics *iface, REFIID iid, void **out )
{
    struct manager_statics *impl = impl_from_mgr_statics( iface );
    return mgr_factory_QueryInterface( &impl->IActivationFactory_iface, iid, out );
}
static ULONG WINAPI mgr_AddRef( IToastNotificationManagerStatics *iface ) { return 2; }
static ULONG WINAPI mgr_Release( IToastNotificationManagerStatics *iface ) { return 1; }
static HRESULT WINAPI mgr_GetIids( IToastNotificationManagerStatics *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI mgr_GetRuntimeClassName( IToastNotificationManagerStatics *iface, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI mgr_GetTrustLevel( IToastNotificationManagerStatics *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT create_notifier_common( const WCHAR *app_id, IToastNotifier **result )
{
    struct toast_notifier *impl;
    if (!result) return E_INVALIDARG;
    if (!(impl = calloc( 1, sizeof(*impl) ))) return E_OUTOFMEMORY;
    impl->IToastNotifier_iface.lpVtbl = &notifier_vtbl;
    impl->ref = 1;
    if (app_id && app_id[0])
        lstrcpynW( impl->app_id, app_id, ARRAY_SIZE(impl->app_id) );
    *result = &impl->IToastNotifier_iface;
    return S_OK;
}

static HRESULT WINAPI mgr_CreateToastNotifier( IToastNotificationManagerStatics *iface, IToastNotifier **result )
{
    return create_notifier_common( NULL, result );
}

static HRESULT WINAPI mgr_CreateToastNotifierWithId( IToastNotificationManagerStatics *iface,
    HSTRING application_id, IToastNotifier **result )
{
    const WCHAR *id = application_id ? WindowsGetStringRawBuffer( application_id, NULL ) : NULL;
    return create_notifier_common( id, result );
}

static HRESULT WINAPI mgr_GetTemplateContent( IToastNotificationManagerStatics *iface,
    ToastTemplateType type, IXmlDocument **result )
{
    HSTRING cls = NULL, hxml = NULL;
    IInspectable *inst = NULL;
    IXmlDocumentIO *doc_io = NULL;
    const WCHAR *tpl = toast_template_xml( type );
    HRESULT hr;

    if (!result) return E_INVALIDARG;
    *result = NULL;

    hr = WindowsCreateString( RuntimeClass_Windows_Data_Xml_Dom_XmlDocument,
                              ARRAY_SIZE(RuntimeClass_Windows_Data_Xml_Dom_XmlDocument) - 1, &cls );
    if (FAILED(hr)) return hr;
    hr = RoActivateInstance( cls, &inst );
    WindowsDeleteString( cls );
    if (FAILED(hr)) return hr;

    hr = IInspectable_QueryInterface( inst, &IID_IXmlDocument, (void **)result );
    if (SUCCEEDED(hr) && SUCCEEDED(IInspectable_QueryInterface( inst, &IID_IXmlDocumentIO, (void **)&doc_io )))
    {
        if (SUCCEEDED(WindowsCreateString( tpl, (UINT32)wcslen(tpl), &hxml )))
        {
            IXmlDocumentIO_LoadXml( doc_io, hxml );
            WindowsDeleteString( hxml );
        }
        IXmlDocumentIO_Release( doc_io );
    }
    IInspectable_Release( inst );
    return hr;
}

static const IToastNotificationManagerStaticsVtbl mgr_statics_vtbl =
{
    mgr_QueryInterface,
    mgr_AddRef,
    mgr_Release,
    mgr_GetIids,
    mgr_GetRuntimeClassName,
    mgr_GetTrustLevel,
    mgr_CreateToastNotifier,
    mgr_CreateToastNotifierWithId,
    mgr_GetTemplateContent,
};

static struct manager_statics manager_statics =
{
    { &mgr_factory_vtbl },
    { &mgr_statics_vtbl },
    1,
};

/* ==================== ToastNotification Factory ==================== */

struct toast_factory
{
    IActivationFactory IActivationFactory_iface;
    IToastNotificationFactory IToastNotificationFactory_iface;
    LONG ref;
};

static inline struct toast_factory *impl_from_tf_factory( IActivationFactory *iface )
{
    return CONTAINING_RECORD( iface, struct toast_factory, IActivationFactory_iface );
}

static inline struct toast_factory *impl_from_tf_iface( IToastNotificationFactory *iface )
{
    return CONTAINING_RECORD( iface, struct toast_factory, IToastNotificationFactory_iface );
}

static HRESULT WINAPI tf_QueryInterface( IActivationFactory *iface, REFIID iid, void **out )
{
    struct toast_factory *impl = impl_from_tf_factory( iface );
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IActivationFactory ))
    {
        *out = &impl->IActivationFactory_iface;
        IInspectable_AddRef( *out );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IToastNotificationFactory ))
    {
        *out = &impl->IToastNotificationFactory_iface;
        IInspectable_AddRef( *out );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI tf_AddRef( IActivationFactory *iface ) { return 2; }
static ULONG WINAPI tf_Release( IActivationFactory *iface ) { return 1; }
static HRESULT WINAPI tf_GetIids( IActivationFactory *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI tf_GetRuntimeClassName( IActivationFactory *iface, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI tf_GetTrustLevel( IActivationFactory *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }
static HRESULT WINAPI tf_ActivateInstance( IActivationFactory *iface, IInspectable **o ) { *o = NULL; return E_NOTIMPL; }

static const IActivationFactoryVtbl tf_activation_vtbl =
{
    tf_QueryInterface,
    tf_AddRef,
    tf_Release,
    tf_GetIids,
    tf_GetRuntimeClassName,
    tf_GetTrustLevel,
    tf_ActivateInstance,
};

static HRESULT WINAPI tnf_QueryInterface( IToastNotificationFactory *iface, REFIID iid, void **out )
{
    struct toast_factory *impl = impl_from_tf_iface( iface );
    return tf_QueryInterface( &impl->IActivationFactory_iface, iid, out );
}
static ULONG WINAPI tnf_AddRef( IToastNotificationFactory *iface ) { return 2; }
static ULONG WINAPI tnf_Release( IToastNotificationFactory *iface ) { return 1; }
static HRESULT WINAPI tnf_GetIids( IToastNotificationFactory *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI tnf_GetRuntimeClassName( IToastNotificationFactory *iface, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI tnf_GetTrustLevel( IToastNotificationFactory *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT WINAPI tnf_CreateToastNotification( IToastNotificationFactory *iface,
    IXmlDocument *content, IToastNotification **value )
{
    struct toast_notification *impl;
    if (!content || !value) return E_INVALIDARG;
    if (!(impl = calloc( 1, sizeof(*impl) ))) return E_OUTOFMEMORY;
    impl->IToastNotification_iface.lpVtbl = &toast_vtbl;
    impl->ref = 1;
    impl->content = content;
    IXmlDocument_AddRef( content );
    *value = &impl->IToastNotification_iface;
    return S_OK;
}

static const IToastNotificationFactoryVtbl tnf_vtbl =
{
    tnf_QueryInterface,
    tnf_AddRef,
    tnf_Release,
    tnf_GetIids,
    tnf_GetRuntimeClassName,
    tnf_GetTrustLevel,
    tnf_CreateToastNotification,
};

static struct toast_factory toast_factory =
{
    { &tf_activation_vtbl },
    { &tnf_vtbl },
    1,
};

HRESULT WINAPI DllGetClassObject( REFCLSID clsid, REFIID riid, void **out )
{
    *out = NULL;
    return CLASS_E_CLASSNOTAVAILABLE;
}

HRESULT WINAPI DllGetActivationFactory( HSTRING classid, IActivationFactory **factory )
{
    const WCHAR *buf = WindowsGetStringRawBuffer( classid, NULL );

    TRACE( "class %s, factory %p.\n", debugstr_hstring(classid), factory );

    if (!wcscmp( buf, RuntimeClass_Windows_UI_Notifications_ToastNotificationManager ))
    {
        *factory = &manager_statics.IActivationFactory_iface;
        IActivationFactory_AddRef( *factory );
        return S_OK;
    }
    if (!wcscmp( buf, RuntimeClass_Windows_UI_Notifications_ToastNotification ))
    {
        *factory = &toast_factory.IActivationFactory_iface;
        IActivationFactory_AddRef( *factory );
        return S_OK;
    }
    *factory = NULL;
    return CLASS_E_CLASSNOTAVAILABLE;
}

HRESULT WINAPI DllCanUnloadNow( void )
{
    return S_FALSE;
}
