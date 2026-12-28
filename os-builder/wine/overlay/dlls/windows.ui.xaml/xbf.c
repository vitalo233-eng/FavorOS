/* Loads pages of Windows.UI.Xaml applications: compiled XAML, XBF version 1
 *
 * The file format is the one read by XamlBinaryFormatReader.cpp of microsoft/microsoft-ui-xaml (MIT license).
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

#include <math.h>
#include "xamlobj.h"
#include "xbfnames.h"

WINE_DEFAULT_DEBUG_CHANNEL(xaml);

/* Windows.UI.Xaml.Markup */
LOCAL_GUID( IID_metadata_provider, 0xb3765d69, 0x68a5, 0x4b32, 0x88, 0x61, 0xfd, 0xb9, 0x0c, 0x1f, 0x58, 0x36 );
LOCAL_GUID( IID_component_connector, 0xf6790987, 0xe6e5, 0x47f2, 0x92, 0xc6, 0xec, 0xcc, 0xe4, 0xba, 0x15, 0x9a );

#include "pshpack4.h"
struct xbf_header { char magic[4]; UINT32 metadata_size, node_size, major, minor; UINT64 strings, assemblies, namespaces, types, properties, xmlns; };
#include "poppack.h"
struct xbf_namespace { UINT32 assembly, name; };
struct xbf_type { UINT32 flags, ns, name; };
struct xbf_property { UINT32 flags, type, name; };

struct xbf
{
    const BYTE *data, *pos, *end;
    const WCHAR **strings;
    UINT *lengths;
    UINT string_count, namespace_count, type_count, property_count;
    const struct xbf_namespace *namespaces;
    const struct xbf_type *types;
    const struct xbf_property *properties;
    IInspectable *root;
    UINT version;
};

enum { NODE_START_OBJECT = 1, NODE_END_OBJECT, NODE_START_PROPERTY, NODE_END_PROPERTY, NODE_TEXT, NODE_VALUE,
       NODE_NAMESPACE, NODE_END_ATTRIBUTES, NODE_END, NODE_LINE, NODE_LINE_ABSOLUTE };
enum { VALUE_FALSE = 1, VALUE_TRUE, VALUE_FLOAT, VALUE_INT, VALUE_STRING, VALUE_KEYTIME, VALUE_THICKNESS,
       VALUE_LENGTH, VALUE_GRIDLENGTH, VALUE_COLOR, VALUE_DURATION };

struct value { UINT kind; float f[4]; INT32 i; WCHAR *str; };

static BOOL xbf_read( struct xbf *xbf, void *data, UINT size )
{
    if (xbf->end - xbf->pos < size) return FALSE;
    memcpy( data, xbf->pos, size );
    xbf->pos += size;
    return TRUE;
}

static WCHAR *copy_string( const void *str, UINT len )
{
    WCHAR *ret = malloc( (len + 1) * sizeof(WCHAR) );
    if (ret) { memcpy( ret, str, len * sizeof(WCHAR) ); ret[len] = 0; }
    return ret;
}

static WCHAR *xbf_string( struct xbf *xbf, UINT id )
{
    return copy_string( id < xbf->string_count ? xbf->strings[id] : L"", id < xbf->string_count ? xbf->lengths[id] : 0 );
}

static const void *xbf_table( struct xbf *xbf, UINT64 offset, UINT item, UINT *count )
{
    const BYTE *base = xbf->data + FIELD_OFFSET( struct xbf_header, major );
    UINT64 size = xbf->end - base;
    *count = 0;
    if (offset > size || size - offset < 4) return NULL;
    memcpy( count, base + offset, 4 );
    if (*count > (size - offset - 4) / item) { *count = 0; return NULL; }
    return base + offset + 4;
}

static BOOL xbf_open( struct xbf *xbf, const BYTE *data, UINT size )
{
    struct xbf_header header;
    const BYTE *p;
    UINT i;

    if (size < sizeof(header)) return FALSE;
    memcpy( &header, data, sizeof(header) );
    if (memcmp( header.magic, "XBF", 4 )) return FALSE;
    if (header.major != 1 && header.major != 2) { FIXME( "XBF version %u.%u\n", header.major, header.minor ); return FALSE; }
    xbf->version = header.major;
    xbf->data = data;
    xbf->end = data + size;
    if (!(p = xbf_table( xbf, header.strings, 4, &xbf->string_count ))) return FALSE;
    xbf->strings = calloc( xbf->string_count, sizeof(*xbf->strings) );
    xbf->lengths = calloc( xbf->string_count, sizeof(*xbf->lengths) );
    if (!xbf->strings || !xbf->lengths) return FALSE;
    for (i = 0; i < xbf->string_count; i++)
    {
        if (xbf->end - p < 4) return FALSE;
        memcpy( &xbf->lengths[i], p, 4 );
        if ((xbf->end - p - 4) / sizeof(WCHAR) < xbf->lengths[i]) return FALSE;
        xbf->strings[i] = (const WCHAR *)(p + 4);
        p += 4 + xbf->lengths[i] * sizeof(WCHAR);
        if (header.major == 2 && header.minor >= 1)     /* terminated, without counting it */
        {
            if (xbf->end - p < sizeof(WCHAR)) return FALSE;
            p += sizeof(WCHAR);
        }
    }
    xbf->namespaces = xbf_table( xbf, header.namespaces, sizeof(*xbf->namespaces), &xbf->namespace_count );
    xbf->types = xbf_table( xbf, header.types, sizeof(*xbf->types), &xbf->type_count );
    xbf->properties = xbf_table( xbf, header.properties, sizeof(*xbf->properties), &xbf->property_count );
    if (!xbf->namespaces || !xbf->types || !xbf->properties) return FALSE;
    if (FIELD_OFFSET( struct xbf_header, major ) + (UINT64)header.metadata_size + header.node_size > size) return FALSE;
    xbf->pos = data + FIELD_OFFSET( struct xbf_header, major ) + header.metadata_size;
    xbf->end = xbf->pos + header.node_size;
    return TRUE;
}

/* ---- objects */

static IInspectable *activate_custom( const WCHAR *name )
{
    IUnknown *provider = NULL, *type = NULL;
    IInspectable *ret = NULL;
    HSTRING str = NULL;

    if (!xaml_application() || FAILED(IInspectable_QueryInterface( xaml_application(), &IID_metadata_provider, (void **)&provider ))) return NULL;
    WindowsCreateString( name, wcslen( name ), &str );
    /* IXamlMetadataProvider::GetXamlType( name ), IXamlType::ActivateInstance() */
    ((HRESULT (WINAPI *)( void *, HSTRING, void * ))(*(void ***)provider)[7])( provider, str, &type );
    if (type)
    {
        ((HRESULT (WINAPI *)( void *, void * ))(*(void ***)type)[18])( type, &ret );
        IUnknown_Release( type );
    }
    WindowsDeleteString( str );
    IUnknown_Release( provider );
    return ret;
}

static IInspectable *create_object( struct xbf *xbf, UINT id )
{
    const struct xaml_class *cls;
    struct xaml_object *obj;
    WCHAR full[256], *ns, *name;

    if (id >= xbf->type_count || xbf->types[id].ns >= xbf->namespace_count) return NULL;
    ns = xbf_string( xbf, xbf->namespaces[xbf->types[id].ns].name );
    name = xbf_string( xbf, xbf->types[id].name );
    swprintf( full, ARRAY_SIZE(full), L"%s.%s", ns, name );
    free( ns );
    free( name );
    TRACE( "%s\n", debugstr_w(full) );
    if ((cls = xaml_find_class( full ))) return (obj = xaml_new( cls )) ? (IInspectable *)&obj->inner : NULL;
    return activate_custom( full );
}

static IInspectable *create_uri( const WCHAR *text )
{
    static const WCHAR name[] = L"Windows.Foundation.Uri";
    IUriRuntimeClassFactory *factory;
    IUriRuntimeClass *uri = NULL;
    WCHAR full[1024];
    HSTRING str;

    if (wcsstr( text, L":/" )) lstrcpynW( full, text, ARRAY_SIZE(full) );
    else swprintf( full, ARRAY_SIZE(full), L"ms-appx:///%s", text + (*text == '/') );
    WindowsCreateString( name, ARRAY_SIZE(name) - 1, &str );
    if (SUCCEEDED(RoGetActivationFactory( str, &IID_IUriRuntimeClassFactory, (void **)&factory )))
    {
        WindowsDeleteString( str );
        WindowsCreateString( full, wcslen( full ), &str );
        IUriRuntimeClassFactory_CreateUri( factory, str, &uri );
        IUriRuntimeClassFactory_Release( factory );
    }
    WindowsDeleteString( str );
    return (IInspectable *)uri;
}

/* an object written as text: <Image Source="..."> */
static void set_object_text( struct xaml_object *obj, UINT id, const struct xaml_type *type, const WCHAR *text )
{
    struct xaml_object *value = NULL;
    void *ptr = NULL;

    if (!wcscmp( type->name, L"Windows.UI.Xaml.Media.ImageSource" ) && (value = xaml_new( &xaml_class_BitmapImage )))
    {
        IInspectable *uri = create_uri( text );
        if (uri) { xaml_set( value, PROP_UriSource, &uri ); IInspectable_Release( uri ); }
    }
    else if (!wcscmp( type->name, L"Windows.UI.Xaml.Media.Brush" ) && (value = xaml_new( &xaml_class_SolidColorBrush )))
    {
        struct xt_Color color = { 255, 0, 0, 0 };
        unsigned int argb;
        if (!wcsicmp( text, L"White" )) color.R = color.G = color.B = 255;
        else if (!wcsicmp( text, L"Transparent" )) color.A = 0;
        else if (*text == '#' && swscanf( text + 1, L"%x", &argb ) == 1)
        {
            if (wcslen( text ) <= 7) argb |= 0xff000000;
            color.A = argb >> 24; color.R = argb >> 16; color.G = argb >> 8; color.B = argb;
        }
        else if (wcsicmp( text, L"Black" )) FIXME( "color %s\n", debugstr_w(text) );
        xaml_set( value, PROP_Color, &color );
    }
    else if (!wcscmp( type->name, L"Windows.Foundation.Uri" )) ptr = create_uri( text );
    else if (!wcscmp( type->name, L"object" ))
    {
        static const struct xaml_type string = { XT_STRING, sizeof(HSTRING), L"string" };
        HSTRING str;
        WindowsCreateString( text, wcslen( text ), &str );
        xaml_box( &string, &str, (IInspectable **)&ptr );
        WindowsDeleteString( str );
    }
    else FIXME( "%s from %s\n", debugstr_w(type->name), debugstr_w(text) );

    if (value)
    {
        IInspectable_QueryInterface( (IInspectable *)&value->inner, &type->iid, &ptr );
        IInspectable_Release( (IInspectable *)&value->inner );
    }
    if (!ptr) return;
    xaml_put_property( &obj->inner, id, type, &ptr );
    IUnknown_Release( (IUnknown *)ptr );
}

static BOOL enum_value( const WCHAR *names, const WCHAR *text, INT32 *value )
{
    UINT len = wcslen( text );
    const WCHAR *p;
    for (p = names; p && *p; p = wcschr( p, ';' ) + 1)
        if (!wcsnicmp( p, text, len ) && p[len] == '=') { *value = wcstol( p + len + 1, NULL, 10 ); return TRUE; }
    return FALSE;
}

static void set_property( struct xaml_object *obj, UINT id, const struct xaml_type *type, const struct value *value )
{
    const WCHAR *text = value->str;
    BYTE raw[40] = {0};
    float f[4];
    double d;
    UINT i;

    if (text && type->kind != XT_STRING && type->kind != XT_OBJECT && type->kind != XT_ENUM)
    {
        const WCHAR *p = text;
        memset( f, 0, sizeof(f) );
        for (i = 0; i < 4 && *p; i++)
        {
            WCHAR *next;
            f[i] = !wcsnicmp( p, L"auto", 4 ) ? NAN : wcstod( p, &next );
            if (!(p = wcspbrk( p, L", " ))) break;
            p += wcsspn( p, L", " );
        }
    }
    else memcpy( f, value->f, sizeof(f) );
    d = value->kind == VALUE_INT ? value->i : f[0];

    switch (type->kind)
    {
    case XT_BOOL:   *(boolean *)raw = text ? !wcsicmp( text, L"true" ) : value->kind == VALUE_TRUE; break;
    case XT_INT32:
    case XT_UINT32: *(INT32 *)raw = d; break;
    case XT_FLOAT:  *(float *)raw = d; break;
    case XT_DOUBLE: *(double *)raw = d; break;
    case XT_ENUM:
        if (!text) *(INT32 *)raw = d;
        else if (!enum_value( type->enum_names, text, (INT32 *)raw )) { FIXME( "%s: %s\n", debugstr_w(type->name), debugstr_w(text) ); return; }
        break;
    case XT_STRING:
        if (!text) return;
        WindowsCreateString( text, wcslen( text ), (HSTRING *)raw );
        break;
    case XT_OBJECT:
        if (text) set_object_text( obj, id, type, text );
        return;
    case XT_STRUCT:
        if (!wcscmp( type->name, L"Windows.UI.Xaml.Thickness" ))
        {
            struct xt_Thickness *t = (struct xt_Thickness *)raw;
            t->Left = f[0]; t->Top = f[1]; t->Right = f[2]; t->Bottom = f[3];
        }
        else if (!wcscmp( type->name, L"Windows.Foundation.Point" )) memcpy( raw, f, 2 * sizeof(float) );
        else if (!wcscmp( type->name, L"Windows.UI.Color" ))
        {
            struct xt_Color *c = (struct xt_Color *)raw;
            c->A = value->i >> 24; c->R = value->i >> 16; c->G = value->i >> 8; c->B = value->i;
        }
        else { FIXME( "%s\n", debugstr_w(type->name) ); return; }
        break;
    default: return;
    }
    xaml_put_property( &obj->inner, id, type, raw );
    if (type->kind == XT_STRING) WindowsDeleteString( *(HSTRING *)raw );
}

static BOOL read_value( struct xbf *xbf, BYTE node, struct value *value )
{
    UINT32 id[2], len;
    BYTE kind;

    memset( value, 0, sizeof(*value) );
    if (node == NODE_TEXT)
    {
        if (!xbf_read( xbf, id, sizeof(id) )) return FALSE;
        value->kind = VALUE_STRING;
        return !!(value->str = xbf_string( xbf, id[0] ));
    }
    if (!xbf_read( xbf, &kind, 1 )) return FALSE;
    switch ((value->kind = kind))
    {
    case VALUE_FALSE: case VALUE_TRUE: return TRUE;
    case VALUE_FLOAT: case VALUE_KEYTIME: case VALUE_LENGTH: case VALUE_DURATION: return xbf_read( xbf, value->f, 4 );
    case VALUE_INT: case VALUE_COLOR: return xbf_read( xbf, &value->i, 4 );
    case VALUE_THICKNESS: return xbf_read( xbf, value->f, 16 );
    case VALUE_GRIDLENGTH: return xbf_read( xbf, &value->i, 4 ) && xbf_read( xbf, value->f, 4 );
    case VALUE_STRING:
        if (!xbf_read( xbf, &len, 4 ) || len > (xbf->end - xbf->pos) / sizeof(WCHAR)) return FALSE;
        value->str = copy_string( xbf->pos, len );
        xbf->pos += len * sizeof(WCHAR);
        return !!value->str;
    }
    FIXME( "value kind %u\n", kind );
    return FALSE;
}

static void connect_object( struct xbf *xbf, INT32 id, IInspectable *object )
{
    IUnknown *connector;
    HRESULT hr;
    if (FAILED(IInspectable_QueryInterface( xbf->root, &IID_component_connector, (void **)&connector ))) return;
    hr = ((HRESULT (WINAPI *)( void *, INT32, void * ))(*(void ***)connector)[6])( connector, id, object );
    TRACE( "id %ld: %#lx\n", (long)id, hr );
    IUnknown_Release( connector );
}

/* Reads the content of an object up to its end */
static BOOL load_object( struct xbf *xbf, IInspectable *object, UINT depth )
{
    struct xaml_object *obj = xaml_from_iface( object ), *child_obj;
    const struct xaml_prop *prop = NULL;
    const struct xaml_class *cls;
    struct value value;
    UINT32 node_id[2], len;
    UINT id = 0;
    BYTE node;
    WCHAR *name;
    IInspectable *child;

    if (depth > 200) return FALSE;
    while (xbf_read( xbf, &node, 1 ))
    {
        switch (node)
        {
        case NODE_NAMESPACE:
            if (!xbf_read( xbf, node_id, 8 ) || !xbf_read( xbf, &len, 4 ) || len > (xbf->end - xbf->pos) / sizeof(WCHAR)) return FALSE;
            xbf->pos += len * sizeof(WCHAR);
            break;
        case NODE_LINE:
            if (xbf->end - xbf->pos < 4) return FALSE;
            xbf->pos += 4;
            break;
        case NODE_LINE_ABSOLUTE:
            if (xbf->end - xbf->pos < 8) return FALSE;
            xbf->pos += 8;
            break;
        case NODE_END_ATTRIBUTES:
            break;
        case NODE_START_PROPERTY:
            if (!xbf_read( xbf, node_id, 8 ) || node_id[0] >= xbf->property_count) return FALSE;
            name = xbf_string( xbf, xbf->properties[node_id[0]].name );
            id = 0;
            prop = NULL;
            TRACE( "property %s\n", debugstr_w(name) );
            if (!wcscmp( name, L"ConnectionId" )) id = ~0u;
            else if (!wcscmp( name, L"__implicit_items" ) || !wcscmp( name, L"Class" )) id = 0;
            else if ((id = xaml_prop_id( name )) && obj) prop = xaml_find_prop( obj->cls, id );
            free( name );
            break;
        case NODE_END_PROPERTY:
            break;
        case NODE_TEXT:
        case NODE_VALUE:
            if (!read_value( xbf, node, &value )) return FALSE;
            if (id == ~0u) connect_object( xbf, value.kind == VALUE_INT ? value.i : value.str ? wcstol( value.str, NULL, 10 ) : 0, object );
            else if (prop) set_property( obj, id, &xaml_types[prop->type], &value );
            else if (id) FIXME( "%s has no property %s\n", obj ? debugstr_w(obj->cls->name) : "custom", id < PROP_LAST ? debugstr_w(xaml_prop_names[id]) : "custom" );
            free( value.str );
            break;
        case NODE_START_OBJECT:
            if (!xbf_read( xbf, node_id, 8 )) return FALSE;
            child = NULL;
            if ((node_id[1] & 1) && prop)           /* a collection that the object already has */
            {
                void *ptr = NULL;
                xaml_get_property( &obj->inner, id, &xaml_types[prop->type], &ptr );
                if (ptr) { IUnknown_QueryInterface( (IUnknown *)ptr, &IID_IInspectable, (void **)&child ); IUnknown_Release( (IUnknown *)ptr ); }
            }
            else child = create_object( xbf, node_id[0] );
            if (!child) WARN( "no object of type %u\n", node_id[0] );
            if (child && obj && !(node_id[1] & 1))
            {
                if (obj->cls->vector) xaml_vector_append( obj, child );
                else if (prop)
                {
                    void *typed;
                    cls = xaml_find_class( xaml_types[prop->type].name );
                    if (cls && cls->vector && (child_obj = xaml_get_object( obj, id ))) xaml_vector_append( child_obj, child );
                    else if (SUCCEEDED(IInspectable_QueryInterface( child, &xaml_types[prop->type].iid, &typed )) ||
                             (!wcscmp( xaml_types[prop->type].name, L"object" ) && (typed = child, IInspectable_AddRef( child ), TRUE)))
                    {
                        xaml_put_property( &obj->inner, id, &xaml_types[prop->type], &typed );
                        IUnknown_Release( (IUnknown *)typed );
                    }
                    else WARN( "cannot set property %u\n", id );
                }
            }
            if (!load_object( xbf, child, depth + 1 )) { if (child) IInspectable_Release( child ); return FALSE; }
            if (child) IInspectable_Release( child );
            break;
        case NODE_END_OBJECT:
        case NODE_END:
            return TRUE;
        default:
            FIXME( "node %u at %#x\n", node, (UINT)(xbf->pos - xbf->data) );
            return FALSE;
        }
    }
    return depth == 0;
}

/* ---- version 2: a program for a stack of objects */

enum xbf2_op
{
    OP_PUSH_SCOPE = 1,
    OP_POP_SCOPE,
    OP_ADD_NAMESPACE,
    OP_PUSH_CONSTANT,
    OP_SET_VALUE = 7,
    OP_ADD_TO_COLLECTION,
    OP_ADD_TO_DICTIONARY,
    OP_ADD_TO_DICTIONARY_WITH_KEY,
    OP_CHECK_PEER_TYPE,
    OP_SET_CONNECTION_ID,
    OP_SET_NAME,
    OP_GET_RESOURCE_PROPERTY_BAG,
    OP_SET_CUSTOM_RUNTIME_DATA,
    OP_SET_DEFERRED_PROPERTY = 17,
    OP_PUSH_SCOPE_ADD_NAMESPACE,
    OP_PUSH_SCOPE_GET_VALUE,
    OP_PUSH_SCOPE_CREATE_TYPE,
    OP_PUSH_SCOPE_CREATE_TYPE_WITH_CONSTANT,
    OP_PUSH_SCOPE_CREATE_TYPE_WITH_CONVERTED_CONSTANT,
    OP_CREATE_TYPE,
    OP_CREATE_TYPE_WITH_CONSTANT,
    OP_CREATE_TYPE_WITH_CONVERTED_CONSTANT,
    OP_SET_VALUE_CONSTANT,
    OP_SET_VALUE_CONVERTED_CONSTANT,
    OP_SET_VALUE_PROPERTY,
    OP_SET_VALUE_TYPE,
    OP_SET_VALUE_STATIC_RESOURCE,
    OP_SET_VALUE_TEMPLATE_BINDING,
    OP_SET_VALUE_MARKUP_EXTENSION,
    OP_END_INIT_POP_SCOPE,
    OP_PROVIDE_STATIC_RESOURCE,
    OP_PROVIDE_THEME_RESOURCE,
    OP_SET_VALUE_THEME_RESOURCE,
    OP_BEGIN_CONDITIONAL = 38,
    OP_END_CONDITIONAL,
    OP_END_INIT_PROVIDE_VALUE_POP_SCOPE,
};

enum { CONST_FALSE = 1, CONST_TRUE, CONST_FLOAT, CONST_INT, CONST_SHARED_STRING, CONST_THICKNESS, CONST_GRIDLENGTH,
       CONST_COLOR, CONST_STRING, CONST_NULL_STRING, CONST_ENUM };

#define KNOWN_FLAG 0x8000

static BOOL xbf2_constant( struct xbf *xbf, struct value *value )
{
    UINT16 id;
    UINT32 len;
    BYTE kind;

    memset( value, 0, sizeof(*value) );
    if (!xbf_read( xbf, &kind, 1 )) return FALSE;
    switch (kind)
    {
    case CONST_FALSE: value->kind = VALUE_FALSE; return TRUE;
    case CONST_TRUE: value->kind = VALUE_TRUE; return TRUE;
    case CONST_FLOAT: value->kind = VALUE_FLOAT; return xbf_read( xbf, value->f, 4 );
    case CONST_INT: value->kind = VALUE_INT; return xbf_read( xbf, &value->i, 4 );
    case CONST_COLOR: value->kind = VALUE_COLOR; return xbf_read( xbf, &value->i, 4 );
    case CONST_THICKNESS: value->kind = VALUE_THICKNESS; return xbf_read( xbf, value->f, 16 );
    case CONST_GRIDLENGTH: value->kind = VALUE_GRIDLENGTH; return xbf_read( xbf, &value->i, 4 ) && xbf_read( xbf, value->f, 4 );
    case CONST_NULL_STRING: value->kind = VALUE_STRING; return TRUE;
    case CONST_ENUM: value->kind = VALUE_INT; return xbf_read( xbf, &id, 2 ) && xbf_read( xbf, &value->i, 4 );
    case CONST_SHARED_STRING:
        value->kind = VALUE_STRING;
        return xbf_read( xbf, &id, 2 ) && (value->str = xbf_string( xbf, id & ~KNOWN_FLAG ));
    case CONST_STRING:
        value->kind = VALUE_STRING;
        if (!xbf_read( xbf, &len, 4 ) || len > (xbf->end - xbf->pos) / sizeof(WCHAR)) return FALSE;
        value->str = copy_string( xbf->pos, len );
        xbf->pos += len * sizeof(WCHAR);
        return !!value->str;
    }
    FIXME( "constant kind %u\n", kind );
    return FALSE;
}

static BOOL xbf2_property( struct xbf *xbf, WCHAR **name )
{
    UINT16 id;

    if (!xbf_read( xbf, &id, 2 )) return FALSE;
    if (!(id & KNOWN_FLAG))
    {
        if (id >= xbf->property_count) return FALSE;
        *name = xbf_string( xbf, xbf->properties[id].name );
    }
    else
    {
        id &= ~KNOWN_FLAG;
        if (id >= ARRAY_SIZE(xbf_known_properties)) return FALSE;
        *name = copy_string( xbf_known_properties[id], wcslen( xbf_known_properties[id] ) );
    }
    return !!*name;
}

/* known types are named without their namespace */
static BOOL xbf2_create( struct xbf *xbf, BOOL create, IInspectable **object )
{
    const WCHAR *name, *end;
    UINT16 id;
    UINT i;

    *object = NULL;
    if (!xbf_read( xbf, &id, 2 )) return FALSE;
    if (!create) return TRUE;
    if (!(id & KNOWN_FLAG)) { *object = create_object( xbf, id ); return TRUE; }
    id &= ~KNOWN_FLAG;
    if (id >= ARRAY_SIZE(xbf_known_types)) return FALSE;
    name = xbf_known_types[id];
    TRACE( "%s\n", debugstr_w(name) );
    for (i = 0; xaml_classes[i]; i++)
    {
        struct xaml_object *obj;
        end = wcsrchr( xaml_classes[i]->name, '.' );
        if (wcscmp( end ? end + 1 : xaml_classes[i]->name, name )) continue;
        if ((obj = xaml_new( xaml_classes[i] ))) *object = (IInspectable *)&obj->inner;
        return TRUE;
    }
    FIXME( "no type %s\n", debugstr_w(name) );
    return TRUE;
}

struct scope
{
    IInspectable *object;   /* that the operations apply to */
    IInspectable *value;    /* result of the scope that ended last */
};

static const struct xaml_prop *scope_property( struct scope *scope, const WCHAR *name, struct xaml_object **obj, UINT *id )
{
    const struct xaml_prop *prop = NULL;

    *obj = scope->object ? xaml_from_iface( scope->object ) : NULL;
    if ((*id = xaml_prop_id( name )) && *obj) prop = xaml_find_prop( (*obj)->cls, *id );
    if (!prop) FIXME( "%s has no property %s\n", *obj ? debugstr_w((*obj)->cls->name) : "custom", debugstr_w(name) );
    return prop;
}

static void scope_set_value( struct scope *scope, const WCHAR *name )
{
    const struct xaml_class *cls;
    const struct xaml_prop *prop;
    struct xaml_object *obj, *items;
    void *typed;
    UINT id;

    if (!(prop = scope_property( scope, name, &obj, &id )) || !scope->value) return;
    cls = xaml_find_class( xaml_types[prop->type].name );
    if (SUCCEEDED(IInspectable_QueryInterface( scope->value, &xaml_types[prop->type].iid, &typed )) ||
        (!wcscmp( xaml_types[prop->type].name, L"object" ) && (typed = scope->value, IInspectable_AddRef( scope->value ), TRUE)))
    {
        xaml_put_property( &obj->inner, id, &xaml_types[prop->type], &typed );
        IUnknown_Release( (IUnknown *)typed );
    }
    else if (cls && cls->vector && (items = xaml_get_object( obj, id ))) xaml_vector_append( items, scope->value );
    else WARN( "cannot set property %s\n", debugstr_w(name) );
}

static void scope_set_constant( struct scope *scope, const WCHAR *name, const struct value *value )
{
    const struct xaml_prop *prop;
    struct xaml_object *obj;
    UINT id;

    if ((prop = scope_property( scope, name, &obj, &id ))) set_property( obj, id, &xaml_types[prop->type], value );
}

static void scope_set_object( struct scope *scope, IInspectable *object )
{
    if (scope->object) IInspectable_Release( scope->object );
    scope->object = object;
}

static void scope_set_result( struct scope *scope, IInspectable *value )
{
    if (scope->value) IInspectable_Release( scope->value );
    scope->value = value;
}

static BOOL xbf2_load( struct xbf *xbf )
{
    struct scope scopes[128] = {{ 0 }}, *scope = scopes;
    UINT32 count, stream[2], len;
    BOOL ret = FALSE, root_done = FALSE;
    struct xaml_object *obj;
    struct value value;
    IInspectable *object;
    WCHAR *name = NULL, *name2;
    UINT16 id;
    BYTE op;
    UINT i;

    /* the first stream builds the tree, the others hold what is created on demand */
    if (!xbf_read( xbf, &count, 4 ) || !count || count > (xbf->end - xbf->pos) / 8) return FALSE;
    memcpy( stream, xbf->pos, sizeof(stream) );
    xbf->pos += count * 8;
    if (stream[1] < stream[0] || stream[1] > xbf->end - xbf->pos) return FALSE;
    xbf->end = xbf->pos + stream[1];
    xbf->pos += stream[0];

    while (xbf->pos < xbf->end)
    {
        name = NULL;
        object = NULL;
        memset( &value, 0, sizeof(value) );
        xbf_read( xbf, &op, 1 );
        switch (op)
        {
        case OP_PUSH_SCOPE:
        case OP_PUSH_SCOPE_ADD_NAMESPACE:
        case OP_PUSH_SCOPE_GET_VALUE:
        case OP_PUSH_SCOPE_CREATE_TYPE:
        case OP_PUSH_SCOPE_CREATE_TYPE_WITH_CONSTANT:
        case OP_PUSH_SCOPE_CREATE_TYPE_WITH_CONVERTED_CONSTANT:
            if (scope == scopes + ARRAY_SIZE(scopes) - 1) goto done;
            scope++;
            break;
        }

        switch (op)
        {
        case OP_PUSH_SCOPE:
        case OP_END_CONDITIONAL:
            break;
        case OP_PUSH_SCOPE_ADD_NAMESPACE:
        case OP_ADD_NAMESPACE:
            if (!xbf_read( xbf, &id, 2 )) goto done;
            /* fall through */
        case OP_CHECK_PEER_TYPE:
            if (!xbf_read( xbf, &len, 4 ) || len > (xbf->end - xbf->pos) / sizeof(WCHAR)) goto done;
            xbf->pos += len * sizeof(WCHAR);
            break;
        case OP_POP_SCOPE:
        case OP_END_INIT_POP_SCOPE:
        case OP_END_INIT_PROVIDE_VALUE_POP_SCOPE:
            if (scope == scopes) goto done;
            scope--;
            scope_set_result( scope, scope[1].object );
            scope[1].object = NULL;
            scope_set_result( scope + 1, NULL );
            break;
        case OP_PUSH_SCOPE_GET_VALUE:
        {
            const struct xaml_prop *prop;
            void *ptr = NULL;
            UINT prop_id;

            if (!xbf2_property( xbf, &name )) goto done;
            if ((prop = scope_property( scope - 1, name, &obj, &prop_id )))
            {
                xaml_get_property( &obj->inner, prop_id, &xaml_types[prop->type], &ptr );
                if (ptr)
                {
                    IUnknown_QueryInterface( (IUnknown *)ptr, &IID_IInspectable, (void **)&object );
                    IUnknown_Release( (IUnknown *)ptr );
                }
            }
            scope_set_object( scope, object );
            break;
        }
        case OP_CREATE_TYPE:
        case OP_CREATE_TYPE_WITH_CONSTANT:
        case OP_CREATE_TYPE_WITH_CONVERTED_CONSTANT:
        case OP_PUSH_SCOPE_CREATE_TYPE:
        case OP_PUSH_SCOPE_CREATE_TYPE_WITH_CONSTANT:
        case OP_PUSH_SCOPE_CREATE_TYPE_WITH_CONVERTED_CONSTANT:
            /* the first object is the component itself */
            if (!xbf2_create( xbf, root_done, &object )) goto done;
            if (!root_done) IInspectable_AddRef( (object = xbf->root) );
            root_done = TRUE;
            if (op != OP_CREATE_TYPE && op != OP_PUSH_SCOPE_CREATE_TYPE)
            {
                if (!xbf2_constant( xbf, &value )) { if (object) IInspectable_Release( object ); goto done; }
                FIXME( "object from the constant %s\n", debugstr_w(value.str) );
            }
            scope_set_object( scope, object );
            break;
        case OP_PUSH_CONSTANT:
        case OP_PROVIDE_STATIC_RESOURCE:
        case OP_PROVIDE_THEME_RESOURCE:
        case OP_GET_RESOURCE_PROPERTY_BAG:
            if (!xbf2_constant( xbf, &value )) goto done;
            FIXME( "operation %u with %s\n", op, debugstr_w(value.str) );
            scope_set_result( scope, NULL );
            break;
        case OP_ADD_TO_DICTIONARY_WITH_KEY:
            if (!xbf2_constant( xbf, &value )) goto done;
            /* fall through */
        case OP_ADD_TO_DICTIONARY:
            FIXME( "resource %s ignored\n", debugstr_w(value.str) );
            break;
        case OP_ADD_TO_COLLECTION:
            obj = scope->object ? xaml_from_iface( scope->object ) : NULL;
            if (obj && obj->cls->vector && scope->value) xaml_vector_append( obj, scope->value );
            else WARN( "not a collection\n" );
            break;
        case OP_SET_VALUE:
            if (!xbf2_property( xbf, &name )) goto done;
            scope_set_value( scope, name );
            break;
        case OP_SET_VALUE_CONSTANT:
        case OP_SET_VALUE_CONVERTED_CONSTANT:
            if (!xbf2_property( xbf, &name ) || !xbf2_constant( xbf, &value )) goto done;
            scope_set_constant( scope, name, &value );
            break;
        case OP_SET_VALUE_STATIC_RESOURCE:
        case OP_SET_VALUE_THEME_RESOURCE:
            if (!xbf2_property( xbf, &name ) || !xbf2_constant( xbf, &value )) goto done;
            FIXME( "%s from the resource %s\n", debugstr_w(name), debugstr_w(value.str) );
            break;
        case OP_SET_VALUE_MARKUP_EXTENSION:
            if (!xbf2_property( xbf, &name )) goto done;
            FIXME( "%s from an extension\n", debugstr_w(name) );
            break;
        case OP_SET_VALUE_TYPE:
            if (!xbf2_property( xbf, &name ) || !xbf_read( xbf, &id, 2 )) goto done;
            FIXME( "%s from a type\n", debugstr_w(name) );
            break;
        case OP_SET_VALUE_PROPERTY:
        case OP_SET_VALUE_TEMPLATE_BINDING:
            if (!xbf2_property( xbf, &name ) || !xbf2_property( xbf, &name2 )) goto done;
            FIXME( "%s from the property %s\n", debugstr_w(name), debugstr_w(name2) );
            free( name2 );
            break;
        case OP_SET_CONNECTION_ID:
            if (!xbf2_constant( xbf, &value )) goto done;
            if (scope->object)
                connect_object( xbf, value.kind == VALUE_INT ? value.i : value.str ? wcstol( value.str, NULL, 10 ) : 0, scope->object );
            break;
        case OP_SET_NAME:
            if (!xbf2_constant( xbf, &value )) goto done;
            scope_set_constant( scope, L"Name", &value );
            break;
        case OP_BEGIN_CONDITIONAL:
            if (!xbf_read( xbf, &id, 2 ) || !xbf_read( xbf, &id, 2 )) goto done;
            break;
        default:
            FIXME( "operation %u at %#x\n", op, (UINT)(xbf->pos - xbf->data) );
            goto done;
        }
        free( name );
        name = NULL;
        free( value.str );
        value.str = NULL;
    }
    ret = root_done;

done:
    free( name );
    free( value.str );
    for (i = 0; i <= scope - scopes; i++)
    {
        scope_set_object( &scopes[i], NULL );
        scope_set_result( &scopes[i], NULL );
    }
    return ret;
}

HRESULT xaml_load( IInspectable *root, const WCHAR *uri )
{
    struct xbf xbf = { .root = root };
    WCHAR path[MAX_PATH * 2], *p;
    const WCHAR *file;
    DWORD size, read = 0;
    UINT directory_len;
    BOOL ok = FALSE;
    HANDLE handle;
    BYTE *data, node;

    TRACE( "%p %s\n", root, debugstr_w(uri) );
    if ((file = wcsstr( uri, L":///" ))) file += 4;
    else if ((file = wcsstr( uri, L":/" ))) file += 2;
    else file = uri;
    while (*file == '/') file++;
    GetModuleFileNameW( NULL, path, MAX_PATH );
    if (!(p = wcsrchr( path, '\\' ))) return E_FAIL;
    directory_len = p + 1 - path;
    lstrcpynW( p + 1, file, MAX_PATH );
    for (p++; *p; p++) if (*p == '/') *p = '\\';
    if ((p = wcsrchr( path, '.' ))) wcscpy( p, L".xbf" );
    if ((handle = CreateFileW( path, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, 0 )) != INVALID_HANDLE_VALUE)
    {
        size = GetFileSize( handle, NULL );
        if ((data = malloc( size )) && !ReadFile( handle, data, size, &read, NULL )) read = 0;
        CloseHandle( handle );
    }
    else
    {
        WCHAR name[MAX_PATH];

        lstrcpynW( name, path + directory_len, ARRAY_SIZE(name) );
        path[directory_len] = 0;
        if (!(data = pri_load_embedded( path, name, &read )))
        {
            FIXME( "no %s in %s\n", debugstr_w(name), debugstr_w(path) );
            return HRESULT_FROM_WIN32( ERROR_FILE_NOT_FOUND );
        }
    }
    ok = data && xbf_open( &xbf, data, read );
    if (ok && xbf.version == 2) ok = xbf2_load( &xbf );
    else if (ok)
    {
        UINT32 id[2];

        ok = FALSE;
        /* the first object is the component itself */
        while (xbf_read( &xbf, &node, 1 ))
        {
            UINT32 len;
            if (node == NODE_NAMESPACE)
            {
                if (!xbf_read( &xbf, id, 8 ) || !xbf_read( &xbf, &len, 4 ) || len > (xbf.end - xbf.pos) / sizeof(WCHAR)) break;
                xbf.pos += len * sizeof(WCHAR);
            }
            else if (node == NODE_LINE) { if (xbf.end - xbf.pos < 4) break; xbf.pos += 4; }
            else if (node == NODE_LINE_ABSOLUTE) { if (xbf.end - xbf.pos < 8) break; xbf.pos += 8; }
            else if (node == NODE_START_OBJECT) { ok = xbf_read( &xbf, id, 8 ) && load_object( &xbf, root, 0 ); break; }
            else break;
        }
    }
    free( xbf.strings );
    free( xbf.lengths );
    free( data );
    if (!ok) ERR( "cannot read %s\n", debugstr_w(path) );
    return ok ? S_OK : E_FAIL;
}
