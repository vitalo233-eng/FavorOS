//! Tablet mode: windows take the whole place between the top bar and the dock, without title
//! bars, and the system is used with gestures, as on an Android tablet. The dock and the top bar
//! stay (tasks/79).
//!
//! The change is one movement that is seen from beginning to end, both ways: a wave of light
//! leaves the tile that was pressed, the windows follow it one after another, the dock grows to
//! the size of a finger. Every window comes back exactly to where it was.

use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

use smithay::{
    backend::renderer::element::Id,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{IsAlive, Logical, Point, Rectangle},
};
use tracing::warn;

use crate::{
    anim::smoothstep,
    decorations::HEADER_BAR_HEIGHT,
    shell::WindowElement,
    state::{Backend, FavorState},
    wm::{WindowLayer, WindowSnapState, WmWindow},
};

/// The wave crosses the screen in this time.
pub const WAVE_DURATION: Duration = Duration::from_millis(750);
/// Turned round on its way the light changes its strength in this time.
const TURN: Duration = Duration::from_millis(140);
/// The first window follows the wave after this time, each next one after `STAGGER`.
const FIRST_WINDOW: Duration = Duration::from_millis(70);
const STAGGER: Duration = Duration::from_millis(40);
/// With many windows the last ones do not wait longer than this.
const LAST_WINDOW: Duration = Duration::from_millis(320);
/// The dock grows in this time.
const DOCK_DURATION: Duration = Duration::from_millis(420);

/// How a window stood before tablet mode took it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Before {
    pub snap: WindowSnapState,
    pub floating: Option<Rectangle<i32, Logical>>,
}

#[derive(Debug, Clone, Copy)]
struct Wave {
    start: Duration,
    /// Centre on the desktop, in logical pixels.
    center: Point<f64, Logical>,
    /// Out of the tile, or back into it.
    opening: bool,
    /// How bright it was when it was turned round on its way; it goes on from there.
    turned: Option<(Duration, f64)>,
}

/// What is drawn of the wave on one monitor, in units of the monitor's height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveSample {
    pub origin: [f32; 2],
    pub radius: f32,
    pub alpha: f32,
}

#[derive(Debug, Default)]
pub struct TabletMode {
    on: bool,
    /// Windows that fill the screen because of the mode.
    held: HashMap<u64, Before>,
    /// Windows still to be taken or let go, and when.
    queue: VecDeque<(Duration, u64)>,
    /// A window whose title bar goes (`true`) or returns with the size change now being made.
    bar_change: Option<(u64, bool)>,
    wave: Option<Wave>,
    wave_id: Option<Id>,
    /// Where the next change starts from: the tile that was pressed.
    from: Option<Point<f64, Logical>>,
    dock: Option<DockGrowth>,
    /// Two programs side by side.
    pub(crate) split: Option<crate::tablet_split::Split>,
    /// The window that takes another place now though it fills its place already.
    pub(crate) refit: Option<u64>,
    /// Everything goes to the dock together: a pair stays a pair.
    pub(crate) all_away: bool,
    /// The half an icon of the dock is held over.
    pub(crate) icon_side: Option<bool>,
    /// Counts the waits for a program being started.
    pub(crate) split_wait: u32,
    pub(crate) hint_tick: Option<Duration>,
}

#[derive(Debug, Clone, Copy)]
struct DockGrowth {
    start: Duration,
    from: u32,
    to: u32,
    shown: u32,
}

impl TabletMode {
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// The window fills the screen because of the mode: it is not moved, resized or restored.
    pub fn holds(&self, id: u64) -> bool {
        self.on && self.held.contains_key(&id)
    }

    /// The window leaves the mode as it is (it becomes a circle at the edge).
    pub(crate) fn let_go(&mut self, id: u64) -> Option<Before> {
        self.queue.retain(|(_, w)| *w != id);
        self.held.remove(&id)
    }

    /// `Some(true)`: the title bar goes with the size change being made, `Some(false)`: it returns.
    pub fn bar_change(&self, id: u64) -> Option<bool> {
        self.bar_change.filter(|(w, _)| *w == id).map(|(_, hides)| hides)
    }

    pub fn is_active(&self) -> bool {
        self.wave.is_some()
            || !self.queue.is_empty()
            || self.dock.is_some()
            || self.split.is_some_and(|s| s.is_active())
            || self.icon_side.is_some()
            || self.hint_tick.is_some()
    }

    /// The size of the dock's icons while it grows or shrinks.
    pub fn dock_icon(&self) -> Option<u32> {
        self.dock.map(|d| d.shown)
    }

    pub fn wave_id(&self) -> Option<&Id> {
        self.wave.and(self.wave_id.as_ref())
    }

    /// The light of a change that begins now. One still on its way turns round where it is.
    fn next_wave(&self, now: Duration, center: Point<f64, Logical>, opening: bool) -> Wave {
        let fresh = Wave { start: now, center, opening, turned: None };
        let Some(old) = self.wave.filter(|w| w.opening != opening) else { return fresh };
        let t = progress(now, old.start, WAVE_DURATION);
        // Any monitor will do: the brightness is the same on all.
        let seen = self.wave_sample(now, Rectangle::from_size((1, 1).into())).map_or(0.0, |s| f64::from(s.alpha));
        // As far from the tile as it is, with as much of the way left as it has gone.
        Wave { start: now.saturating_sub(WAVE_DURATION.mul_f64(1.0 - t)), center: old.center, opening, turned: Some((now, seen)) }
    }

    /// Where windows opened in the mode will stand when it is left.
    pub(crate) fn places_after(&self) -> impl Iterator<Item = (u64, Point<i32, Logical>)> + '_ {
        self.held.iter().filter_map(|(id, b)| Some((*id, b.floating?.loc)))
    }

    /// The wallpaper breathes with the light: nearer while it crosses the screen, then back.
    pub fn wallpaper_zoom(&self, now: Duration) -> f32 {
        let Some(wave) = self.wave else { return 1.0 };
        let t = progress(now, wave.start, WAVE_DURATION);
        // The way back is the same way: turned round, it goes on from where it is.
        let run = if wave.opening { t } else { 1.0 - t };
        let breath = (run * (1.0 - run) * 4.0).powi(2);
        (1.0 + breath * 0.045) as f32
    }

    pub fn wave_sample(&self, now: Duration, monitor: Rectangle<i32, Logical>) -> Option<WaveSample> {
        let wave = self.wave?;
        let t = progress(now, wave.start, WAVE_DURATION);
        if t >= 1.0 || monitor.size.h <= 0 {
            return None;
        }
        let h = f64::from(monitor.size.h);
        let origin = wave.center - monitor.loc.to_f64();
        // As far as the farthest corner, and a little more: it leaves the screen, not fades in it.
        let far_x = origin.x.abs().max((f64::from(monitor.size.w) - origin.x).abs());
        let far_y = origin.y.abs().max((h - origin.y).abs());
        let reach = far_x.hypot(far_y) / h + 0.12;
        // Out: quick at first, slower far away. Back: the same run backwards.
        let run = if wave.opening { t } else { 1.0 - t };
        let radius = (1.0 - (1.0 - run).powf(2.2)) * reach;
        let mut alpha = smoothstep(0.0, 0.10, t) * (1.0 - smoothstep(0.72, 1.0, t));
        if let Some((at, was)) = wave.turned {
            let k = smoothstep(0.0, 1.0, progress(now, at, TURN));
            alpha = was + (alpha - was) * k;
        }
        Some(WaveSample {
            origin: [(origin.x / h) as f32, (origin.y / h) as f32],
            radius: radius as f32,
            alpha: alpha as f32,
        })
    }
}

fn progress(now: Duration, start: Duration, length: Duration) -> f64 {
    (now.saturating_sub(start).as_secs_f64() / length.as_secs_f64()).clamp(0.0, 1.0)
}

/// Ordinary windows of programs fill the screen; dialogs, tool windows, windows of one size and
/// those kept above the others stay as they are.
pub(crate) fn fills_screen(w: &WmWindow) -> bool {
    w.window.alive()
        && w.layer == WindowLayer::Normal
        && w.owner.is_none()
        && w.attached_to.is_none()
        && !w.is_modal
        && !w.skip_taskbar
        && !w.sticky
        && !w.window.fixed_size()
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Tablet mode chosen by the person. The change starts at `from`.
    pub fn set_tablet_mode(&mut self, on: bool) {
        if self.wm.settings.desktop.tablet_mode == on && self.tablet_mode.on == on {
            return;
        }
        self.tablet_mode.from = Some(self.pointer.current_location());
        self.wm.settings.desktop.tablet_mode = on;
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to save tablet mode");
        }
        self.on_shell_settings_changed();
        // Without the built-in shell (tests, another shell) the settings do not reach it.
        self.sync_tablet_mode();
    }

    /// Brings the windows, the light and the dock in line with the setting, however it changed.
    pub fn sync_tablet_mode(&mut self) {
        let on = self.wm.settings.desktop.tablet_mode;
        if self.tablet_mode.on == on || self.is_installer_mode() {
            return;
        }
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled() && !self.is_session_locked() && self.space.outputs().next().is_some();
        self.tablet_mode.on = on;
        self.builtin_shell.one_banner_at_a_time(on);
        self.tour_mode_changed(on);
        if !on {
            self.pin_answered(false);
            self.pin_ends();
        }
        self.osk_tell();

        let (icon, full) = (self.wm.settings.dock_icon(false), self.wm.settings.dock_icon(true));
        self.tablet_mode.dock = animate.then(|| {
            let (from, to) = if on { (icon, full) } else { (full, icon) };
            let from = self.tablet_mode.dock_icon().unwrap_or(from);
            DockGrowth { start: now, from, to, shown: from }
        });
        let from = self.tablet_mode.from.take().unwrap_or_else(|| {
            let geo = self.space.outputs().next().and_then(|o| self.space.output_geometry(o)).unwrap_or_default();
            Point::from((f64::from(geo.loc.x + geo.size.w) * 0.9, f64::from(geo.loc.y) + 40.0))
        });
        self.tablet_mode.wave_id.get_or_insert_with(Id::new);
        self.tablet_mode.wave = animate.then(|| self.tablet_mode.next_wave(now, from, on));

        if !on {
            for (id, snap) in self.tablet_split_ends() {
                if let Some(b) = self.tablet_mode.held.get_mut(&id) {
                    b.snap = snap;
                }
            }
        }

        // From the top of the stack down: what the person looks at moves first.
        let active = self.wm.workspaces.active();
        let ids: Vec<(u64, bool)> = self
            .wm
            .windows
            .iter()
            .rev()
            .filter(|w| if on { fills_screen(w) } else { self.tablet_mode.held.contains_key(&w.id) })
            .map(|w| (w.id, w.workspace == active && !w.minimized))
            .collect();
        self.tablet_mode.queue.clear();
        let mut at = now + FIRST_WINDOW;
        for (id, seen) in ids {
            if animate && seen {
                self.tablet_mode.queue.push_back((at, id));
                at = (at + STAGGER).min(now + LAST_WINDOW);
            } else {
                self.tablet_turn(id);
            }
        }
        self.mark_dirty();
    }

    /// Takes the window into the mode, or lets it go to where it was.
    fn tablet_turn(&mut self, id: u64) {
        if self.tablet_mode.on {
            self.tablet_hold(id);
        } else {
            self.tablet_release(id);
        }
    }

    fn tablet_hold(&mut self, id: u64) {
        let Some(w) = self.wm.window_by_id(id).filter(|w| fills_screen(w)) else { return };
        if self.tablet_mode.held.contains_key(&id) {
            return;
        }
        // Not placed yet: it opens at full size by itself (`tablet_opens`).
        if !w.placed {
            return;
        }
        let before = Before { snap: w.snap_state, floating: w.saved_floating_geo.or(w.saved_fullscreen_geo).or(Some(w.frame_rect())) };
        self.tablet_mode.held.insert(id, before);
        self.tablet_mode.bar_change = Some((id, true));
        let _ = self.wm_maximize_window(id);
        self.tablet_bar_done(id, true);
    }

    fn tablet_release(&mut self, id: u64) {
        let Some(before) = self.tablet_mode.held.remove(&id) else { return };
        if self.wm.window_by_id(id).is_none() {
            return;
        }
        if let Some(w) = self.wm.window_by_id_mut(id) {
            w.saved_floating_geo = before.floating;
        }
        self.tablet_mode.bar_change = Some((id, false));
        let _ = match before.snap {
            WindowSnapState::Floating => self.wm_restore_window(id),
            WindowSnapState::Maximized => self.wm_maximize_window(id),
            WindowSnapState::Snapped(zone) => self.wm_snap_window(id, zone),
        };
        self.tablet_bar_done(id, false);
    }

    /// A window that had left the mode fills the screen again; false when the mode is off.
    pub(crate) fn tablet_takes_back(&mut self, id: u64, was: Before) -> bool {
        if !self.tablet_mode.on {
            return false;
        }
        self.tablet_hold(id);
        match self.tablet_mode.held.get_mut(&id) {
            Some(b) => {
                *b = was;
                true
            }
            None => false,
        }
    }

    /// The title bar goes or returns with the change of size made by `change`.
    pub(crate) fn tablet_bar_goes(&mut self, id: u64, bare: bool, change: impl FnOnce(&mut Self)) {
        self.tablet_mode.bar_change = Some((id, bare));
        change(self);
        self.tablet_bar_done(id, bare);
    }

    /// A fullscreen window did not change size now: its title bar changes here.
    fn tablet_bar_done(&mut self, id: u64, bare: bool) {
        self.tablet_mode.bar_change = None;
        if let Some(w) = self.wm.window_by_id(id).filter(|w| w.bare_after_snapshot.is_none()) {
            w.window.set_bare(bare);
        }
    }

    /// A program opened a window while the mode is on: it is asked for the full size before it is
    /// shown. `natural` is where it would have stood, for the way back. Returns false when the
    /// window opens as usual; `Some` wait is true until the program answers with the new size.
    pub(crate) fn tablet_opens(
        &mut self,
        id: u64,
        window: &WindowElement,
        work_area: Rectangle<i32, Logical>,
        natural: Rectangle<i32, Logical>,
    ) -> Option<bool> {
        if !self.tablet_mode.on || !self.wm.window_by_id(id).is_some_and(fills_screen) {
            return None;
        }
        let known = self.tablet_mode.held.contains_key(&id);
        if !known {
            self.tablet_mode.held.insert(id, Before { snap: WindowSnapState::Floating, floating: Some(natural) });
            window.set_bare(true);
        }
        if let Some(e) = self.wm.window_by_id_mut(id) {
            e.snap_state = WindowSnapState::Maximized;
            e.saved_floating_geo = Some(natural);
        }
        // The free half of a pair is for it.
        if let Some(free) = self.tablet_mode.split.as_mut().and_then(|s| s.ids.iter_mut().find(|i| i.is_none())) {
            *free = Some(id);
        }
        let work_area = self.tablet_half(id, work_area).unwrap_or(work_area);
        if window.0.x11_surface().is_some() {
            crate::shell::x11::request_size(window, work_area.size);
            crate::shell::x11::set_x11_maximized(window, true);
            return Some(false);
        }
        #[allow(irrefutable_let_patterns)]
        if let Some(tl) = window.0.toplevel() {
            if !known {
                tl.with_pending_state(|s| {
                    s.states.set(xdg_toplevel::State::Maximized);
                    s.size = Some(work_area.size);
                });
                tl.send_pending_configure();
                return Some(true);
            }
        }
        Some(false)
    }

    /// Takes the next windows whose time has come, moves the light and the dock on.
    pub fn tick_tablet_mode(&mut self, now: Duration) -> bool {
        if !self.tablet_mode.is_active() {
            return false;
        }
        while self.tablet_mode.queue.front().is_some_and(|(at, _)| *at <= now) {
            if let Some((_, id)) = self.tablet_mode.queue.pop_front() {
                self.tablet_turn(id);
            }
        }
        if let Some(d) = self.tablet_mode.dock {
            let t = progress(now, d.start, DOCK_DURATION);
            let eased = 1.0 - (1.0 - t).powi(3);
            let size = (f64::from(d.from) + (f64::from(d.to) - f64::from(d.from)) * eased).round() as u32;
            self.tablet_mode.dock = (t < 1.0).then_some(DockGrowth { shown: size, ..d });
            if size != d.shown || t >= 1.0 {
                self.apply_dock_icon_size(size);
            }
        }
        if self.tablet_mode.wave.is_some_and(|w| progress(now, w.start, WAVE_DURATION) >= 1.0) {
            self.tablet_mode.wave = None;
        }
        self.wm.tablet_zoom = self.tablet_mode.wallpaper_zoom(now);
        self.wm.tablet_wave = self.tablet_mode.wave_id().cloned().map(|id| {
            let seen = self.space.outputs().filter_map(|o| {
                Some((o.name(), self.tablet_mode.wave_sample(now, self.space.output_geometry(o)?)?))
            });
            (id, seen.collect())
        });
        self.tablet_forget();
        self.mark_dirty();
        true
    }

    /// Windows that are gone.
    fn tablet_forget(&mut self) {
        let wm = &self.wm;
        self.tablet_mode.held.retain(|id, _| wm.window_by_id(*id).is_some());
    }
}

/// Height the title bar takes once the change of tablet mode being made is done.
pub(crate) fn bar_height_after(window: &WindowElement, change: Option<bool>) -> i32 {
    let shown = match change {
        Some(true) => false,
        Some(false) => window.wants_ssd(),
        None => window.is_ssd(),
    };
    if shown {
        HEADER_BAR_HEIGHT
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(opening: bool) -> TabletMode {
        TabletMode {
            wave: Some(Wave { start: Duration::ZERO, center: Point::from((1800.0, 60.0)), opening, turned: None }),
            ..Default::default()
        }
    }

    #[test]
    fn the_wave_leaves_the_tile_and_comes_back_into_it() {
        let screen = Rectangle::from_size((1920, 1080).into());
        let at = |m: &TabletMode, ms| m.wave_sample(Duration::from_millis(ms), screen);
        let out = wave(true);
        let radii: Vec<f32> = [20, 200, 400, 600, 740].iter().map(|ms| at(&out, *ms).unwrap().radius).collect();
        assert!(radii.windows(2).all(|r| r[1] > r[0]), "{radii:?}");
        // Past the farthest corner at the end.
        assert!(radii[4] > (1800f32.hypot(1020.0)) / 1080.0);
        let back = wave(false);
        let radii: Vec<f32> = [20, 200, 400, 600, 740].iter().map(|ms| at(&back, *ms).unwrap().radius).collect();
        assert!(radii.windows(2).all(|r| r[1] < r[0]), "{radii:?}");
        assert!(at(&out, 750).is_none());
        // It appears and goes softly.
        assert!(at(&out, 4).unwrap().alpha < 0.1 && at(&out, 745).unwrap().alpha < 0.05);
        assert!(at(&out, 300).unwrap().alpha > 0.95);
    }

    #[test]
    fn a_wave_turned_on_its_way_goes_back_from_where_it_is() {
        let screen = Rectangle::from_size((1920, 1080).into());
        for turn in [40, 150, 300, 500, 700] {
            let mut m = wave(true);
            let now = Duration::from_millis(10_000 + turn);
            m.wave.as_mut().unwrap().start = Duration::from_millis(10_000);
            let was = m.wave_sample(now, screen).unwrap();
            let was_zoom = m.wallpaper_zoom(now);
            m.wave = Some(m.next_wave(now, Point::from((3.0, 3.0)), false));
            let is = m.wave_sample(now, screen).unwrap();
            assert!((m.wallpaper_zoom(now) - was_zoom).abs() < 0.001);
            assert!((was.radius - is.radius).abs() < 0.01 && (was.alpha - is.alpha).abs() < 0.01, "{turn}: {was:?} -> {is:?}");
            assert_eq!(was.origin, is.origin);
            let later = m.wave_sample(now + Duration::from_millis(turn / 2), screen).unwrap();
            assert!(later.radius < is.radius);
            assert!(m.wave_sample(now + Duration::from_millis(turn + 1), screen).is_none(), "back in the tile");
        }
    }

    #[test]
    fn the_wave_of_one_monitor_reaches_the_next() {
        let m = wave(true);
        let right = Rectangle::new((1920, 0).into(), (2560, 1440).into());
        let s = m.wave_sample(Duration::from_millis(300), right).unwrap();
        assert!(s.origin[0] < 0.0, "its centre is on the first monitor");
        assert!(s.radius > 0.5);
    }

    /// Needs a GPU: `FAVOR_RENDER_NODE=/dev/dri/renderD129 FAVOR_PREVIEW_DIR=dir FAVOR_PICTURE=a.jpg
    /// cargo test -- --ignored wave_frames`. Writes frames of the light, both ways.
    #[test]
    #[ignore]
    fn wave_frames() {
        use smithay::{
            backend::{
                allocator::Fourcc,
                renderer::{gles::GlesTexture, gles::Uniform, Bind, ExportMem, Frame, ImportMem, Offscreen, Renderer},
            },
            utils::{Physical, Size, Transform},
        };
        let node = std::env::var("FAVOR_RENDER_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into());
        let dir = std::path::PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        let picture = image::open(std::env::var("FAVOR_PICTURE").expect("FAVOR_PICTURE")).unwrap();
        let mut gles = crate::headless::open_renderer(&node).expect("open GPU");
        let mut cache = crate::render::ShaderCache::default();
        let shaders = cache.get_or_compile(&mut gles).expect("shaders");
        let size = Size::<i32, Physical>::from((1280, 720));
        let back = picture.resize_exact(1280, 720, image::imageops::FilterType::Triangle).to_rgba8();
        let back = gles.import_memory(&back, Fourcc::Abgr8888, (1280, 720).into(), false).unwrap();
        let screen = Rectangle::from_size((1280, 720).into());
        for opening in [true, false] {
            let m = TabletMode {
                wave: Some(Wave { start: Duration::ZERO, center: Point::from((1130.0, 120.0)), opening, turned: None }),
                ..Default::default()
            };
            for ms in [60, 180, 320, 480, 620] {
                let w = m.wave_sample(Duration::from_millis(ms), screen).unwrap();
                let mut tex: GlesTexture = gles.create_buffer(Fourcc::Abgr8888, (1280, 720).into()).unwrap();
                let mut fb = gles.bind(&mut tex).unwrap();
                let mut frame = gles.render(&mut fb, size, Transform::Normal).unwrap();
                let all = [Rectangle::from_size(size)];
                frame.render_texture_from_to(&back, Rectangle::from_size((1280.0, 720.0).into()), all[0], &all, &[], Transform::Normal, 1.0, None, &[]).unwrap();
                frame
                    .render_pixel_shader_to(
                        &shaders.tablet_wave,
                        Rectangle::from_size((1280.0, 720.0).into()),
                        all[0],
                        (1280, 720).into(),
                        Some(&all),
                        1.0,
                        &[
                            Uniform::new("u_origin", w.origin),
                            Uniform::new("u_color", [0.29f32, 0.56, 1.0]),
                            Uniform::new("u_radius", w.radius),
                            Uniform::new("u_alpha", w.alpha),
                        ],
                    )
                    .unwrap();
                let _ = frame.finish().unwrap();
                let map = gles.copy_framebuffer(&fb, Rectangle::from_size((1280, 720).into()), Fourcc::Abgr8888).unwrap();
                let px = gles.map_texture(&map).unwrap();
                let name = format!("wave-{}-{ms:03}.png", if opening { "in" } else { "out" });
                image::save_buffer(dir.join(name), px, 1280, 720, image::ColorType::Rgba8).unwrap();
            }
        }
    }
}
