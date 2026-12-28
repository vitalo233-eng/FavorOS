//! `favor_embed_v1`: one client's surface shown inside another client's window.
//!
//! Wine needs it for child windows whose top-level window belongs to another process (Edge
//! WebView2 in the Xbox app, plug-ins, out-of-process renderers): on X11 every window is
//! global, on Wayland a client can only nest its own surfaces. The owner of the top-level
//! exports its surface under a name; the drawing process puts its own role-less surface inside
//! it. Embedded surfaces are drawn above the parent and never take input (the parent's client
//! gets it and Wine forwards it to the right window).

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use smithay::{
    backend::renderer::{
        element::{
            surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
            Kind,
        },
        ImportAll, Renderer,
    },
    desktop::utils::send_frames_surface_tree,
    output::Output,
    reexports::wayland_server::{
        backend::GlobalId, protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle,
        GlobalDispatch, New, Resource, Weak,
    },
    utils::{Logical, Physical, Point, Scale},
    wayland::compositor::{self, SurfaceData},
};

use crate::state::{Backend, FavorState};

pub mod server {
    #![allow(non_upper_case_globals, non_camel_case_types, unused_imports, missing_docs, clippy::all)]
    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::protocol::*;
    pub mod __interfaces {
        use smithay::reexports::wayland_server::backend as wayland_backend;
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/favor-embed-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/favor-embed-v1.xml");
}

use server::{
    favor_embed_export_v1::{self, FavorEmbedExportV1},
    favor_embed_manager_v1::{self, FavorEmbedManagerV1},
    favor_embedded_surface_v1::{self, FavorEmbeddedSurfaceV1},
};

struct Embedded {
    child: Weak<WlSurface>,
    parent_name: String,
    pos: Point<i32, Logical>,
    z: i32,
    seq: u64,
}

#[derive(Default)]
struct Registry {
    exports: HashMap<String, Weak<WlSurface>>,
    embedded: Vec<Embedded>,
    next_seq: u64,
}

impl Registry {
    fn prune(&mut self) {
        self.exports.retain(|_, s| s.upgrade().is_ok());
        self.embedded.retain(|e| e.child.upgrade().is_ok());
    }

    /// Embedded surfaces of `parent`, bottom first.
    fn children_of(&self, parent: &WlSurface) -> Vec<(WlSurface, Point<i32, Logical>)> {
        let names: Vec<&String> = self
            .exports
            .iter()
            .filter(|(_, s)| s.upgrade().is_ok_and(|s| &s == parent))
            .map(|(n, _)| n)
            .collect();
        if names.is_empty() {
            return Vec::new();
        }
        let mut list: Vec<&Embedded> = self.embedded.iter().filter(|e| names.contains(&&e.parent_name)).collect();
        list.sort_by_key(|e| (e.z, e.seq));
        list.iter().filter_map(|e| e.child.upgrade().ok().map(|c| (c, e.pos))).collect()
    }
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

/// Owns the global.
#[derive(Debug)]
pub struct EmbedState {
    _global: GlobalId,
}

impl EmbedState {
    pub fn new<BackendData: Backend + 'static>(dh: &DisplayHandle) -> Self {
        Self { _global: dh.create_global::<FavorState<BackendData>, FavorEmbedManagerV1, _>(1, ()) }
    }
}

/// True if `surface` is shown inside another client's window (its commits need a redraw).
pub fn is_embedded(surface: &WlSurface) -> bool {
    let reg = REGISTRY.lock().unwrap();
    reg.embedded.iter().any(|e| e.child.upgrade().is_ok_and(|c| &c == surface))
}

/// Render elements of the surfaces embedded in `parent`, topmost first (smithay's order),
/// `location` being where the parent surface's origin is drawn.
pub fn render_elements<R>(
    renderer: &mut R,
    parent: &WlSurface,
    location: Point<i32, Physical>,
    scale: Scale<f64>,
    alpha: f32,
) -> Vec<WaylandSurfaceRenderElement<R>>
where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let children = REGISTRY.lock().unwrap().children_of(parent);
    let mut out = Vec::new();
    for (child, pos) in children.into_iter().rev() {
        let loc = location + pos.to_physical_precise_round(scale);
        out.extend(render_elements_from_surface_tree(renderer, &child, loc, scale, alpha, Kind::Unspecified));
    }
    out
}

/// Frame callbacks for the surfaces embedded in `parent` (sent with the parent's).
pub fn send_frames<T, F>(parent: &WlSurface, output: &Output, time: T, throttle: Option<Duration>, primary: F)
where
    T: Into<Duration>,
    F: FnMut(&WlSurface, &SurfaceData) -> Option<Output> + Copy,
{
    let children = REGISTRY.lock().unwrap().children_of(parent);
    let time = time.into();
    for (child, _) in children {
        send_frames_surface_tree(&child, output, time, throttle, primary);
    }
}

impl<BackendData: Backend + 'static> GlobalDispatch<FavorEmbedManagerV1, ()> for FavorState<BackendData> {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<FavorEmbedManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl<BackendData: Backend + 'static> Dispatch<FavorEmbedManagerV1, ()> for FavorState<BackendData> {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &FavorEmbedManagerV1,
        request: favor_embed_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            favor_embed_manager_v1::Request::Export { id, surface, name } => {
                data_init.init(id, (name.clone(), surface.downgrade()));
                let mut reg = REGISTRY.lock().unwrap();
                reg.prune();
                reg.exports.insert(name, surface.downgrade());
                drop(reg);
                state.mark_dirty();
            }
            favor_embed_manager_v1::Request::GetEmbeddedSurface { id, surface, parent_name } => {
                if compositor::get_role(&surface).is_some() {
                    surface.post_error(0u32, "favor_embed: surface already has a role");
                    return;
                }
                let mut reg = REGISTRY.lock().unwrap();
                reg.prune();
                let seq = reg.next_seq;
                reg.next_seq += 1;
                reg.embedded.push(Embedded {
                    child: surface.downgrade(),
                    parent_name,
                    pos: (0, 0).into(),
                    z: 0,
                    seq,
                });
                drop(reg);
                data_init.init(id, surface.downgrade());
                state.mark_dirty();
            }
            favor_embed_manager_v1::Request::Destroy => {}
        }
    }
}

impl<BackendData: Backend + 'static> Dispatch<FavorEmbedExportV1, (String, Weak<WlSurface>)> for FavorState<BackendData> {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &FavorEmbedExportV1,
        request: favor_embed_export_v1::Request,
        (name, surface): &(String, Weak<WlSurface>),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let favor_embed_export_v1::Request::Destroy = request;
        let mut reg = REGISTRY.lock().unwrap();
        // Only if it was not replaced by a newer export under the same name.
        if reg.exports.get(name) == Some(surface) {
            reg.exports.remove(name);
        }
        drop(reg);
        state.mark_dirty();
    }
}

impl<BackendData: Backend + 'static> Dispatch<FavorEmbeddedSurfaceV1, Weak<WlSurface>> for FavorState<BackendData> {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &FavorEmbeddedSurfaceV1,
        request: favor_embedded_surface_v1::Request,
        child: &Weak<WlSurface>,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut reg = REGISTRY.lock().unwrap();
        let entry = reg.embedded.iter_mut().find(|e| &e.child == child);
        match request {
            favor_embedded_surface_v1::Request::SetPosition { x, y } => {
                if let Some(e) = entry {
                    e.pos = (x, y).into();
                }
            }
            favor_embedded_surface_v1::Request::SetZ { z } => {
                if let Some(e) = entry {
                    e.z = z;
                }
            }
            favor_embedded_surface_v1::Request::Destroy => {
                reg.embedded.retain(|e| &e.child != child);
            }
        }
        drop(reg);
        state.mark_dirty();
    }
}
