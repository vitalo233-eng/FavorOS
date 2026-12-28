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

#ifndef __WINE_XAML_RUNTIME_H
#define __WINE_XAML_RUNTIME_H

#include "private.h"
#include "roapi.h"
#include "weakreference.h"

#define WIDL_using_Windows_ApplicationModel_Core
#define WIDL_using_Windows_ApplicationModel_Activation
#define WIDL_using_Windows_UI_Core
#include "windows.applicationmodel.activation.h"
#include "windows.applicationmodel.core.h"
#include "windows.ui.core.h"

#define LOCAL_GUID(name, a, b, c, d0, d1, d2, d3, d4, d5, d6, d7) \
    static const GUID name = { a, b, c, { d0, d1, d2, d3, d4, d5, d6, d7 } }

enum xaml_kind { XT_BOOL, XT_INT32, XT_UINT32, XT_INT64, XT_UINT64, XT_FLOAT, XT_DOUBLE, XT_STRING, XT_ENUM, XT_STRUCT, XT_OBJECT };

/* iid: of the interface a pointer of this type points to, or IReference<type> for a value */
struct xaml_type { enum xaml_kind kind; UINT size; const WCHAR *name; GUID iid; const WCHAR *enum_names; };
struct xaml_prop { UINT16 id; UINT16 type; UINT8 writable; };
struct xaml_iface { GUID iid; const void *const *vtbl; const struct xaml_prop *props; UINT prop_count; const char *name; };
struct xaml_vector_ids { GUID vector, view, iterable, iterator, observable; const struct xaml_type *type; BOOL view_only; };
struct xaml_class
{
    const WCHAR *name;
    const struct xaml_class *base;
    const struct xaml_iface *const *inst;
    UINT inst_count;
    const struct xaml_iface *const *stat;
    UINT stat_count;
    const struct xaml_vector_ids *vector;
    BOOL activatable;
};

struct xaml_object;

/* What an interface pointer points to */
struct xaml_slot { const void *const *vtbl; struct xaml_object *obj; };

struct xaml_value
{
    struct xaml_value *next;
    UINT id;
    const struct xaml_type *type;
    union { BYTE raw[40]; void *ptr; HSTRING str; INT64 align; } u;
};

struct xaml_event { struct xaml_event *next; UINT id; INT64 token; IUnknown *handler; BOOL removed; };

struct xaml_object
{
    struct xaml_slot inner;             /* does not delegate to the outer object */
    LONG ref;
    IInspectable *outer;
    const struct xaml_class *cls;
    BOOL is_static;
    struct xaml_value *values;
    struct xaml_event *events;
    struct xaml_weak *weak;
    struct xaml_object *parent;         /* not counted */
    RECT rect;                          /* in the window */
    BOOL loaded;
    UINT dp_id;                         /* DependencyProperty */
    const struct xaml_type *dp_type;
    IUnknown *swapchain;
    void *native;                       /* what the methods of the class keep */
    void (*native_free)( void *native );
    void **items;                       /* collections */
    UINT item_count, item_size;
    UINT slot_count;
    struct xaml_slot slots[1];
};

extern const struct xaml_type xaml_types[];
extern const WCHAR *const xaml_prop_names[];
extern const struct xaml_class *const xaml_classes[];

extern HRESULT WINAPI xaml_QueryInterface( void *iface, REFIID iid, void **out );
extern ULONG WINAPI xaml_AddRef( void *iface );
extern ULONG WINAPI xaml_Release( void *iface );
extern HRESULT WINAPI xaml_GetIids( void *iface, ULONG *count, IID **iids );
extern HRESULT WINAPI xaml_GetRuntimeClassName( void *iface, HSTRING *name );
extern HRESULT WINAPI xaml_GetTrustLevel( void *iface, TrustLevel *level );
#define XAML_IINSPECTABLE_METHODS xaml_QueryInterface, xaml_AddRef, xaml_Release, \
                                  xaml_GetIids, xaml_GetRuntimeClassName, xaml_GetTrustLevel

extern HRESULT xaml_get_property( void *iface, UINT id, const struct xaml_type *type, void *value );
extern HRESULT xaml_put_property( void *iface, UINT id, const struct xaml_type *type, const void *value );
extern HRESULT xaml_add_event( void *iface, UINT id, void *handler, void *token );
extern HRESULT xaml_remove_event( void *iface, UINT id, INT64 token );
extern HRESULT xaml_get_dp( const struct xaml_class *cls, UINT id, void **out );
extern HRESULT xaml_create( const struct xaml_class *cls, void *outer, void **inner, void **out );

/* runtime */
extern struct xaml_object *xaml_from_iface( void *iface );
extern IInspectable *xaml_identity( struct xaml_object *obj );
extern struct xaml_object *xaml_new( const struct xaml_class *cls );
extern struct xaml_object *xaml_statics( const struct xaml_class *cls );
extern const struct xaml_class *xaml_find_class( const WCHAR *name );
extern const struct xaml_prop *xaml_find_prop( const struct xaml_class *cls, UINT id );
extern BOOL xaml_is( const struct xaml_object *obj, const struct xaml_class *cls );
extern UINT xaml_prop_id( const WCHAR *name );
extern BOOL xaml_has_event( struct xaml_object *obj, UINT id );
extern void xaml_fire( struct xaml_object *obj, UINT id, void *sender, void *args );
extern HRESULT xaml_box( const struct xaml_type *type, const void *value, IInspectable **out );
extern HRESULT xaml_unbox( const struct xaml_type *type, IInspectable *box, void *value );
extern HRESULT xaml_vector_append( struct xaml_object *vector, IInspectable *item );
extern double xaml_get_double( struct xaml_object *obj, UINT id );
extern INT32 xaml_get_int( struct xaml_object *obj, UINT id );
extern struct xaml_object *xaml_get_object( struct xaml_object *obj, UINT id );
extern void xaml_set( struct xaml_object *obj, UINT id, const void *value );

extern void *xaml_default_iface( struct xaml_object *obj );
/* a finished operation, or with result NULL and hr E_PENDING one that xaml_async_finish ends */
extern HRESULT xaml_async( const struct xaml_type *type, const struct xaml_type *result_type, HRESULT hr, const void *result, void **out );
extern void xaml_async_finish( void *async, HRESULT hr, const void *result );

/* application */
extern void xaml_run_on_ui( void (*func)( void * ), void *arg );
extern HWND xaml_hwnd(void);
extern void xaml_object_created( struct xaml_object *obj );
extern void xaml_property_changed( struct xaml_object *obj, UINT id );
extern void xaml_tree_changed( struct xaml_object *obj );
extern IInspectable *xaml_application(void);
/* loader */
extern BYTE *pri_load_embedded( const WCHAR *directory, const WCHAR *file, DWORD *size );
HRESULT xaml_load( IInspectable *root, const WCHAR *uri );

#include "generated.h"

#endif
