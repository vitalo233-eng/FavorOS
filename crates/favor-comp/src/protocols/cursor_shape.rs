use smithay::{
    reexports::wayland_server::DisplayHandle,
    wayland::cursor_shape::CursorShapeManagerState,
};

use crate::state::{Backend, FavorState};

/// Register the `wp_cursor_shape_manager_v1` global (allowed for all clients).
pub fn init_cursor_shape<BackendData: Backend + 'static>(
    dh: &DisplayHandle,
) -> CursorShapeManagerState {
    CursorShapeManagerState::new::<FavorState<BackendData>>(dh)
}
