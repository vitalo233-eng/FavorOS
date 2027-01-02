//! The desktop around the window, over the window's own connection: how the screen is turned, and
//! a request not to dim it while the camera is at work.

use std::ffi::c_void;
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalList, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_registry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::idle_inhibit::zv1::client::{zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1};

#[derive(Default)]
struct Screens {
    /// Number of the global, name, turn.
    list: Vec<(u32, String, u32)>,
}

impl Screens {
    /// How far the content is turned on the panel of the device.
    fn panel(&self) -> u32 {
        self.list.iter().find(|s| built_in(&s.1)).map_or(0, |s| s.2)
    }

    /// Follows all screens there are.
    fn watch(&mut self, globals: &GlobalList, qh: &QueueHandle<Self>) {
        for g in globals.contents().clone_list() {
            if g.interface == wl_output::WlOutput::interface().name && g.version >= 4 {
                self.list.push((g.name, String::new(), 0));
                globals.registry().bind::<wl_output::WlOutput, _, _>(g.name, 4, qh, g.name);
            }
        }
    }
}

pub struct Desk {
    conn: Connection,
    queue: EventQueue<Screens>,
    screens: Screens,
    manager: Option<ZwpIdleInhibitManagerV1>,
    surface: WlSurface,
    awake: Option<ZwpIdleInhibitorV1>,
}

/// A screen that is part of the device: only there the cameras turn together with it.
fn built_in(name: &str) -> bool {
    ["DSI", "eDP", "LVDS"].iter().any(|n| name.starts_with(n))
}

impl Desk {
    /// # Safety
    /// The pointers are the `wl_display` and `wl_surface` of a window that outlives the value.
    pub unsafe fn new(display: *mut c_void, surface: *mut c_void) -> Option<Self> {
        let conn = Connection::from_backend(Backend::from_foreign_display(display as *mut _));
        let (globals, mut queue) = registry_queue_init::<Screens>(&conn).ok()?;
        let qh = queue.handle();
        let mut screens = Screens::default();
        screens.watch(&globals, &qh);
        let manager = globals.bind(&qh, 1..=1, ()).ok();
        let surface = WlSurface::from_id(&conn, ObjectId::from_ptr(WlSurface::interface(), surface as *mut _).ok()?).ok()?;
        queue.roundtrip(&mut screens).ok()?;
        Some(Self { conn, queue, screens, manager, surface, awake: None })
    }

    /// Degrees the content is turned on the panel of the device.
    pub fn turn(&mut self) -> u32 {
        let _ = self.queue.dispatch_pending(&mut self.screens);
        self.screens.panel()
    }

    pub fn awake(&mut self, on: bool) {
        match (on, &self.awake) {
            (true, None) => self.awake = self.manager.as_ref().map(|m| m.create_inhibitor(&self.surface, &self.queue.handle(), ())),
            (false, Some(i)) => {
                i.destroy();
                self.awake = None;
            }
            _ => return,
        }
        let _ = self.conn.flush();
    }
}

impl Dispatch<wl_output::WlOutput, u32> for Screens {
    fn event(s: &mut Self, _: &wl_output::WlOutput, e: wl_output::Event, id: &u32, _: &Connection, _: &QueueHandle<Self>) {
        let Some(me) = s.list.iter_mut().find(|x| x.0 == *id) else { return };
        match e {
            wl_output::Event::Geometry { transform, .. } => {
                if let WEnum::Value(t) = transform {
                    me.2 = (t as u32 % 4) * 90;
                }
            }
            wl_output::Event::Name { name } => me.1 = name,
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Screens {
    fn event(s: &mut Self, r: &wl_registry::WlRegistry, e: wl_registry::Event, _: &GlobalListContents, _: &Connection, qh: &QueueHandle<Self>) {
        match e {
            wl_registry::Event::Global { name, interface, version } if interface == wl_output::WlOutput::interface().name && version >= 4 => {
                s.list.push((name, String::new(), 0));
                r.bind::<wl_output::WlOutput, _, _>(name, 4, qh, name);
            }
            wl_registry::Event::GlobalRemove { name } => s.list.retain(|x| x.0 != name),
            _ => {}
        }
    }
}

macro_rules! silent {
    ($($t:ty),*) => {$(impl Dispatch<$t, ()> for Screens {
        fn event(_: &mut Self, _: &$t, _: <$t as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    })*};
}
silent!(ZwpIdleInhibitManagerV1, ZwpIdleInhibitorV1);

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_panel_of_the_device_counts() {
        assert!(super::built_in("DSI-1") && super::built_in("eDP-1"));
        assert!(!super::built_in("HDMI-A-1") && !super::built_in("DP-2"));
    }
}
