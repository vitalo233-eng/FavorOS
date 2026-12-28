/* Objects of Windows.UI.Xaml: the part common to all classes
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

WINE_DEFAULT_DEBUG_CHANNEL(xaml);

LOCAL_GUID( IID_xaml_object, 0x8d1f3b7a, 0x5c0e, 0x4f0b, 0x9a, 0x53, 0x2b, 0x8c, 0x1e, 0x60, 0x77, 0xd1 );
LOCAL_GUID( IID_weak_source, 0x00000038, 0x0000, 0x0000, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46 );
LOCAL_GUID( IID_weak_ref, 0x00000037, 0x0000, 0x0000, 0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46 );
LOCAL_GUID( IID_panel_native, 0x63aad0b8, 0x7c24, 0x40ff, 0x85, 0xa8, 0x64, 0x0d, 0x94, 0x4c, 0xc3, 0x25 );
LOCAL_GUID( IID_system_panel_native, 0xf92f19d2, 0x3ade, 0x45a6, 0xa2, 0x0c, 0xf6, 0xf1, 0xea, 0x90, 0x55, 0x4b );
LOCAL_GUID( IID_background_panel_native, 0x43bebd4e, 0xadd5, 0x4035, 0x8f, 0x85, 0x56, 0x08, 0xd0, 0x8e, 0x9d, 0xc9 );

static CRITICAL_SECTION xaml_cs = { NULL, -1, 0, 0, 0, 0 };

static const void *const inner_vtbl[];
static const void *const factory_vtbl[];
static const void *const weak_source_vtbl[];
static const void *const panel_native_vtbl[];
static const void *const vector_vtbl[];
static const void *const view_vtbl[];
static const void *const iterable_vtbl[];
static const void *const observable_vtbl[];

static inline struct xaml_object *from_slot( void *iface ) { return ((struct xaml_slot *)iface)->obj; }
static inline BOOL is_slot( void *iface )
{
    const void *const *vtbl = *(const void *const **)iface;
    return vtbl[0] == (void *)xaml_QueryInterface || vtbl == inner_vtbl;
}

/* ==================== identity ==================== */

IInspectable *xaml_identity( struct xaml_object *obj )
{
    return obj->outer ? obj->outer : (IInspectable *)&obj->inner;
}

struct xaml_object *xaml_from_iface( void *iface )
{
    void *obj = NULL;
    if (!iface) return NULL;
    if (is_slot( iface )) return from_slot( iface );
    /* an application's class derived from one of ours passes the request on to it */
    if (FAILED(IUnknown_QueryInterface( (IUnknown *)iface, &IID_xaml_object, &obj ))) return NULL;
    return obj;
}

BOOL xaml_is( const struct xaml_object *obj, const struct xaml_class *cls )
{
    const struct xaml_class *c;
    if (!obj) return FALSE;
    for (c = obj->cls; c; c = c->base) if (c == cls) return TRUE;
    return FALSE;
}

static HRESULT object_query( struct xaml_object *obj, REFIID iid, void **out )
{
    const struct xaml_class *c;
    UINT i, n = 0;

    *out = NULL;
    if (IsEqualGUID( iid, &IID_xaml_object )) { *out = obj; return S_OK; }
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) || IsEqualGUID( iid, &IID_IAgileObject ))
    {
        *out = xaml_identity( obj );
        IUnknown_AddRef( (IUnknown *)*out );
        return S_OK;
    }
    if (obj->is_static)
    {
        if (IsEqualGUID( iid, &IID_IActivationFactory )) *out = &obj->slots[0];
        for (i = 0; !*out && i < obj->cls->stat_count; i++)
            if (IsEqualGUID( iid, &obj->cls->stat[i]->iid )) *out = &obj->slots[1 + i];
    }
    else
    {
        if (IsEqualGUID( iid, &IID_weak_source )) *out = &obj->slots[0];
        if (obj->cls->vector)
        {
            const struct xaml_vector_ids *ids = obj->cls->vector;
            if (IsEqualGUID( iid, &ids->vector )) *out = &obj->slots[2];
            if (IsEqualGUID( iid, &ids->view )) *out = &obj->slots[3];
            if (IsEqualGUID( iid, &ids->iterable )) *out = &obj->slots[4];
            if (IsEqualGUID( iid, &ids->observable )) *out = &obj->slots[5];
        }
        else if (IsEqualGUID( iid, &IID_panel_native ) || IsEqualGUID( iid, &IID_system_panel_native ) || IsEqualGUID( iid, &IID_background_panel_native ))
        {
            if (xaml_is( obj, &xaml_class_SwapChainPanel ) || xaml_is( obj, &xaml_class_SwapChainBackgroundPanel ))
                *out = &obj->slots[1];
        }
        for (c = obj->cls; !*out && c; c = c->base)
        {
            for (i = 0; !*out && i < c->inst_count; i++)
                if (IsEqualGUID( iid, &c->inst[i]->iid )) *out = &obj->slots[6 + n + i];
            n += c->inst_count;
        }
    }
    if (!*out)
    {
        TRACE( "%s: no %s\n", debugstr_w(obj->cls->name), debugstr_guid(iid) );
        return E_NOINTERFACE;
    }
    IUnknown_AddRef( (IUnknown *)*out );
    return S_OK;
}

HRESULT WINAPI xaml_QueryInterface( void *iface, REFIID iid, void **out )
{
    struct xaml_object *obj = from_slot( iface );
    if (obj->outer) return IInspectable_QueryInterface( obj->outer, iid, out );
    return object_query( obj, iid, out );
}

ULONG WINAPI xaml_AddRef( void *iface )
{
    struct xaml_object *obj = from_slot( iface );
    if (obj->outer) return IInspectable_AddRef( obj->outer );
    return InterlockedIncrement( &obj->ref );
}

static void free_value( struct xaml_value *v )
{
    if (v->type->kind == XT_OBJECT) { if (v->u.ptr) IUnknown_Release( (IUnknown *)v->u.ptr ); }
    else if (v->type->kind == XT_STRING) WindowsDeleteString( v->u.str );
}

/* ---- weak references */

struct xaml_weak { const void *const *vtbl; LONG ref; struct xaml_object *obj; };

static HRESULT WINAPI weak_QueryInterface( struct xaml_weak *weak, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &IID_weak_ref ))
    {
        InterlockedIncrement( &weak->ref );
        *out = weak;
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI weak_AddRef( struct xaml_weak *weak ) { return InterlockedIncrement( &weak->ref ); }
static ULONG WINAPI weak_Release( struct xaml_weak *weak )
{
    ULONG ref = InterlockedDecrement( &weak->ref );
    if (!ref) free( weak );
    return ref;
}
static HRESULT WINAPI weak_Resolve( struct xaml_weak *weak, REFIID iid, void **out )
{
    HRESULT hr = S_OK;
    *out = NULL;
    EnterCriticalSection( &xaml_cs );
    if (weak->obj) hr = IInspectable_QueryInterface( xaml_identity( weak->obj ), iid, out );
    LeaveCriticalSection( &xaml_cs );
    return hr;
}
static const void *const weak_vtbl[] = { weak_QueryInterface, weak_AddRef, weak_Release, weak_Resolve };

static HRESULT WINAPI weak_source_GetWeakReference( void *iface, void **out )
{
    struct xaml_object *obj = from_slot( iface );
    EnterCriticalSection( &xaml_cs );
    if (!obj->weak && (obj->weak = calloc( 1, sizeof(*obj->weak) )))
    {
        obj->weak->vtbl = weak_vtbl;
        obj->weak->ref = 1;
        obj->weak->obj = obj;
    }
    if ((*out = obj->weak)) weak_AddRef( obj->weak );
    LeaveCriticalSection( &xaml_cs );
    return *out ? S_OK : E_OUTOFMEMORY;
}
static const void *const weak_source_vtbl[] = { xaml_QueryInterface, xaml_AddRef, xaml_Release, weak_source_GetWeakReference };

static ULONG object_release( struct xaml_object *obj )
{
    ULONG ref = InterlockedDecrement( &obj->ref );
    struct xaml_value *v;
    struct xaml_event *e;
    UINT i;

    if (ref) return ref;
    TRACE( "%s %p freed\n", debugstr_w(obj->cls->name), obj );
    EnterCriticalSection( &xaml_cs );
    if (obj->weak) obj->weak->obj = NULL;
    LeaveCriticalSection( &xaml_cs );
    if (obj->weak) weak_Release( obj->weak );
    while ((v = obj->values)) { obj->values = v->next; free_value( v ); free( v ); }
    while ((e = obj->events)) { obj->events = e->next; IUnknown_Release( e->handler ); free( e ); }
    for (i = 0; i < obj->item_count; i++) if (obj->items[i]) IUnknown_Release( (IUnknown *)obj->items[i] );
    free( obj->items );
    if (obj->native_free) obj->native_free( obj->native );
    if (obj->swapchain) IUnknown_Release( obj->swapchain );
    free( obj );
    return 0;
}

ULONG WINAPI xaml_Release( void *iface )
{
    struct xaml_object *obj = from_slot( iface );
    if (obj->outer) return IInspectable_Release( obj->outer );
    return object_release( obj );
}

HRESULT WINAPI xaml_GetIids( void *iface, ULONG *count, IID **iids ) { *count = 0; *iids = NULL; return S_OK; }
HRESULT WINAPI xaml_GetRuntimeClassName( void *iface, HSTRING *name )
{
    struct xaml_object *obj = from_slot( iface );
    if (obj->outer) return IInspectable_GetRuntimeClassName( obj->outer, name );
    return WindowsCreateString( obj->cls->name, wcslen( obj->cls->name ), name );
}
HRESULT WINAPI xaml_GetTrustLevel( void *iface, TrustLevel *level ) { *level = BaseTrust; return S_OK; }

static HRESULT WINAPI inner_QueryInterface( void *iface, REFIID iid, void **out )
{
    struct xaml_object *obj = from_slot( iface );
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ))
    {
        InterlockedIncrement( &obj->ref );
        *out = iface;
        return S_OK;
    }
    return object_query( obj, iid, out );
}
static ULONG WINAPI inner_AddRef( void *iface ) { return InterlockedIncrement( &from_slot( iface )->ref ); }
static ULONG WINAPI inner_Release( void *iface ) { return object_release( from_slot( iface ) ); }
static HRESULT WINAPI inner_GetRuntimeClassName( void *iface, HSTRING *name )
{
    const WCHAR *str = from_slot( iface )->cls->name;
    return WindowsCreateString( str, wcslen( str ), name );
}
static const void *const inner_vtbl[] =
{
    inner_QueryInterface, inner_AddRef, inner_Release, xaml_GetIids, inner_GetRuntimeClassName, xaml_GetTrustLevel
};

/* ==================== creation ==================== */

static struct xaml_object *object_alloc( const struct xaml_class *cls, BOOL is_static )
{
    const struct xaml_class *c;
    struct xaml_object *obj;
    UINT i, n = 0, count = is_static ? 1 + cls->stat_count : 6;

    if (!is_static) for (c = cls; c; c = c->base) count += c->inst_count;
    if (!(obj = calloc( 1, offsetof( struct xaml_object, slots[count] ) ))) return NULL;
    obj->inner.vtbl = inner_vtbl;
    obj->inner.obj = obj;
    obj->ref = 1;
    obj->cls = cls;
    obj->is_static = is_static;
    obj->slot_count = count;
    for (i = 0; i < count; i++) obj->slots[i].obj = obj;
    if (is_static)
    {
        obj->slots[0].vtbl = factory_vtbl;
        for (i = 0; i < cls->stat_count; i++) obj->slots[1 + i].vtbl = cls->stat[i]->vtbl;
        return obj;
    }
    obj->slots[0].vtbl = weak_source_vtbl;
    obj->slots[1].vtbl = panel_native_vtbl;
    obj->slots[2].vtbl = vector_vtbl;
    obj->slots[3].vtbl = view_vtbl;
    obj->slots[4].vtbl = iterable_vtbl;
    obj->slots[5].vtbl = observable_vtbl;
    for (c = cls; c; c = c->base)
    {
        for (i = 0; i < c->inst_count; i++) obj->slots[6 + n + i].vtbl = c->inst[i]->vtbl;
        n += c->inst_count;
    }
    return obj;
}

void *xaml_default_iface( struct xaml_object *obj )
{
    const struct xaml_class *c;
    if (obj->cls->vector) return &obj->slots[obj->cls->vector->view_only ? 3 : 2];
    for (c = obj->cls; c; c = c->base) if (c->inst_count) break;
    return c ? &obj->slots[6] : (void *)&obj->inner;
}

struct xaml_object *xaml_new( const struct xaml_class *cls )
{
    struct xaml_object *obj = object_alloc( cls, FALSE );
    if (obj) xaml_object_created( obj );
    return obj;
}

HRESULT xaml_create( const struct xaml_class *cls, void *outer, void **inner, void **out )
{
    struct xaml_object *obj;

    TRACE( "%s, outer %p\n", debugstr_w(cls->name), outer );
    if (inner) *inner = NULL;
    *out = NULL;
    if (!(obj = object_alloc( cls, FALSE ))) return E_OUTOFMEMORY;
    obj->outer = outer;                 /* not counted: it lives longer */
    *out = xaml_default_iface( obj );
    if (outer)
    {
        if (inner) *inner = &obj->inner;
        IInspectable_AddRef( (IInspectable *)outer );
    }
    xaml_object_created( obj );
    return S_OK;
}

const struct xaml_class *xaml_find_class( const WCHAR *name )
{
    UINT i;
    for (i = 0; xaml_classes[i]; i++) if (!wcscmp( xaml_classes[i]->name, name )) return xaml_classes[i];
    return NULL;
}

struct xaml_object *xaml_statics( const struct xaml_class *cls )
{
    static struct xaml_object *statics[512];
    UINT i;
    for (i = 0; xaml_classes[i] != cls; i++) if (!xaml_classes[i]) return NULL;
    EnterCriticalSection( &xaml_cs );
    if (!statics[i]) statics[i] = object_alloc( cls, TRUE );
    LeaveCriticalSection( &xaml_cs );
    return statics[i];
}

static HRESULT WINAPI factory_ActivateInstance( void *iface, void **out )
{
    struct xaml_object *obj;
    TRACE( "%s\n", debugstr_w(from_slot( iface )->cls->name) );
    *out = NULL;
    if (!(obj = xaml_new( from_slot( iface )->cls ))) return E_OUTOFMEMORY;
    *out = &obj->inner;
    return S_OK;
}
static const void *const factory_vtbl[] = { XAML_IINSPECTABLE_METHODS, factory_ActivateInstance };

/* ==================== properties ==================== */

const struct xaml_prop *xaml_find_prop( const struct xaml_class *cls, UINT id )
{
    UINT i, j;
    for (; cls; cls = cls->base)
        for (i = 0; i < cls->inst_count; i++)
            for (j = 0; j < cls->inst[i]->prop_count; j++)
                if (cls->inst[i]->props[j].id == id) return &cls->inst[i]->props[j];
    return NULL;
}

/* properties that an application registers get the numbers after the known ones */
static WCHAR *custom_names[256];
static UINT custom_count;

UINT xaml_prop_id( const WCHAR *name )
{
    UINT i;
    for (i = 1; i < PROP_LAST; i++) if (!wcscmp( xaml_prop_names[i], name )) return i;
    for (i = 0; i < custom_count; i++) if (!wcscmp( custom_names[i], name )) return PROP_LAST + i;
    return 0;
}

static struct xaml_value *find_value( struct xaml_object *obj, UINT id )
{
    struct xaml_value *v;
    for (v = obj->values; v; v = v->next) if (v->id == id) return v;
    return NULL;
}

static void default_value( struct xaml_object *obj, UINT id, const struct xaml_type *type, void *value )
{
    double d = 0;

    memset( value, 0, type->size );
    switch (type->kind)
    {
    case XT_DOUBLE:
    case XT_FLOAT:
        switch (id)
        {
        case PROP_Width: case PROP_Height: d = NAN; break;
        case PROP_MaxWidth: case PROP_MaxHeight: d = INFINITY; break;
        case PROP_Opacity: case PROP_CompositionScaleX: case PROP_CompositionScaleY: case PROP_ScaleX: case PROP_ScaleY: d = 1; break;
        case PROP_FontSize: d = 14.667; break;
        }
        if (type->kind == XT_DOUBLE) *(double *)value = d; else *(float *)value = d;
        break;
    case XT_BOOL:
        *(boolean *)value = id == PROP_IsEnabled || id == PROP_IsHitTestVisible;
        break;
    case XT_ENUM:
        if (id == PROP_HorizontalAlignment || id == PROP_VerticalAlignment) *(INT32 *)value = 3;  /* Stretch */
        if (id == PROP_Stretch) *(INT32 *)value = 2;  /* Uniform */
        break;
    default:
        break;
    }
}

HRESULT xaml_get_property( void *iface, UINT id, const struct xaml_type *type, void *value )
{
    struct xaml_object *obj = xaml_from_iface( iface );
    const struct xaml_prop *prop;
    const struct xaml_class *cls;
    struct xaml_object *created;
    struct xaml_value *v;

    if (!obj || !value) return E_POINTER;
    EnterCriticalSection( &xaml_cs );
    if (!(v = find_value( obj, id )) && type->kind == XT_OBJECT && (prop = xaml_find_prop( obj->cls, id )) &&
        !prop->writable && (cls = xaml_find_class( type->name )) && cls->vector && (created = xaml_new( cls )))
    {
        void *ptr = xaml_default_iface( created );
        created->parent = obj;
        xaml_put_property( iface, id, type, &ptr );
        xaml_Release( ptr );
        v = find_value( obj, id );
    }
    if (!v) default_value( obj, id, type, value );
    else
    {
        memcpy( value, v->u.raw, min( type->size, v->type->size ) );
        if (type->kind == XT_OBJECT) { if (*(void **)value) IUnknown_AddRef( *(IUnknown **)value ); }
        else if (type->kind == XT_STRING) WindowsDuplicateString( v->u.str, value );
    }
    LeaveCriticalSection( &xaml_cs );
    TRACE( "%s.%s%s\n", debugstr_w(obj->cls->name), id < PROP_LAST ? debugstr_w(xaml_prop_names[id]) : "custom", v ? "" : " (not set)" );
    return S_OK;
}

HRESULT xaml_put_property( void *iface, UINT id, const struct xaml_type *type, const void *value )
{
    struct xaml_object *obj = xaml_from_iface( iface ), *child;
    struct xaml_value *v, old = {0};

    if (!obj) return E_POINTER;
    TRACE( "%s.%s\n", debugstr_w(obj->cls->name), id < PROP_LAST ? debugstr_w(xaml_prop_names[id]) : "custom" );
    if (type->size > sizeof(v->u.raw)) { FIXME( "too large %s\n", debugstr_w(type->name) ); return E_NOTIMPL; }
    EnterCriticalSection( &xaml_cs );
    if (!(v = find_value( obj, id )))
    {
        if (!(v = calloc( 1, sizeof(*v) ))) { LeaveCriticalSection( &xaml_cs ); return E_OUTOFMEMORY; }
        v->id = id;
        v->next = obj->values;
        obj->values = v;
    }
    else old = *v;
    v->type = type;
    memset( &v->u, 0, sizeof(v->u) );
    memcpy( v->u.raw, value, type->size );
    if (type->kind == XT_OBJECT) { if (v->u.ptr) IUnknown_AddRef( (IUnknown *)v->u.ptr ); }
    else if (type->kind == XT_STRING) WindowsDuplicateString( *(HSTRING *)value, &v->u.str );
    LeaveCriticalSection( &xaml_cs );
    if (old.type) free_value( &old );
    if ((id == PROP_Content || id == PROP_Child) && type->kind == XT_OBJECT && *(void *const *)value &&
        (child = xaml_from_iface( *(void *const *)value ))) child->parent = obj;
    xaml_property_changed( obj, id );
    return S_OK;
}

/* for our own use: any numeric type */
double xaml_get_double( struct xaml_object *obj, UINT id )
{
    const struct xaml_prop *prop = xaml_find_prop( obj->cls, id );
    struct xaml_value *v = find_value( obj, id );
    const struct xaml_type *type = v ? v->type : prop ? &xaml_types[prop->type] : NULL;
    BYTE raw[40];
    if (!type || type->size > sizeof(raw)) return 0;
    xaml_get_property( &obj->inner, id, type, raw );
    if (type->kind == XT_DOUBLE) return *(double *)raw;
    if (type->kind == XT_FLOAT) return *(float *)raw;
    return 0;
}

INT32 xaml_get_int( struct xaml_object *obj, UINT id )
{
    const struct xaml_prop *prop = xaml_find_prop( obj->cls, id );
    BYTE raw[40];
    if (!prop || xaml_types[prop->type].size > sizeof(raw)) return 0;
    xaml_get_property( &obj->inner, id, &xaml_types[prop->type], raw );
    return xaml_types[prop->type].kind == XT_BOOL ? *(boolean *)raw : *(INT32 *)raw;
}

/* not counted */
struct xaml_object *xaml_get_object( struct xaml_object *obj, UINT id )
{
    struct xaml_value *v = find_value( obj, id );
    return v && v->type->kind == XT_OBJECT ? xaml_from_iface( v->u.ptr ) : NULL;
}

void xaml_set( struct xaml_object *obj, UINT id, const void *value )
{
    const struct xaml_prop *prop = xaml_find_prop( obj->cls, id );
    if (prop) xaml_put_property( &obj->inner, id, &xaml_types[prop->type], value );
    else ERR( "%s has no property %u\n", debugstr_w(obj->cls->name), id );
}

/* ==================== dependency properties ==================== */

HRESULT xaml_get_dp( const struct xaml_class *cls, UINT id, void **out )
{
    static struct xaml_object *cache[2048];
    const struct xaml_prop *prop = xaml_find_prop( cls, id );
    struct xaml_object *dp;
    WCHAR name[128];
    UINT attached;

    *out = NULL;
    if (!prop && id < PROP_LAST)
    {
        swprintf( name, ARRAY_SIZE(name), L"%s.%s", wcsrchr( cls->name, '.' ) + 1, xaml_prop_names[id] );
        if ((attached = xaml_prop_id( name ))) id = attached;
    }
    if (id >= ARRAY_SIZE(cache)) return E_FAIL;
    EnterCriticalSection( &xaml_cs );
    if (!(dp = cache[id]) && (dp = object_alloc( &xaml_class_DependencyProperty, FALSE )))
    {
        dp->dp_id = id;
        dp->dp_type = prop ? &xaml_types[prop->type] : NULL;
        cache[id] = dp;
    }
    LeaveCriticalSection( &xaml_cs );
    if (!dp) return E_OUTOFMEMORY;
    *out = xaml_default_iface( dp );
    xaml_AddRef( *out );
    return S_OK;
}

static const struct xaml_type object_type = { XT_OBJECT, sizeof(void *), L"object" };

HRESULT WINAPI IDependencyPropertyStatics_Register( void *iface, HSTRING arg_name, struct xt_TypeName arg_propertyType,
        struct xt_TypeName arg_ownerType, void *arg_typeMetadata, void **result )
{
    const WCHAR *name = WindowsGetStringRawBuffer( arg_name, NULL ), *owner = WindowsGetStringRawBuffer( arg_ownerType.Name, NULL );
    WCHAR *full;
    UINT id;
    HRESULT hr;

    TRACE( "%s.%s\n", debugstr_w(owner), debugstr_w(name) );
    *result = NULL;
    if (custom_count == ARRAY_SIZE(custom_names)) return E_OUTOFMEMORY;
    if (!(full = malloc( (wcslen( owner ) + wcslen( name ) + 2) * sizeof(WCHAR) ))) return E_OUTOFMEMORY;
    wcscpy( full, owner ); wcscat( full, L"." ); wcscat( full, name );
    EnterCriticalSection( &xaml_cs );
    id = PROP_LAST + custom_count;
    custom_names[custom_count++] = full;
    LeaveCriticalSection( &xaml_cs );
    if (SUCCEEDED(hr = xaml_get_dp( &xaml_class_DependencyObject, id, result )) && arg_typeMetadata)
        xaml_put_property( *result, PROP_DefaultValue, &object_type, &arg_typeMetadata );
    return hr;
}

HRESULT WINAPI IDependencyPropertyStatics_RegisterAttached( void *iface, HSTRING arg_name, struct xt_TypeName arg_propertyType,
        struct xt_TypeName arg_ownerType, void *arg_defaultMetadata, void **result )
{
    return IDependencyPropertyStatics_Register( iface, arg_name, arg_propertyType, arg_ownerType, arg_defaultMetadata, result );
}

HRESULT WINAPI IDependencyObject_GetValue( void *iface, void *arg_dp, void **result )
{
    struct xaml_object *obj = from_slot( iface ), *dp = xaml_from_iface( arg_dp ), *meta;
    const struct xaml_type *type;
    const struct xaml_prop *prop;
    struct xaml_value *v;
    BYTE raw[40];
    HRESULT hr;

    *result = NULL;
    if (!dp) return E_INVALIDARG;
    v = find_value( obj, dp->dp_id );
    prop = xaml_find_prop( obj->cls, dp->dp_id );
    type = v ? v->type : prop ? &xaml_types[prop->type] : dp->dp_type;
    if (!type || (!v && dp->dp_id >= PROP_LAST))
    {
        if ((meta = xaml_get_object( dp, PROP_DefaultValue )))
            return xaml_get_property( &meta->inner, PROP_DefaultValue, &object_type, result );
        return S_OK;
    }
    if (FAILED(hr = xaml_get_property( iface, dp->dp_id, type, raw ))) return hr;
    if (type->kind == XT_OBJECT)
    {
        if (!*(void **)raw) return S_OK;
        hr = IUnknown_QueryInterface( *(IUnknown **)raw, &IID_IInspectable, result );
        IUnknown_Release( *(IUnknown **)raw );
        return hr;
    }
    hr = xaml_box( type, raw, (IInspectable **)result );
    if (type->kind == XT_STRING) WindowsDeleteString( *(HSTRING *)raw );
    return hr;
}

HRESULT WINAPI IDependencyObject_SetValue( void *iface, void *arg_dp, void *arg_value )
{
    struct xaml_object *obj = from_slot( iface ), *dp = xaml_from_iface( arg_dp );
    const struct xaml_type *type;
    const struct xaml_prop *prop;
    BYTE raw[40] = {0};
    void *ptr = NULL;
    HRESULT hr;

    if (!dp) return E_INVALIDARG;
    prop = xaml_find_prop( obj->cls, dp->dp_id );
    type = prop ? &xaml_types[prop->type] : dp->dp_type ? dp->dp_type : &object_type;
    if (type->kind == XT_OBJECT)
    {
        if (arg_value && type != &object_type && FAILED(hr = IUnknown_QueryInterface( (IUnknown *)arg_value, &type->iid, &ptr )))
        {
            if (wcscmp( type->name, L"object" )) WARN( "not a %s\n", debugstr_w(type->name) );
        }
        if (!ptr && (ptr = arg_value)) IUnknown_AddRef( (IUnknown *)ptr );
        hr = xaml_put_property( iface, dp->dp_id, type, &ptr );
        if (ptr) IUnknown_Release( (IUnknown *)ptr );
        return hr;
    }
    if (arg_value && FAILED(hr = xaml_unbox( type, arg_value, raw ))) return hr;
    hr = xaml_put_property( iface, dp->dp_id, type, raw );
    if (type->kind == XT_STRING) WindowsDeleteString( *(HSTRING *)raw );
    return hr;
}

HRESULT WINAPI IDependencyObject_ClearValue( void *iface, void *arg_dp )
{
    struct xaml_object *obj = from_slot( iface ), *dp = xaml_from_iface( arg_dp );
    struct xaml_value **p, *v = NULL;
    if (!dp) return E_INVALIDARG;
    EnterCriticalSection( &xaml_cs );
    for (p = &obj->values; *p; p = &(*p)->next) if ((*p)->id == dp->dp_id) { v = *p; *p = v->next; break; }
    LeaveCriticalSection( &xaml_cs );
    if (v) { free_value( v ); free( v ); xaml_property_changed( obj, dp->dp_id ); }
    return S_OK;
}

HRESULT WINAPI IDependencyObject_ReadLocalValue( void *iface, void *arg_dp, void **result )
{
    return IDependencyObject_GetValue( iface, arg_dp, result );
}

HRESULT WINAPI IDependencyObject_GetAnimationBaseValue( void *iface, void *arg_dp, void **result )
{
    return IDependencyObject_GetValue( iface, arg_dp, result );
}

/* ==================== events ==================== */

HRESULT xaml_add_event( void *iface, UINT id, void *handler, void *token )
{
    static INT64 next_token;
    struct xaml_object *obj = from_slot( iface );
    struct xaml_event *e, **p;

    TRACE( "%s.%s\n", debugstr_w(obj->cls->name), debugstr_w(xaml_prop_names[id]) );
    if (token) *(INT64 *)token = 0;
    if (!handler) return E_INVALIDARG;
    if (!(e = calloc( 1, sizeof(*e) ))) return E_OUTOFMEMORY;
    e->id = id;
    e->handler = handler;
    IUnknown_AddRef( e->handler );
    EnterCriticalSection( &xaml_cs );
    e->token = ++next_token;
    if (token) *(INT64 *)token = e->token;
    for (p = &obj->events; *p; p = &(*p)->next) ;
    *p = e;
    LeaveCriticalSection( &xaml_cs );
    return S_OK;
}

HRESULT xaml_remove_event( void *iface, UINT id, INT64 token )
{
    struct xaml_object *obj = from_slot( iface );
    struct xaml_event *e, **p, *found = NULL;
    EnterCriticalSection( &xaml_cs );
    for (p = &obj->events; (e = *p); p = &e->next)
        if (e->id == id && e->token == token) { found = e; *p = e->next; break; }
    LeaveCriticalSection( &xaml_cs );
    if (found) { IUnknown_Release( found->handler ); free( found ); }
    return S_OK;
}

BOOL xaml_has_event( struct xaml_object *obj, UINT id )
{
    struct xaml_event *e;
    BOOL ret = FALSE;
    EnterCriticalSection( &xaml_cs );
    for (e = obj->events; e && !ret; e = e->next) ret = e->id == id;
    LeaveCriticalSection( &xaml_cs );
    return ret;
}

void xaml_fire( struct xaml_object *obj, UINT id, void *sender, void *args )
{
    IUnknown *list[32];
    struct xaml_event *e;
    UINT i, count = 0;

    EnterCriticalSection( &xaml_cs );
    for (e = obj->events; e && count < ARRAY_SIZE(list); e = e->next)
        if (e->id == id) { list[count++] = e->handler; IUnknown_AddRef( e->handler ); }
    LeaveCriticalSection( &xaml_cs );
    for (i = 0; i < count; i++)
    {
        /* every event handler looks like this: Invoke( sender, args ) after the methods of IUnknown */
        typedef HRESULT (WINAPI *invoke_func)( void *, void *, void * );
        HRESULT hr = ((invoke_func)(*(void ***)list[i])[3])( list[i], sender, args );
        if (FAILED(hr)) WARN( "handler of %s.%s returned %#lx\n", debugstr_w(obj->cls->name), debugstr_w(xaml_prop_names[id]), hr );
        IUnknown_Release( list[i] );
    }
}

/* ==================== boxes ==================== */

struct box { const void *const *vtbl; const void *const *value_vtbl; LONG ref; const struct xaml_type *type; BYTE raw[40]; };

static HRESULT WINAPI box_QueryInterface( struct box *box, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &box->type->iid ))
    {
        InterlockedIncrement( &box->ref );
        *out = box;
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI box_AddRef( struct box *box ) { return InterlockedIncrement( &box->ref ); }
static ULONG WINAPI box_Release( struct box *box )
{
    ULONG ref = InterlockedDecrement( &box->ref );
    if (!ref) free( box );
    return ref;
}
static HRESULT WINAPI box_GetRuntimeClassName( struct box *box, HSTRING *name )
{
    WCHAR buffer[256];
    int len = swprintf( buffer, ARRAY_SIZE(buffer), L"Windows.Foundation.IReference`1<%s>", box->type->name );
    return WindowsCreateString( buffer, len, name );
}
static HRESULT WINAPI box_get_Value( struct box *box, void *value ) { memcpy( value, box->raw, box->type->size ); return S_OK; }
static const void *const box_vtbl[] =
{
    box_QueryInterface, box_AddRef, box_Release, xaml_GetIids, box_GetRuntimeClassName, xaml_GetTrustLevel, box_get_Value
};

static IPropertyValueStatics *property_value_statics(void)
{
    static IPropertyValueStatics *statics;
    static const WCHAR name[] = L"Windows.Foundation.PropertyValue";
    HSTRING str;
    if (!statics && SUCCEEDED(WindowsCreateString( name, ARRAY_SIZE(name) - 1, &str )))
    {
        RoGetActivationFactory( str, &IID_IPropertyValueStatics, (void **)&statics );
        WindowsDeleteString( str );
    }
    return statics;
}

HRESULT xaml_box( const struct xaml_type *type, const void *value, IInspectable **out )
{
    IPropertyValueStatics *statics = property_value_statics();
    struct box *box;

    *out = NULL;
    if (!statics) return E_FAIL;
    switch (type->kind)
    {
    case XT_BOOL:   return IPropertyValueStatics_CreateBoolean( statics, *(const boolean *)value, out );
    case XT_INT32:  return IPropertyValueStatics_CreateInt32( statics, *(const INT32 *)value, out );
    case XT_UINT32: return IPropertyValueStatics_CreateUInt32( statics, *(const UINT32 *)value, out );
    case XT_INT64:  return IPropertyValueStatics_CreateInt64( statics, *(const INT64 *)value, out );
    case XT_UINT64: return IPropertyValueStatics_CreateUInt64( statics, *(const UINT64 *)value, out );
    case XT_FLOAT:  return IPropertyValueStatics_CreateSingle( statics, *(const FLOAT *)value, out );
    case XT_DOUBLE: return IPropertyValueStatics_CreateDouble( statics, *(const DOUBLE *)value, out );
    case XT_STRING: return IPropertyValueStatics_CreateString( statics, *(const HSTRING *)value, out );
    default: break;
    }
    if (type->size > sizeof(box->raw)) return E_NOTIMPL;
    if (!(box = calloc( 1, sizeof(*box) ))) return E_OUTOFMEMORY;
    box->vtbl = box_vtbl;
    box->ref = 1;
    box->type = type;
    memcpy( box->raw, value, type->size );
    *out = (IInspectable *)box;
    return S_OK;
}

HRESULT xaml_unbox( const struct xaml_type *type, IInspectable *unk, void *value )
{
    IPropertyValue *pv;
    void *ref;
    HRESULT hr;

    if (type->kind >= XT_ENUM && SUCCEEDED(IInspectable_QueryInterface( unk, &type->iid, &ref )))
    {
        hr = ((HRESULT (WINAPI *)( void *, void * ))(*(void ***)ref)[6])( ref, value );
        IUnknown_Release( (IUnknown *)ref );
        return hr;
    }
    if (FAILED(hr = IInspectable_QueryInterface( unk, &IID_IPropertyValue, (void **)&pv )))
    {
        FIXME( "cannot read a %s\n", debugstr_w(type->name) );
        return hr;
    }
    switch (type->kind)
    {
    case XT_BOOL:   hr = IPropertyValue_GetBoolean( pv, value ); break;
    case XT_ENUM:
    case XT_INT32:  hr = IPropertyValue_GetInt32( pv, value ); break;
    case XT_UINT32: hr = IPropertyValue_GetUInt32( pv, value ); break;
    case XT_INT64:  hr = IPropertyValue_GetInt64( pv, value ); break;
    case XT_UINT64: hr = IPropertyValue_GetUInt64( pv, value ); break;
    case XT_FLOAT:  hr = IPropertyValue_GetSingle( pv, value ); break;
    case XT_DOUBLE:
        if (FAILED(hr = IPropertyValue_GetDouble( pv, value )))
        {
            INT32 i; FLOAT f;
            if (SUCCEEDED(hr = IPropertyValue_GetSingle( pv, &f ))) *(double *)value = f;
            else if (SUCCEEDED(hr = IPropertyValue_GetInt32( pv, &i ))) *(double *)value = i;
        }
        break;
    case XT_STRING: hr = IPropertyValue_GetString( pv, value ); break;
    default:        hr = E_NOTIMPL; break;
    }
    IPropertyValue_Release( pv );
    return hr;
}

/* ==================== collections ==================== */

static void adopt( struct xaml_object *vector, void *item )
{
    struct xaml_object *child = xaml_from_iface( item );
    if (child) child->parent = vector->parent;
    xaml_tree_changed( vector );
}

static HRESULT vector_insert( struct xaml_object *obj, UINT index, void *item )
{
    if (index > obj->item_count) return E_BOUNDS;
    if (obj->item_count == obj->item_size)
    {
        UINT size = max( 8, obj->item_size * 2 );
        void **items = realloc( obj->items, size * sizeof(*items) );
        if (!items) return E_OUTOFMEMORY;
        obj->items = items;
        obj->item_size = size;
    }
    memmove( obj->items + index + 1, obj->items + index, (obj->item_count - index) * sizeof(*obj->items) );
    obj->items[index] = item;
    obj->item_count++;
    if (item) { IUnknown_AddRef( (IUnknown *)item ); adopt( obj, item ); }
    return S_OK;
}

static HRESULT WINAPI vector_GetAt( void *iface, UINT32 index, void **value )
{
    struct xaml_object *obj = from_slot( iface );
    *value = NULL;
    if (index >= obj->item_count) return E_BOUNDS;
    if ((*value = obj->items[index])) IUnknown_AddRef( *(IUnknown **)value );
    return S_OK;
}
static HRESULT WINAPI vector_get_Size( void *iface, UINT32 *value ) { *value = from_slot( iface )->item_count; return S_OK; }
static HRESULT WINAPI vector_GetView( void *iface, void **value )
{
    *value = &from_slot( iface )->slots[3];
    xaml_AddRef( *value );
    return S_OK;
}
static HRESULT WINAPI vector_IndexOf( void *iface, void *item, UINT32 *index, boolean *found )
{
    struct xaml_object *obj = from_slot( iface ), *wanted = xaml_from_iface( item );
    UINT i;
    *index = 0;
    *found = FALSE;
    for (i = 0; i < obj->item_count; i++)
        if (obj->items[i] == item || (wanted && xaml_from_iface( obj->items[i] ) == wanted)) { *index = i; *found = TRUE; break; }
    return S_OK;
}
static HRESULT WINAPI vector_RemoveAt( void *iface, UINT32 index )
{
    struct xaml_object *obj = from_slot( iface ), *child;
    void *item;
    if (index >= obj->item_count) return E_BOUNDS;
    item = obj->items[index];
    memmove( obj->items + index, obj->items + index + 1, (obj->item_count - index - 1) * sizeof(*obj->items) );
    obj->item_count--;
    if ((child = xaml_from_iface( item ))) child->parent = NULL;
    if (item) IUnknown_Release( (IUnknown *)item );
    xaml_tree_changed( obj );
    return S_OK;
}
static HRESULT WINAPI vector_InsertAt( void *iface, UINT32 index, void *item ) { return vector_insert( from_slot( iface ), index, item ); }
static HRESULT WINAPI vector_SetAt( void *iface, UINT32 index, void *item )
{
    HRESULT hr;
    if (index >= from_slot( iface )->item_count) return E_BOUNDS;
    if (FAILED(hr = vector_insert( from_slot( iface ), index, item ))) return hr;
    return vector_RemoveAt( iface, index + 1 );
}
static HRESULT WINAPI vector_Append( void *iface, void *item )
{
    TRACE( "%s %p\n", debugstr_w(from_slot( iface )->cls->name), item );
    return vector_insert( from_slot( iface ), from_slot( iface )->item_count, item );
}
static HRESULT WINAPI vector_RemoveAtEnd( void *iface )
{
    UINT count = from_slot( iface )->item_count;
    return count ? vector_RemoveAt( iface, count - 1 ) : E_BOUNDS;
}
static HRESULT WINAPI vector_Clear( void *iface )
{
    while (from_slot( iface )->item_count) vector_RemoveAtEnd( iface );
    return S_OK;
}
static HRESULT WINAPI vector_GetMany( void *iface, UINT32 start, UINT32 size, void **items, UINT32 *count )
{
    for (*count = 0; *count < size && SUCCEEDED(vector_GetAt( iface, start + *count, &items[*count] )); (*count)++) ;
    return S_OK;
}
static HRESULT WINAPI vector_ReplaceAll( void *iface, UINT32 count, void **items )
{
    UINT i;
    vector_Clear( iface );
    for (i = 0; i < count; i++) vector_Append( iface, items[i] );
    return S_OK;
}
static const void *const vector_vtbl[] =
{
    XAML_IINSPECTABLE_METHODS, vector_GetAt, vector_get_Size, vector_GetView, vector_IndexOf, vector_SetAt, vector_InsertAt,
    vector_RemoveAt, vector_Append, vector_RemoveAtEnd, vector_Clear, vector_GetMany, vector_ReplaceAll
};
static const void *const view_vtbl[] =
{
    XAML_IINSPECTABLE_METHODS, vector_GetAt, vector_get_Size, vector_IndexOf, vector_GetMany
};

struct iterator { const void *const *vtbl; LONG ref; UINT pos; void *vector; GUID iid; };
static HRESULT WINAPI iterator_QueryInterface( struct iterator *it, REFIID iid, void **out )
{
    if (IsEqualGUID( iid, &IID_IUnknown ) || IsEqualGUID( iid, &IID_IInspectable ) ||
        IsEqualGUID( iid, &IID_IAgileObject ) || IsEqualGUID( iid, &it->iid ))
    {
        InterlockedIncrement( &it->ref );
        *out = it;
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}
static ULONG WINAPI iterator_AddRef( struct iterator *it ) { return InterlockedIncrement( &it->ref ); }
static ULONG WINAPI iterator_Release( struct iterator *it )
{
    ULONG ref = InterlockedDecrement( &it->ref );
    if (!ref) { xaml_Release( it->vector ); free( it ); }
    return ref;
}
static HRESULT WINAPI iterator_GetRuntimeClassName( struct iterator *it, HSTRING *name )
{
    return WindowsCreateString( L"Windows.Foundation.Collections.IIterator`1", 42, name );
}
static HRESULT WINAPI iterator_get_Current( struct iterator *it, void **value ) { return vector_GetAt( it->vector, it->pos, value ); }
static HRESULT WINAPI iterator_get_HasCurrent( struct iterator *it, boolean *value )
{
    *value = it->pos < from_slot( it->vector )->item_count;
    return S_OK;
}
static HRESULT WINAPI iterator_MoveNext( struct iterator *it, boolean *value )
{
    if (it->pos < from_slot( it->vector )->item_count) it->pos++;
    return iterator_get_HasCurrent( it, value );
}
static HRESULT WINAPI iterator_GetMany( struct iterator *it, UINT32 size, void **items, UINT32 *count )
{
    vector_GetMany( it->vector, it->pos, size, items, count );
    it->pos += *count;
    return S_OK;
}
static const void *const iterator_vtbl[] =
{
    iterator_QueryInterface, iterator_AddRef, iterator_Release, xaml_GetIids, iterator_GetRuntimeClassName, xaml_GetTrustLevel,
    iterator_get_Current, iterator_get_HasCurrent, iterator_MoveNext, iterator_GetMany
};
static HRESULT WINAPI iterable_First( void *iface, void **out )
{
    struct iterator *it = calloc( 1, sizeof(*it) );
    if (!(*out = it)) return E_OUTOFMEMORY;
    it->vtbl = iterator_vtbl;
    it->ref = 1;
    it->vector = iface;
    it->iid = from_slot( iface )->cls->vector->iterator;
    xaml_AddRef( iface );
    return S_OK;
}
static const void *const iterable_vtbl[] = { XAML_IINSPECTABLE_METHODS, iterable_First };

static HRESULT WINAPI observable_add( void *iface, void *handler, void *token ) { return xaml_add_event( iface, PROP_Content, handler, token ); }
static HRESULT WINAPI observable_remove( void *iface, INT64 token ) { return xaml_remove_event( iface, PROP_Content, token ); }
static const void *const observable_vtbl[] = { XAML_IINSPECTABLE_METHODS, observable_add, observable_remove };

HRESULT xaml_vector_append( struct xaml_object *vector, IInspectable *item )
{
    void *typed;
    HRESULT hr;
    if (!vector->cls->vector) return E_INVALIDARG;
    if (!wcscmp( vector->cls->vector->type->name, L"object" )) { typed = item; IInspectable_AddRef( item ); }
    else if (FAILED(hr = IInspectable_QueryInterface( item, &vector->cls->vector->type->iid, &typed ))) return hr;
    hr = vector_insert( vector, vector->item_count, typed );
    IUnknown_Release( (IUnknown *)typed );
    return hr;
}

/* ==================== panels with a swap chain ==================== */

static HRESULT WINAPI panel_native_SetSwapChain( void *iface, IUnknown *swapchain )
{
    struct xaml_object *obj = from_slot( iface );
    /* The swap chain already presents to the application's window, see dxgi */
    TRACE( "%s swapchain %p\n", debugstr_w(obj->cls->name), swapchain );
    if (swapchain) IUnknown_AddRef( swapchain );
    if (obj->swapchain) IUnknown_Release( obj->swapchain );
    obj->swapchain = swapchain;
    return S_OK;
}
static const void *const panel_native_vtbl[] = { xaml_QueryInterface, xaml_AddRef, xaml_Release, panel_native_SetSwapChain };
