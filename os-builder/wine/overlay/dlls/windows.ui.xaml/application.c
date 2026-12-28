/* Application, Window, layout, input and timers of Windows.UI.Xaml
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
#include "winuser.h"
#include "winreg.h"


WINE_DEFAULT_DEBUG_CHANNEL(xaml);

LOCAL_GUID( IID_core_window_interop, 0x45d64a29, 0xa63e, 0x4cb6, 0xb4, 0x98, 0x57, 0x81, 0xd2, 0x98, 0xcb, 0x4f );

#define WM_XAML_FRAME  (WM_APP + 0x61)
#define WM_XAML_LAYOUT (WM_APP + 0x62)
#define WM_XAML_CALL   (WM_APP + 0x63)

static ICoreWindow *core_window;
static HWND hwnd;
static WNDPROC core_wndproc;
static struct xaml_object *app, *window, *focused, *captured, *hovered;
static IInspectable *launch_args;
static BOOL layout_pending;

IInspectable *xaml_application(void) { return app ? xaml_identity( app ) : NULL; }

void xaml_object_created( struct xaml_object *obj )
{
    if (app || !xaml_is( obj, &xaml_class_Application )) return;
    app = obj;
    IInspectable_AddRef( xaml_identity( obj ) );    /* Application.Current keeps it: nobody else has to */
}

/* ==================== layout ==================== */

static struct xaml_object *vector_child( struct xaml_object *vector, UINT i )
{
    return vector && i < vector->item_count ? xaml_from_iface( vector->items[i] ) : NULL;
}

/* calls func for every child, the bottom one first */
static BOOL for_children( struct xaml_object *obj, BOOL (*func)( struct xaml_object *, void * ), void *arg )
{
    struct xaml_object *child, *vector = xaml_get_object( obj, PROP_Children );
    UINT i;
    if ((child = xaml_get_object( obj, PROP_Content )) && xaml_is( child, &xaml_class_UIElement ) && func( child, arg )) return TRUE;
    if ((child = xaml_get_object( obj, PROP_Child )) && xaml_is( child, &xaml_class_UIElement ) && func( child, arg )) return TRUE;
    if (vector && vector->cls->vector)
        for (i = 0; i < vector->item_count; i++)
            if ((child = vector_child( vector, i )) && func( child, arg )) return TRUE;
    return FALSE;
}

static void arrange( struct xaml_object *obj, const RECT *area );
static BOOL arrange_child( struct xaml_object *obj, void *area ) { arrange( obj, area ); return FALSE; }

static void align( double have, double want, INT32 mode, LONG *start, LONG *end )
{
    double from = *start;
    if (!isfinite( want )) { if (mode != 3) want = 0; else return; }
    if (mode == 1 || mode == 3) from += (have - want) / 2;      /* Center, Stretch */
    if (mode == 2) from += have - want;                         /* Right, Bottom */
    *start = lround( from );
    *end = lround( from + want );
}

static void arrange( struct xaml_object *obj, const RECT *area )
{
    struct xt_Thickness margin = {0};
    RECT rect = *area, old = obj->rect;
    double width, height;

    if (xaml_is( obj, &xaml_class_FrameworkElement ))
    {
        const struct xaml_prop *prop = xaml_find_prop( obj->cls, PROP_Margin );
        if (prop) xaml_get_property( &obj->inner, PROP_Margin, &xaml_types[prop->type], &margin );
        rect.left += margin.Left;
        rect.top += margin.Top;
        rect.right -= margin.Right;
        rect.bottom -= margin.Bottom;
        align( rect.right - rect.left, xaml_get_double( obj, PROP_Width ), xaml_get_int( obj, PROP_HorizontalAlignment ), &rect.left, &rect.right );
        align( rect.bottom - rect.top, xaml_get_double( obj, PROP_Height ), xaml_get_int( obj, PROP_VerticalAlignment ), &rect.top, &rect.bottom );
        if (rect.right < rect.left) rect.right = rect.left;
        if (rect.bottom < rect.top) rect.bottom = rect.top;
        width = rect.right - rect.left;
        height = rect.bottom - rect.top;
        obj->rect = rect;
        xaml_set( obj, PROP_ActualWidth, &width );
        xaml_set( obj, PROP_ActualHeight, &height );
        if (!EqualRect( &rect, &old ) && xaml_has_event( obj, PROP_SizeChanged ))
        {
            struct xaml_object *args = xaml_new( &xaml_class_SizeChangedEventArgs );
            struct xt_Size size;
            if (args)
            {
                size.Width = old.right - old.left; size.Height = old.bottom - old.top;
                xaml_set( args, PROP_PreviousSize, &size );
                size.Width = width; size.Height = height;
                xaml_set( args, PROP_NewSize, &size );
                xaml_fire( obj, PROP_SizeChanged, xaml_identity( obj ), &args->slots[6] );
                xaml_Release( &args->slots[6] );
            }
        }
    }
    else obj->rect = rect;
    for_children( obj, arrange_child, &rect );
}

static BOOL send_loaded( struct xaml_object *obj, void *arg )
{
    struct xaml_object *args;
    if (!obj->loaded)
    {
        obj->loaded = TRUE;
        if (xaml_has_event( obj, PROP_Loaded ) && (args = xaml_new( &xaml_class_RoutedEventArgs )))
        {
            IInspectable *source = xaml_identity( obj );
            xaml_set( args, PROP_OriginalSource, &source );
            xaml_fire( obj, PROP_Loaded, source, &args->slots[6] );
            xaml_Release( &args->slots[6] );
        }
    }
    for_children( obj, send_loaded, NULL );
    if (xaml_has_event( obj, PROP_LayoutUpdated )) xaml_fire( obj, PROP_LayoutUpdated, NULL, NULL );
    return FALSE;
}

static void layout(void)
{
    struct xaml_object *root = window ? xaml_get_object( window, PROP_Content ) : NULL;
    RECT rect;
    layout_pending = FALSE;
    if (!root || !hwnd) return;
    GetClientRect( hwnd, &rect );
    arrange( root, &rect );
    send_loaded( root, NULL );
}

static void request_layout(void)
{
    if (!layout_pending && hwnd) { layout_pending = TRUE; PostMessageW( hwnd, WM_XAML_LAYOUT, 0, 0 ); }
}

void xaml_tree_changed( struct xaml_object *obj ) { request_layout(); }

void xaml_property_changed( struct xaml_object *obj, UINT id )
{
    switch (id)
    {
    case PROP_Content: case PROP_Child: case PROP_Margin: case PROP_Width: case PROP_Height:
    case PROP_HorizontalAlignment: case PROP_VerticalAlignment: case PROP_Visibility:
        if (obj == window || xaml_is( obj, &xaml_class_UIElement )) request_layout();
        break;
    }
}

HRESULT WINAPI IUIElement_Measure( void *iface, struct xt_Size arg_availableSize ) { return S_OK; }
HRESULT WINAPI IUIElement_Arrange( void *iface, struct xt_Rect arg_finalRect ) { return S_OK; }
HRESULT WINAPI IUIElement_InvalidateMeasure( void *iface ) { request_layout(); return S_OK; }
HRESULT WINAPI IUIElement_InvalidateArrange( void *iface ) { request_layout(); return S_OK; }
HRESULT WINAPI IUIElement_UpdateLayout( void *iface ) { layout(); return S_OK; }

struct find { const WCHAR *name; struct xaml_object *found; };
static BOOL find_named( struct xaml_object *obj, void *arg )
{
    struct find *find = arg;
    const struct xaml_prop *prop = xaml_find_prop( obj->cls, PROP_Name );
    HSTRING str = NULL;
    if (prop) xaml_get_property( &obj->inner, PROP_Name, &xaml_types[prop->type], &str );
    if (str && !wcscmp( WindowsGetStringRawBuffer( str, NULL ), find->name )) find->found = obj;
    WindowsDeleteString( str );
    return find->found || for_children( obj, find_named, arg );
}

HRESULT WINAPI IFrameworkElement_FindName( void *iface, HSTRING arg_name, void **result )
{
    struct find find = { WindowsGetStringRawBuffer( arg_name, NULL ) };
    TRACE( "%s\n", debugstr_w(find.name) );
    find_named( xaml_from_iface( iface ), &find );
    if ((*result = find.found ? xaml_identity( find.found ) : NULL)) IUnknown_AddRef( *(IUnknown **)result );
    return S_OK;
}

/* ==================== transforms between elements ==================== */

HRESULT WINAPI IUIElement_TransformToVisual( void *iface, void *arg_visual, void **result )
{
    struct xaml_object *obj = xaml_from_iface( iface ), *to = xaml_from_iface( arg_visual );
    struct xaml_object *transform = xaml_new( &xaml_class_TranslateTransform );
    double x = obj->rect.left - (to ? to->rect.left : 0), y = obj->rect.top - (to ? to->rect.top : 0);
    HRESULT hr;

    *result = NULL;
    if (!transform) return E_OUTOFMEMORY;
    xaml_set( transform, PROP_X, &x );
    xaml_set( transform, PROP_Y, &y );
    hr = IInspectable_QueryInterface( (IInspectable *)&transform->inner, &xaml_class_GeneralTransform.inst[0]->iid, result );
    IInspectable_Release( (IInspectable *)&transform->inner );
    return hr;
}

static void get_offset( void *iface, double *x, double *y )
{
    struct xaml_object *obj = xaml_from_iface( iface );
    *x = *y = 0;
    if (xaml_is( obj, &xaml_class_TranslateTransform )) { *x = xaml_get_double( obj, PROP_X ); *y = xaml_get_double( obj, PROP_Y ); }
    else FIXME( "%s: treated as no transform\n", debugstr_w(obj->cls->name) );
}

HRESULT WINAPI IGeneralTransform_TransformPoint( void *iface, struct xt_Point arg_point, struct xt_Point *result )
{
    double x, y;
    get_offset( iface, &x, &y );
    result->X = arg_point.X + x;
    result->Y = arg_point.Y + y;
    return S_OK;
}

HRESULT WINAPI IGeneralTransform_TryTransform( void *iface, struct xt_Point arg_inPoint, struct xt_Point *arg_outPoint, boolean *result )
{
    *result = TRUE;
    return IGeneralTransform_TransformPoint( iface, arg_inPoint, arg_outPoint );
}

HRESULT WINAPI IGeneralTransform_TransformBounds( void *iface, struct xt_Rect arg_rect, struct xt_Rect *result )
{
    double x, y;
    get_offset( iface, &x, &y );
    *result = arg_rect;
    result->X += x;
    result->Y += y;
    return S_OK;
}

static struct xaml_object *child_at( struct xaml_object *obj, INT32 index, INT32 *count )
{
    struct xaml_object *list[3] = { xaml_get_object( obj, PROP_Content ), xaml_get_object( obj, PROP_Child ) };
    struct xaml_object *vector = xaml_get_object( obj, PROP_Children ), *found = NULL;
    INT32 i, n = 0;
    for (i = 0; i < 2; i++) if (xaml_is( list[i], &xaml_class_UIElement ) && n++ == index) found = list[i];
    if (vector && vector->cls->vector)
    {
        if (index >= n) found = vector_child( vector, index - n );
        n += vector->item_count;
    }
    if (count) *count = n;
    return found;
}

static HRESULT return_object( struct xaml_object *obj, const struct xaml_class *cls, void **result )
{
    *result = NULL;
    return obj ? IInspectable_QueryInterface( xaml_identity( obj ), &cls->inst[0]->iid, result ) : S_OK;
}

HRESULT WINAPI IVisualTreeHelperStatics_GetChild( void *iface, void *arg_reference, INT32 arg_childIndex, void **result )
{
    struct xaml_object *obj = xaml_from_iface( arg_reference );
    return return_object( obj ? child_at( obj, arg_childIndex, NULL ) : NULL, &xaml_class_DependencyObject, result );
}
HRESULT WINAPI IVisualTreeHelperStatics_GetChildrenCount( void *iface, void *arg_reference, INT32 *result )
{
    struct xaml_object *obj = xaml_from_iface( arg_reference );
    *result = 0;
    if (obj) child_at( obj, -1, result );
    return S_OK;
}
HRESULT WINAPI IVisualTreeHelperStatics_GetParent( void *iface, void *arg_reference, void **result )
{
    struct xaml_object *obj = xaml_from_iface( arg_reference );
    return return_object( obj && xaml_is( obj->parent, &xaml_class_DependencyObject ) ? obj->parent : NULL, &xaml_class_DependencyObject, result );
}
HRESULT WINAPI IFrameworkElement_get_Parent( void *iface, void **result )
{
    return IVisualTreeHelperStatics_GetParent( NULL, iface, result );
}

/* ==================== input ==================== */

struct hit { POINT pt; struct xaml_object *found; };
static BOOL hit_test( struct xaml_object *obj, void *arg )
{
    struct hit *hit = arg;
    if (xaml_get_int( obj, PROP_Visibility ) || !xaml_get_int( obj, PROP_IsHitTestVisible )) return FALSE;
    if (PtInRect( &obj->rect, hit->pt )) hit->found = obj;      /* a later one lies above */
    for_children( obj, hit_test, arg );
    return FALSE;
}

static struct xaml_object *hit_element( POINT pt )
{
    struct xaml_object *root = window ? xaml_get_object( window, PROP_Content ) : NULL;
    struct hit hit = { pt };
    if (root) hit_test( root, &hit );
    return hit.found;
}

static struct xaml_object *new_pointer_point( POINT pt, BOOL contact, INT32 kind, INT32 wheel, WPARAM buttons )
{
    struct xaml_object *point = xaml_new( &xaml_class_PointerPoint ), *props = xaml_new( &xaml_class_PointerPointProperties );
    struct xt_Point pos = { pt.x, pt.y };
    boolean on = contact, left = !!(buttons & MK_LBUTTON), right = !!(buttons & MK_RBUTTON), middle = !!(buttons & MK_MBUTTON), yes = TRUE;
    UINT64 time = GetTickCount64() * 1000;
    UINT32 id = 1;
    void *ptr;

    if (!point || !props) return NULL;
    xaml_set( point, PROP_Position, &pos );
    xaml_set( point, PROP_RawPosition, &pos );
    xaml_set( point, PROP_PointerId, &id );
    xaml_set( point, PROP_Timestamp, &time );
    xaml_set( point, PROP_IsInContact, &on );
    xaml_set( props, PROP_IsLeftButtonPressed, &left );
    xaml_set( props, PROP_IsRightButtonPressed, &right );
    xaml_set( props, PROP_IsMiddleButtonPressed, &middle );
    xaml_set( props, PROP_IsPrimary, &yes );
    xaml_set( props, PROP_IsInRange, &yes );
    xaml_set( props, PROP_MouseWheelDelta, &wheel );
    xaml_set( props, PROP_PointerUpdateKind, &kind );
    ptr = &props->slots[6];
    xaml_set( point, PROP_Properties, &ptr );
    xaml_Release( ptr );
    return point;
}

/* sends the event to the element and then to everything around it */
static BOOL bubble( struct xaml_object *obj, UINT id, struct xaml_object *args )
{
    IInspectable *source = xaml_identity( obj );
    xaml_set( args, PROP_OriginalSource, &source );
    for (; obj; obj = obj->parent)
    {
        if (!xaml_has_event( obj, id )) continue;
        xaml_fire( obj, id, xaml_identity( obj ), &args->slots[6] );
        if (xaml_get_int( args, PROP_Handled )) return TRUE;
    }
    return FALSE;
}

static void send_pointer( struct xaml_object *obj, UINT id, POINT pt, BOOL contact, INT32 kind, INT32 wheel, WPARAM buttons )
{
    struct xaml_object *args, *pointer, *point;
    INT32 mouse = 2, mods = 0;
    UINT32 pointer_id = 1;
    boolean on = contact, yes = TRUE;
    void *ptr;

    if (!obj || !(args = xaml_new( &xaml_class_PointerRoutedEventArgs ))) return;
    if ((pointer = xaml_new( &xaml_class_Pointer )))
    {
        xaml_set( pointer, PROP_PointerId, &pointer_id );
        xaml_set( pointer, PROP_PointerDeviceType, &mouse );
        xaml_set( pointer, PROP_IsInContact, &on );
        xaml_set( pointer, PROP_IsInRange, &yes );
        ptr = &pointer->slots[6];
        xaml_set( args, PROP_Pointer, &ptr );
        xaml_Release( ptr );
    }
    if (GetKeyState( VK_CONTROL ) < 0) mods |= 1;
    if (GetKeyState( VK_MENU ) < 0) mods |= 2;
    if (GetKeyState( VK_SHIFT ) < 0) mods |= 4;
    xaml_set( args, PROP_KeyModifiers, &mods );
    if ((point = new_pointer_point( pt, contact, kind, wheel, buttons )))
    {
        static const struct xaml_type type = { XT_OBJECT, sizeof(void *), L"object" };
        ptr = &point->slots[6];
        xaml_put_property( &args->inner, PROP_Position, &type, &ptr );      /* for GetCurrentPoint() */
        xaml_Release( ptr );
    }
    bubble( obj, id, args );
    xaml_Release( &args->slots[6] );
}

HRESULT WINAPI IPointerRoutedEventArgs_GetCurrentPoint( void *iface, void *arg_relativeTo, void **result )
{
    struct xaml_object *args = xaml_from_iface( iface ), *to = xaml_from_iface( arg_relativeTo ), *point, *copy, *props;
    struct xt_Point pos;
    POINT pt;
    void *ptr;

    *result = NULL;
    if (!(point = xaml_get_object( args, PROP_Position ))) return E_FAIL;
    xaml_get_property( &point->inner, PROP_Position, &xaml_types[xaml_find_prop( point->cls, PROP_Position )->type], &pos );
    pt.x = pos.X - (to ? to->rect.left : 0);
    pt.y = pos.Y - (to ? to->rect.top : 0);
    if (!(copy = new_pointer_point( pt, xaml_get_int( point, PROP_IsInContact ), 0, 0, 0 ))) return E_OUTOFMEMORY;
    if ((props = xaml_get_object( point, PROP_Properties ))) { ptr = &props->slots[6]; xaml_set( copy, PROP_Properties, &ptr ); }
    *result = &copy->slots[6];
    return S_OK;
}

HRESULT WINAPI IUIElement_CapturePointer( void *iface, void *arg_value, boolean *result )
{
    captured = xaml_from_iface( iface );
    SetCapture( hwnd );
    *result = TRUE;
    return S_OK;
}
HRESULT WINAPI IUIElement_ReleasePointerCapture( void *iface, void *arg_value )
{
    if (captured == xaml_from_iface( iface )) { captured = NULL; ReleaseCapture(); }
    return S_OK;
}
HRESULT WINAPI IUIElement_ReleasePointerCaptures( void *iface ) { return IUIElement_ReleasePointerCapture( iface, NULL ); }

HRESULT WINAPI IControl_Focus( void *iface, INT32 arg_value, boolean *result )
{
    focused = xaml_from_iface( iface );
    *result = TRUE;
    return S_OK;
}

static BOOL send_key( UINT id, WPARAM vk, LPARAM lp )
{
    struct xaml_object *args, *target = focused ? focused : window ? xaml_get_object( window, PROP_Content ) : NULL;
    struct xt_CorePhysicalKeyStatus status = { LOWORD( lp ), (lp >> 16) & 0xff, !!(lp & (1 << 24)), !!(lp & (1 << 29)), !!(lp & (1 << 30)), !!(lp & (1u << 31)) };
    INT32 key = vk;
    BOOL ret;

    if (!target || !(args = xaml_new( &xaml_class_KeyRoutedEventArgs ))) return FALSE;
    xaml_set( args, PROP_Key, &key );
    xaml_set( args, PROP_OriginalKey, &key );
    xaml_set( args, PROP_KeyStatus, &status );
    ret = bubble( target, id, args );
    xaml_Release( &args->slots[6] );
    return ret;
}

static void send_frame(void)
{
    struct xaml_object *args, *statics = xaml_statics( &xaml_class_CompositionTarget );
    static LARGE_INTEGER start, freq;
    LARGE_INTEGER now;
    INT64 time;

    QueryPerformanceCounter( &now );
    if (!freq.QuadPart) { QueryPerformanceFrequency( &freq ); start = now; }
    if (!xaml_has_event( statics, PROP_Rendering ) || !(args = xaml_new( &xaml_class_RenderingEventArgs ))) return;
    time = (now.QuadPart - start.QuadPart) * 10000000 / freq.QuadPart;
    xaml_set( args, PROP_RenderingTime, &time );
    xaml_fire( statics, PROP_Rendering, NULL, &args->inner );
    xaml_Release( &args->slots[6] );
}

static LONG frame_queued;

static DWORD WINAPI frame_thread( void *arg )
{
    DEVMODEW mode = { .dmSize = sizeof(mode) };
    UINT rate = 60;
    HANDLE timer = CreateWaitableTimerExW( NULL, NULL, 0, TIMER_ALL_ACCESS );
    LARGE_INTEGER due;

    if (EnumDisplaySettingsW( NULL, ENUM_CURRENT_SETTINGS, &mode ) && mode.dmDisplayFrequency >= 30) rate = mode.dmDisplayFrequency;
    for (;;)
    {
        due.QuadPart = -10000000 / (LONGLONG)rate;
        if (timer && SetWaitableTimer( timer, &due, 0, NULL, NULL, FALSE )) WaitForSingleObject( timer, INFINITE );
        else Sleep( 1000 / rate );
        if (!IsWindow( hwnd )) break;
        if (!InterlockedExchange( &frame_queued, 1 )) PostMessageW( hwnd, WM_XAML_FRAME, 0, 0 );
    }
    if (timer) CloseHandle( timer );
    return 0;
}

static LRESULT CALLBACK xaml_wndproc( HWND win, UINT msg, WPARAM wp, LPARAM lp )
{
    POINT pt = { (short)LOWORD( lp ), (short)HIWORD( lp ) };
    struct xaml_object *target;

    switch (msg)
    {
    case WM_XAML_FRAME:
        InterlockedExchange( &frame_queued, 0 );
        send_frame();
        return 0;
    case WM_XAML_CALL:
        ((void (*)( void * ))wp)( (void *)lp );
        return 0;
    case WM_XAML_LAYOUT:
        layout();
        return 0;
    case WM_SIZE:
        if (wp != SIZE_MINIMIZED) request_layout();
        break;
    case WM_MOUSEMOVE:
        target = captured ? captured : hit_element( pt );
        if (target != hovered)
        {
            if (hovered) send_pointer( hovered, PROP_PointerExited, pt, FALSE, 0, 0, wp );
            hovered = target;
            if (target) send_pointer( target, PROP_PointerEntered, pt, FALSE, 0, 0, wp );
        }
        send_pointer( target, PROP_PointerMoved, pt, !!(wp & (MK_LBUTTON | MK_RBUTTON | MK_MBUTTON)), 0, 0, wp );
        break;
    case WM_LBUTTONDOWN: case WM_RBUTTONDOWN: case WM_MBUTTONDOWN:
        send_pointer( captured ? captured : hit_element( pt ), PROP_PointerPressed, pt, TRUE,
                      msg == WM_LBUTTONDOWN ? 1 : msg == WM_RBUTTONDOWN ? 3 : 5, 0, wp );
        break;
    case WM_LBUTTONUP: case WM_RBUTTONUP: case WM_MBUTTONUP:
        target = captured ? captured : hit_element( pt );
        send_pointer( target, PROP_PointerReleased, pt, FALSE, msg == WM_LBUTTONUP ? 2 : msg == WM_RBUTTONUP ? 4 : 6, 0, wp );
        break;
    case WM_MOUSEWHEEL:
        ScreenToClient( win, &pt );
        send_pointer( hit_element( pt ), PROP_PointerWheelChanged, pt, FALSE, 0, GET_WHEEL_DELTA_WPARAM( wp ), GET_KEYSTATE_WPARAM( wp ) );
        break;
    case WM_KEYDOWN: case WM_SYSKEYDOWN:
        send_key( PROP_KeyDown, wp, lp );
        break;
    case WM_KEYUP: case WM_SYSKEYUP:
        send_key( PROP_KeyUp, wp, lp );
        break;
    }
    return CallWindowProcW( core_wndproc, win, msg, wp, lp );
}

HWND xaml_hwnd(void) { return hwnd; }

void xaml_run_on_ui( void (*func)( void * ), void *arg )
{
    if (!hwnd || GetWindowThreadProcessId( hwnd, NULL ) == GetCurrentThreadId()) func( arg );
    else PostMessageW( hwnd, WM_XAML_CALL, (WPARAM)func, (LPARAM)arg );
}

/* ==================== Window ==================== */

/* handler of the core window's events: passes them on to the handlers of Window */
struct forward { const void *const *vtbl; UINT id; };
static HRESULT WINAPI forward_QueryInterface( void *iface, REFIID iid, void **out ) { *out = iface; return S_OK; }
static ULONG WINAPI forward_AddRef( void *iface ) { return 2; }
static ULONG WINAPI forward_Release( void *iface ) { return 1; }
static HRESULT WINAPI forward_Invoke( struct forward *handler, void *sender, void *args )
{
    if (window) xaml_fire( window, handler->id, xaml_identity( window ), args );
    return S_OK;
}
static const void *const forward_vtbl[] = { forward_QueryInterface, forward_AddRef, forward_Release, forward_Invoke };
static struct forward size_changed = { forward_vtbl, PROP_SizeChanged }, window_activated = { forward_vtbl, PROP_Activated },
                      visibility_changed = { forward_vtbl, PROP_VisibilityChanged }, window_closed = { forward_vtbl, PROP_Closed };

static void attach_window( ICoreWindow *cw )
{
    EventRegistrationToken token;
    HANDLE thread;
    void *interop;

    core_window = cw;
    ICoreWindow_AddRef( cw );
    if (SUCCEEDED(ICoreWindow_QueryInterface( cw, &IID_core_window_interop, &interop )))
    {
        ((HRESULT (WINAPI *)( void *, HWND * ))(*(void ***)interop)[3])( interop, &hwnd );
        IUnknown_Release( (IUnknown *)interop );
    }
    ICoreWindow_add_SizeChanged( cw, (void *)&size_changed, &token );
    ICoreWindow_add_Activated( cw, (void *)&window_activated, &token );
    ICoreWindow_add_VisibilityChanged( cw, (void *)&visibility_changed, &token );
    ICoreWindow_add_Closed( cw, (void *)&window_closed, &token );
    window = xaml_new( &xaml_class_Window );
    if (!hwnd) { ERR( "the core window has no handle\n" ); return; }
    core_wndproc = (WNDPROC)SetWindowLongPtrW( hwnd, GWLP_WNDPROC, (LONG_PTR)xaml_wndproc );
    if ((thread = CreateThread( NULL, 0, frame_thread, NULL, 0, NULL ))) CloseHandle( thread );
}

HRESULT WINAPI IWindowStatics_get_Current( void *iface, void **result )
{
    if ((*result = window ? &window->slots[6] : NULL)) xaml_AddRef( *result );
    return S_OK;
}
HRESULT WINAPI IWindow_get_Bounds( void *iface, struct xt_Rect *result ) { return ICoreWindow_get_Bounds( core_window, (Rect *)result ); }
HRESULT WINAPI IWindow_get_Visible( void *iface, boolean *result ) { return ICoreWindow_get_Visible( core_window, result ); }
HRESULT WINAPI IWindow_get_CoreWindow( void *iface, void **result )
{
    *result = core_window;
    ICoreWindow_AddRef( core_window );
    return S_OK;
}
HRESULT WINAPI IWindow_get_Dispatcher( void *iface, void **result ) { return ICoreWindow_get_Dispatcher( core_window, (ICoreDispatcher **)result ); }
HRESULT WINAPI IWindow_Activate( void *iface ) { TRACE( "\n" ); layout(); return ICoreWindow_Activate( core_window ); }
HRESULT WINAPI IWindow_Close( void *iface ) { return ICoreWindow_Close( core_window ); }
HRESULT WINAPI IDependencyObject_get_Dispatcher( void *iface, void **result )
{
    *result = NULL;
    return core_window ? IWindow_get_Dispatcher( iface, result ) : S_OK;
}

/* ==================== Application ==================== */

static const struct xaml_iface *app_overrides(void)
{
    UINT i;
    for (i = 0; i < xaml_class_Application.inst_count; i++)
        if (!strcmp( xaml_class_Application.inst[i]->name, "IApplicationOverrides" )) return xaml_class_Application.inst[i];
    return NULL;
}

/* the application's own class implements these; index: position among the methods of IApplicationOverrides */
static void call_override( UINT index, IUnknown *args )
{
    void *overrides;
    HRESULT hr;
    if (!app || FAILED(IInspectable_QueryInterface( xaml_identity( app ), &app_overrides()->iid, &overrides ))) return;
    hr = ((HRESULT (WINAPI *)( void *, void * ))(*(void ***)overrides)[6 + index])( overrides, args );
    TRACE( "override %u returned %#lx\n", index, hr );
    if (FAILED(hr)) ERR( "override %u of the application failed: %#lx\n", index, hr );
    IUnknown_Release( (IUnknown *)overrides );
}

struct view { IFrameworkView IFrameworkView_iface; IFrameworkViewSource IFrameworkViewSource_iface; IUnknown *callback; };

static HRESULT WINAPI view_QueryInterface( IFrameworkView *iface, REFIID iid, void **out ) { *out = iface; return S_OK; }
static ULONG WINAPI view_AddRef( IFrameworkView *iface ) { return 2; }
static ULONG WINAPI view_Release( IFrameworkView *iface ) { return 1; }
static HRESULT WINAPI view_GetIids( IFrameworkView *iface, ULONG *count, IID **iids ) { *count = 0; *iids = NULL; return S_OK; }
static HRESULT WINAPI view_GetRuntimeClassName( IFrameworkView *iface, HSTRING *name ) { *name = NULL; return S_OK; }
static HRESULT WINAPI view_GetTrustLevel( IFrameworkView *iface, TrustLevel *level ) { *level = BaseTrust; return S_OK; }

static HRESULT WINAPI activated_Invoke( void *iface, void *sender, IUnknown *args )
{
    if (args && !launch_args) IUnknown_QueryInterface( args, &IID_IInspectable, (void **)&launch_args );
    return S_OK;
}
static const void *const activated_vtbl[] = { forward_QueryInterface, forward_AddRef, forward_Release, activated_Invoke };
static struct forward activated_handler = { activated_vtbl };

static HRESULT WINAPI view_Initialize( IFrameworkView *iface, ICoreApplicationView *view )
{
    EventRegistrationToken token;
    return ICoreApplicationView_add_Activated( view, (void *)&activated_handler, &token );
}
static HRESULT WINAPI view_SetWindow( IFrameworkView *iface, ICoreWindow *cw ) { attach_window( cw ); return S_OK; }
static HRESULT WINAPI view_Load( IFrameworkView *iface, HSTRING entry )
{
    struct view *view = CONTAINING_RECORD( iface, struct view, IFrameworkView_iface );
    HRESULT hr = ((HRESULT (WINAPI *)( void *, void * ))(*(void ***)view->callback)[3])( view->callback, NULL );
    if (FAILED(hr)) ERR( "the application was not created: %#lx\n", hr );
    return hr;
}
static HRESULT WINAPI view_Run( IFrameworkView *iface )
{
    static const GUID iid_launch = { 0xfbc93e26, 0xa14a, 0x4b4f, { 0x82, 0xb0, 0x33, 0xbe, 0xd9, 0x20, 0xaf, 0x52 } };
    ICoreDispatcher *dispatcher;
    IUnknown *args = NULL;
    HRESULT hr;

    if (!app) { ERR( "no application object\n" ); return E_FAIL; }
    if (launch_args) IInspectable_QueryInterface( launch_args, &iid_launch, (void **)&args );
    call_override( 1, args );           /* OnLaunched */
    if (args) IUnknown_Release( args );
    if (FAILED(hr = ICoreWindow_get_Dispatcher( core_window, &dispatcher ))) return hr;
    hr = ICoreDispatcher_ProcessEvents( dispatcher, CoreProcessEventsOption_ProcessUntilQuit );
    ICoreDispatcher_Release( dispatcher );
    return hr;
}
static HRESULT WINAPI view_Uninitialize( IFrameworkView *iface ) { return S_OK; }
static const struct IFrameworkViewVtbl view_vtbl =
{
    view_QueryInterface, view_AddRef, view_Release, view_GetIids, view_GetRuntimeClassName, view_GetTrustLevel,
    view_Initialize, view_SetWindow, view_Load, view_Run, view_Uninitialize
};

static HRESULT WINAPI source_CreateView( IFrameworkViewSource *iface, IFrameworkView **out )
{
    *out = &CONTAINING_RECORD( iface, struct view, IFrameworkViewSource_iface )->IFrameworkView_iface;
    return S_OK;
}
static const void *const source_vtbl[] =
{
    view_QueryInterface, view_AddRef, view_Release, view_GetIids, view_GetRuntimeClassName, view_GetTrustLevel, source_CreateView
};

HRESULT WINAPI IApplicationStatics_Start( void *iface, void *arg_callback )
{
    static const WCHAR name[] = L"Windows.ApplicationModel.Core.CoreApplication";
    static struct view view;
    ICoreApplication *core;
    HSTRING str;
    HRESULT hr;

    TRACE( "\n" );
    if (!arg_callback) return E_INVALIDARG;
    view.IFrameworkView_iface.lpVtbl = &view_vtbl;
    view.IFrameworkViewSource_iface.lpVtbl = (void *)source_vtbl;
    view.callback = arg_callback;
    IUnknown_AddRef( view.callback );
    WindowsCreateString( name, ARRAY_SIZE(name) - 1, &str );
    hr = RoGetActivationFactory( str, &IID_ICoreApplication, (void **)&core );
    WindowsDeleteString( str );
    if (FAILED(hr)) return hr;
    hr = ICoreApplication_Run( core, &view.IFrameworkViewSource_iface );
    ICoreApplication_Release( core );
    return hr;
}

HRESULT WINAPI IApplicationStatics_get_Current( void *iface, void **result )
{
    return return_object( app, &xaml_class_Application, result );
}

HRESULT WINAPI IApplication_Exit( void *iface ) { TRACE( "\n" ); ExitProcess( 0 ); return S_OK; }

HRESULT WINAPI IApplicationStatics_LoadComponentWithResourceLocation( void *iface, void *arg_component, void *arg_resourceLocator,
                                                                      INT32 arg_componentResourceLocation )
{
    IUriRuntimeClass *uri;
    HSTRING str = NULL;
    HRESULT hr;

    if (!arg_component || !arg_resourceLocator) return E_INVALIDARG;
    if (FAILED(hr = IUnknown_QueryInterface( (IUnknown *)arg_resourceLocator, &IID_IUriRuntimeClass, (void **)&uri ))) return hr;
    IUriRuntimeClass_get_RawUri( uri, &str );
    IUriRuntimeClass_Release( uri );
    hr = xaml_load( arg_component, WindowsGetStringRawBuffer( str, NULL ) );
    WindowsDeleteString( str );
    return hr;
}

HRESULT WINAPI IApplicationStatics_LoadComponent( void *iface, void *arg_component, void *arg_resourceLocator )
{
    return IApplicationStatics_LoadComponentWithResourceLocation( iface, arg_component, arg_resourceLocator, 0 );
}

/* ==================== timers and animations ==================== */

static void CALLBACK timer_proc( HWND win, UINT msg, UINT_PTR id, DWORD time )
{
    struct xaml_object *timer = (struct xaml_object *)id;
    xaml_fire( timer, PROP_Tick, xaml_identity( timer ), NULL );
}

HRESULT WINAPI IDispatcherTimer_Start( void *iface )
{
    struct xaml_object *timer = xaml_from_iface( iface );
    const struct xaml_prop *prop = xaml_find_prop( timer->cls, PROP_Interval );
    boolean on = TRUE;
    INT64 interval = 0;

    xaml_get_property( iface, PROP_Interval, &xaml_types[prop->type], &interval );
    if (!xaml_get_int( timer, PROP_IsEnabled )) xaml_AddRef( iface );
    xaml_set( timer, PROP_IsEnabled, &on );
    SetTimer( hwnd, (UINT_PTR)timer, max( 1, interval / 10000 ), timer_proc );
    return S_OK;
}

HRESULT WINAPI IDispatcherTimer_Stop( void *iface )
{
    struct xaml_object *timer = xaml_from_iface( iface );
    boolean on = FALSE;
    if (!xaml_get_int( timer, PROP_IsEnabled )) return S_OK;
    KillTimer( hwnd, (UINT_PTR)timer );
    xaml_set( timer, PROP_IsEnabled, &on );
    xaml_Release( iface );
    return S_OK;
}

HRESULT WINAPI IDispatcherTimer_get_IsEnabled( void *iface, boolean *result )
{
    const struct xaml_object *timer = xaml_from_iface( iface );
    const struct xaml_value *v;
    *result = FALSE;
    for (v = timer->values; v; v = v->next) if (v->id == PROP_IsEnabled) *result = *(const boolean *)v->u.raw;
    return S_OK;
}

HRESULT WINAPI IStoryboard_Begin( void *iface )
{
    struct xaml_object *obj = xaml_from_iface( iface );
    FIXME( "animations are finished at once\n" );
    xaml_fire( obj, PROP_Completed, xaml_identity( obj ), NULL );
    return S_OK;
}
HRESULT WINAPI IStoryboard_Stop( void *iface ) { return S_OK; }
HRESULT WINAPI IStoryboardStatics_SetTarget( void *iface, void *arg_timeline, void *arg_target ) { return S_OK; }
