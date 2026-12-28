/*
 * FavorOS WinRT Windows.Data.Xml.Dom.XmlDocument implementation
 * Supports LoadXml, GetXml, get/put_InnerText for Toast notifications and WinRT apps.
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
#define WIDL_using_Windows_Storage
#define WIDL_using_Windows_Data_Xml_Dom

#include "windef.h"
#include "winbase.h"
#include "winstring.h"
#include "initguid.h"
#include "activation.h"
#include "windows.data.xml.dom.h"
#include "wine/debug.h"

WINE_DEFAULT_DEBUG_CHANNEL(xmldom);

struct xml_document
{
    IXmlDocument IXmlDocument_iface;
    IXmlDocumentIO IXmlDocumentIO_iface;
    IXmlNodeSerializer IXmlNodeSerializer_iface;
    LONG ref;
    HSTRING xml;
};

static inline struct xml_document *impl_from_IXmlDocument( IXmlDocument *iface )
{
    return CONTAINING_RECORD( iface, struct xml_document, IXmlDocument_iface );
}

static inline struct xml_document *impl_from_IXmlDocumentIO( IXmlDocumentIO *iface )
{
    return CONTAINING_RECORD( iface, struct xml_document, IXmlDocumentIO_iface );
}

static inline struct xml_document *impl_from_IXmlNodeSerializer( IXmlNodeSerializer *iface )
{
    return CONTAINING_RECORD( iface, struct xml_document, IXmlNodeSerializer_iface );
}

static HRESULT WINAPI doc_QueryInterface( IXmlDocument *iface, REFIID iid, void **out )
{
    struct xml_document *impl = impl_from_IXmlDocument( iface );
    if (IsEqualGUID( iid, &IID_IUnknown ) ||
        IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) ||
        IsEqualGUID( iid, &IID_IXmlDocument ))
    {
        *out = &impl->IXmlDocument_iface;
        IXmlDocument_AddRef( iface );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IXmlDocumentIO ))
    {
        *out = &impl->IXmlDocumentIO_iface;
        IXmlDocument_AddRef( iface );
        return S_OK;
    }
    if (IsEqualGUID( iid, &IID_IXmlNodeSerializer ))
    {
        *out = &impl->IXmlNodeSerializer_iface;
        IXmlDocument_AddRef( iface );
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI doc_AddRef( IXmlDocument *iface )
{
    struct xml_document *impl = impl_from_IXmlDocument( iface );
    return InterlockedIncrement( &impl->ref );
}

static ULONG WINAPI doc_Release( IXmlDocument *iface )
{
    struct xml_document *impl = impl_from_IXmlDocument( iface );
    ULONG ref = InterlockedDecrement( &impl->ref );
    if (!ref)
    {
        if (impl->xml) WindowsDeleteString( impl->xml );
        free( impl );
    }
    return ref;
}

static HRESULT WINAPI doc_GetIids( IXmlDocument *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI doc_GetRuntimeClassName( IXmlDocument *iface, HSTRING *n )
{
    return WindowsCreateString( RuntimeClass_Windows_Data_Xml_Dom_XmlDocument,
                                ARRAY_SIZE(RuntimeClass_Windows_Data_Xml_Dom_XmlDocument) - 1, n );
}
static HRESULT WINAPI doc_GetTrustLevel( IXmlDocument *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT WINAPI doc_get_Doctype( IXmlDocument *iface, IXmlDocumentType **v ) { *v = NULL; return S_OK; }
static HRESULT WINAPI doc_get_Implementation( IXmlDocument *iface, IXmlDomImplementation **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_get_DocumentElement( IXmlDocument *iface, IXmlElement **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_CreateElement( IXmlDocument *iface, HSTRING t, IXmlElement **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_CreateDocumentFragment( IXmlDocument *iface, IXmlDocumentFragment **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_CreateTextNode( IXmlDocument *iface, HSTRING d, IXmlText **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_CreateComment( IXmlDocument *iface, HSTRING d, IXmlComment **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_CreateProcessingInstruction( IXmlDocument *iface, HSTRING t, HSTRING d, IXmlProcessingInstruction **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_CreateAttribute( IXmlDocument *iface, HSTRING n, IXmlAttribute **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_CreateEntityReference( IXmlDocument *iface, HSTRING n, IXmlEntityReference **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_GetElementsByTagName( IXmlDocument *iface, HSTRING t, IXmlNodeList **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_CreateCDataSection( IXmlDocument *iface, HSTRING d, IXmlCDataSection **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_get_DocumentUri( IXmlDocument *iface, HSTRING *v ) { *v = NULL; return S_OK; }
static HRESULT WINAPI doc_CreateAttributeNS( IXmlDocument *iface, IInspectable *ns, HSTRING qn, IXmlAttribute **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_CreateElementNS( IXmlDocument *iface, IInspectable *ns, HSTRING qn, IXmlElement **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_GetElementById( IXmlDocument *iface, HSTRING id, IXmlElement **v ) { *v = NULL; return E_NOTIMPL; }
static HRESULT WINAPI doc_ImportNode( IXmlDocument *iface, IXmlNode *n, boolean deep, IXmlNode **v ) { *v = NULL; return E_NOTIMPL; }

static const IXmlDocumentVtbl doc_vtbl =
{
    doc_QueryInterface,
    doc_AddRef,
    doc_Release,
    doc_GetIids,
    doc_GetRuntimeClassName,
    doc_GetTrustLevel,
    doc_get_Doctype,
    doc_get_Implementation,
    doc_get_DocumentElement,
    doc_CreateElement,
    doc_CreateDocumentFragment,
    doc_CreateTextNode,
    doc_CreateComment,
    doc_CreateProcessingInstruction,
    doc_CreateAttribute,
    doc_CreateEntityReference,
    doc_GetElementsByTagName,
    doc_CreateCDataSection,
    doc_get_DocumentUri,
    doc_CreateAttributeNS,
    doc_CreateElementNS,
    doc_GetElementById,
    doc_ImportNode,
};

/* IXmlDocumentIO */
static HRESULT WINAPI io_QueryInterface( IXmlDocumentIO *iface, REFIID iid, void **out )
{
    return doc_QueryInterface( &impl_from_IXmlDocumentIO( iface )->IXmlDocument_iface, iid, out );
}
static ULONG WINAPI io_AddRef( IXmlDocumentIO *iface )
{
    return doc_AddRef( &impl_from_IXmlDocumentIO( iface )->IXmlDocument_iface );
}
static ULONG WINAPI io_Release( IXmlDocumentIO *iface )
{
    return doc_Release( &impl_from_IXmlDocumentIO( iface )->IXmlDocument_iface );
}
static HRESULT WINAPI io_GetIids( IXmlDocumentIO *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI io_GetRuntimeClassName( IXmlDocumentIO *iface, HSTRING *n )
{
    return doc_GetRuntimeClassName( &impl_from_IXmlDocumentIO( iface )->IXmlDocument_iface, n );
}
static HRESULT WINAPI io_GetTrustLevel( IXmlDocumentIO *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT WINAPI io_LoadXml( IXmlDocumentIO *iface, HSTRING xml )
{
    struct xml_document *impl = impl_from_IXmlDocumentIO( iface );
    HSTRING copy = NULL;
    if (xml)
    {
        HRESULT hr = WindowsDuplicateString( xml, &copy );
        if (FAILED(hr)) return hr;
    }
    if (impl->xml) WindowsDeleteString( impl->xml );
    impl->xml = copy;
    return S_OK;
}

static HRESULT WINAPI io_LoadXmlWithSettings( IXmlDocumentIO *iface, HSTRING xml, IXmlLoadSettings *settings )
{
    return io_LoadXml( iface, xml );
}

static HRESULT WINAPI io_SaveToFileAsync( IXmlDocumentIO *iface, IStorageFile *file, IAsyncAction **async_info )
{
    if (async_info) *async_info = NULL;
    return E_NOTIMPL;
}

static const IXmlDocumentIOVtbl io_vtbl =
{
    io_QueryInterface,
    io_AddRef,
    io_Release,
    io_GetIids,
    io_GetRuntimeClassName,
    io_GetTrustLevel,
    io_LoadXml,
    io_LoadXmlWithSettings,
    io_SaveToFileAsync,
};

/* IXmlNodeSerializer */
static HRESULT WINAPI ser_QueryInterface( IXmlNodeSerializer *iface, REFIID iid, void **out )
{
    return doc_QueryInterface( &impl_from_IXmlNodeSerializer( iface )->IXmlDocument_iface, iid, out );
}
static ULONG WINAPI ser_AddRef( IXmlNodeSerializer *iface )
{
    return doc_AddRef( &impl_from_IXmlNodeSerializer( iface )->IXmlDocument_iface );
}
static ULONG WINAPI ser_Release( IXmlNodeSerializer *iface )
{
    return doc_Release( &impl_from_IXmlNodeSerializer( iface )->IXmlDocument_iface );
}
static HRESULT WINAPI ser_GetIids( IXmlNodeSerializer *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI ser_GetRuntimeClassName( IXmlNodeSerializer *iface, HSTRING *n )
{
    return doc_GetRuntimeClassName( &impl_from_IXmlNodeSerializer( iface )->IXmlDocument_iface, n );
}
static HRESULT WINAPI ser_GetTrustLevel( IXmlNodeSerializer *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT WINAPI ser_GetXml( IXmlNodeSerializer *iface, HSTRING *outer_xml )
{
    struct xml_document *impl = impl_from_IXmlNodeSerializer( iface );
    if (!outer_xml) return E_INVALIDARG;
    if (!impl->xml)
    {
        *outer_xml = NULL;
        return S_OK;
    }
    return WindowsDuplicateString( impl->xml, outer_xml );
}

static HRESULT WINAPI ser_get_InnerText( IXmlNodeSerializer *iface, HSTRING *value )
{
    return ser_GetXml( iface, value );
}

static HRESULT WINAPI ser_put_InnerText( IXmlNodeSerializer *iface, HSTRING value )
{
    return io_LoadXml( &impl_from_IXmlNodeSerializer( iface )->IXmlDocumentIO_iface, value );
}

static const IXmlNodeSerializerVtbl ser_vtbl =
{
    ser_QueryInterface,
    ser_AddRef,
    ser_Release,
    ser_GetIids,
    ser_GetRuntimeClassName,
    ser_GetTrustLevel,
    ser_GetXml,
    ser_get_InnerText,
    ser_put_InnerText,
};

/* Activation Factory */
static HRESULT WINAPI factory_QueryInterface( IActivationFactory *iface, REFIID iid, void **out )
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
static ULONG WINAPI factory_AddRef( IActivationFactory *iface ) { return 2; }
static ULONG WINAPI factory_Release( IActivationFactory *iface ) { return 1; }
static HRESULT WINAPI factory_GetIids( IActivationFactory *iface, ULONG *c, IID **i ) { *c = 0; *i = NULL; return S_OK; }
static HRESULT WINAPI factory_GetRuntimeClassName( IActivationFactory *iface, HSTRING *n ) { *n = NULL; return S_OK; }
static HRESULT WINAPI factory_GetTrustLevel( IActivationFactory *iface, TrustLevel *l ) { *l = BaseTrust; return S_OK; }

static HRESULT WINAPI factory_ActivateInstance( IActivationFactory *iface, IInspectable **out )
{
    struct xml_document *impl;
    if (!out) return E_INVALIDARG;
    if (!(impl = calloc( 1, sizeof(*impl) ))) return E_OUTOFMEMORY;
    impl->IXmlDocument_iface.lpVtbl = &doc_vtbl;
    impl->IXmlDocumentIO_iface.lpVtbl = &io_vtbl;
    impl->IXmlNodeSerializer_iface.lpVtbl = &ser_vtbl;
    impl->ref = 1;
    *out = (IInspectable *)&impl->IXmlDocument_iface;
    return S_OK;
}

static const IActivationFactoryVtbl factory_vtbl =
{
    factory_QueryInterface,
    factory_AddRef,
    factory_Release,
    factory_GetIids,
    factory_GetRuntimeClassName,
    factory_GetTrustLevel,
    factory_ActivateInstance,
};

static IActivationFactory xml_doc_factory = { &factory_vtbl };

HRESULT WINAPI DllGetClassObject( REFCLSID clsid, REFIID riid, void **out )
{
    *out = NULL;
    return CLASS_E_CLASSNOTAVAILABLE;
}

HRESULT WINAPI DllGetActivationFactory( HSTRING classid, IActivationFactory **factory )
{
    const WCHAR *buf = WindowsGetStringRawBuffer( classid, NULL );
    TRACE( "%s, %p\n", debugstr_w(buf), factory );
    if (!wcscmp( buf, RuntimeClass_Windows_Data_Xml_Dom_XmlDocument ))
    {
        *factory = &xml_doc_factory;
        return S_OK;
    }
    *factory = NULL;
    return CLASS_E_CLASSNOTAVAILABLE;
}

HRESULT WINAPI DllCanUnloadNow( void )
{
    return S_FALSE;
}
