//! `favor_gesture_exclusion_v1`: parts of a window where a finger at the left or right edge of the
//! screen belongs to the program and not to "back" of tablet mode, as `systemGestureExclusionRects`
//! of Android. The windows of Android programs use it.

use std::sync::Mutex;

use smithay::{
    reexports::wayland_server::{protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New},
    utils::{Logical, Point},
    wayland::compositor::{get_region_attributes, with_states, RegionAttributes},
};

use crate::state::{Backend, FavorState};

pub mod server {
    #![allow(non_upper_case_globals, non_camel_case_types, unused_imports, missing_docs, clippy::all)]
    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::protocol::*;
    pub mod __interfaces {
        use smithay::reexports::wayland_server::backend as wayland_backend;
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/favor-gesture-exclusion-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/favor-gesture-exclusion-v1.xml");
}

use server::favor_gesture_exclusion_manager_v1::{self, FavorGestureExclusionManagerV1};

#[derive(Default)]
struct Excluded(Mutex<Option<RegionAttributes>>);

pub fn init<BackendData: Backend + 'static>(dh: &DisplayHandle) {
    dh.create_global::<FavorState<BackendData>, FavorGestureExclusionManagerV1, _>(1, ());
}

pub fn exclude(surface: &WlSurface, region: Option<RegionAttributes>) {
    with_states(surface, |states| {
        *states.data_map.get_or_insert_threadsafe(Excluded::default).0.lock().unwrap() = region;
    });
}

/// The program wants touches that begin here for itself.
pub fn is_excluded(surface: &WlSurface, at: Point<f64, Logical>) -> bool {
    with_states(surface, |states| {
        let Some(excluded) = states.data_map.get::<Excluded>() else { return false };
        excluded.0.lock().unwrap().as_ref().is_some_and(|r| r.contains(at.to_i32_floor()))
    })
}

impl<BackendData: Backend + 'static> GlobalDispatch<FavorGestureExclusionManagerV1, ()> for FavorState<BackendData> {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<FavorGestureExclusionManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl<BackendData: Backend + 'static> Dispatch<FavorGestureExclusionManagerV1, ()> for FavorState<BackendData> {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &FavorGestureExclusionManagerV1,
        request: favor_gesture_exclusion_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            favor_gesture_exclusion_manager_v1::Request::SetExclusion { surface, region } => {
                exclude(&surface, region.as_ref().map(get_region_attributes));
            }
            favor_gesture_exclusion_manager_v1::Request::Destroy => {}
        }
    }
}
