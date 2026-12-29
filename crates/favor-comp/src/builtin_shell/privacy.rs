//! Camera and microphone in touch mode (`PrivacyItemController` and `PrivacyDialogControllerV2` of
//! Android 17; Copyright The Android Open Source Project, Apache License 2.0): a use is seen for at
//! least five seconds, a new one is told about, and the list names the programs.

use std::time::{Duration, Instant};

use favor_config::privacy::{Sensors, Usage};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::Texture;
use smithay::output::Output;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::RegistrationToken;
use smithay::utils::{Physical, Point, Transform};

use crate::render::{FavorRenderer, OutputRenderElements};
use crate::shell::WindowRenderElement;
use crate::state::{Backend, FavorState};

/// `TIME_TO_HOLD_INDICATORS`
const HOLD: Duration = Duration::from_secs(5);
/// A use that ended is in the list for so long.
const RECENT: Duration = Duration::from_secs(15);
/// `ongoing_appops_dot_diameter`
const DOT: f64 = 6.0;

#[derive(Debug, Default)]
pub(super) struct Privacy {
    since: [Option<Instant>; 3],
    on: [bool; 3],
    uses: Vec<(Usage, Option<Instant>)>,
    timer: Option<RegistrationToken>,
    /// What is told now.
    pub(super) seen: Sensors,
    dot: Option<(i32, MemoryRenderBuffer)>,
}

impl Privacy {
    /// What to show, whether something new began, and when to look again.
    fn update(&mut self, now: Sensors, uses: Vec<Usage>, at: Instant) -> (Sensors, bool, Option<Duration>) {
        let on = [now.camera, now.microphone, now.screen];
        let (mut new, mut again) = (false, None::<Duration>);
        let mut shown = [false; 3];
        for i in 0..3 {
            if on[i] && !self.on[i] {
                // One that is still in view goes on.
                new |= self.since[i].is_none();
                self.since[i] = Some(at);
            }
            if let Some(since) = self.since[i].filter(|_| !on[i]) {
                match HOLD.checked_sub(at.duration_since(since)).filter(|d| !d.is_zero()) {
                    Some(left) => again = Some(again.map_or(left, |a| a.min(left))),
                    None => self.since[i] = None,
                }
            }
            shown[i] = self.since[i].is_some();
        }
        self.on = on;
        for (u, ended) in &mut self.uses {
            if uses.contains(u) {
                *ended = None;
            } else {
                ended.get_or_insert(at);
            }
        }
        for u in uses {
            if !self.uses.iter().any(|(o, _)| *o == u) {
                self.uses.push((u, None));
            }
        }
        self.uses.retain(|(_, ended)| ended.is_none_or(|e| at.duration_since(e) < RECENT));
        self.seen = Sensors { camera: shown[0], microphone: shown[1], screen: shown[2] };
        (self.seen, new, again)
    }

    /// `filterAndSelect`: of each kind those that go on, or the last one that ended.
    fn listed(&self) -> Vec<(Usage, bool)> {
        ["camera", "microphone", "screen"]
            .iter()
            .flat_map(|kind| {
                let of = || self.uses.iter().filter(|(u, _)| u.sensor == *kind);
                let active: Vec<_> = of().filter(|(_, e)| e.is_none()).map(|(u, _)| (u.clone(), true)).collect();
                if active.is_empty() {
                    of().max_by_key(|(_, e)| *e).map(|(u, _)| (u.clone(), false)).into_iter().collect()
                } else {
                    active
                }
            })
            .collect()
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// What the top bar shows of `now`. With a mouse exactly that; the list is the same.
    pub(super) fn privacy_seen(&mut self, now: Sensors, uses: Vec<Usage>) -> Sensors {
        if let Some(t) = self.builtin_shell.privacy.timer.take() {
            self.handle.remove(t);
        }
        let (seen, new, again) = self.builtin_shell.privacy.update(now, uses, Instant::now());
        if !self.tablet_mode.is_on() {
            self.show_privacy_uses();
            return now;
        }
        if new {
            if let Some(bar) = self.builtin_shell.top_bar_mut() {
                bar.tell_privacy();
            }
        }
        if let Some(d) = again {
            let timer = Timer::from_duration(d + Duration::from_millis(5));
            self.builtin_shell.privacy.timer = self
                .handle
                .insert_source(timer, |_, _, state| {
                    state.builtin_shell.privacy.timer = None;
                    state.sync_panel_signs();
                    TimeoutAction::Drop
                })
                .ok();
        }
        self.show_privacy_uses();
        seen
    }

    fn show_privacy_uses(&mut self) {
        let list: Vec<_> = self.builtin_shell.privacy.listed().into_iter().map(|(u, active)| (!self.windows_of_program(&u.program).is_empty(), u, active)).collect();
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.set_privacy_uses(&list);
        }
    }

    /// The windows of a program known by the name of its file.
    fn windows_of_program(&self, program: &str) -> Vec<u64> {
        if program.is_empty() {
            return Vec::new();
        }
        let runs = |pid: i32| std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|p| p.file_name().is_some_and(|n| n.to_string_lossy().trim_end_matches(" (deleted)") == program));
        self.wm.windows.iter().filter(|w| self.wm_window_pid(&w.window).is_some_and(runs)).map(|w| w.id).collect()
    }

    /// The chip was touched: the list over the quick settings.
    pub(super) fn open_privacy_list(&mut self) {
        if !self.builtin_shell.is_control_center_open() {
            self.open_control_center();
        }
        self.show_privacy_uses();
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.show_privacy_list();
        }
        self.mark_dirty();
    }

    /// "Close this app": its windows are closed, so that it can still ask to save.
    pub fn close_privacy_app(&mut self, program: &str) {
        for id in self.windows_of_program(program) {
            let _ = self.wm_close_window(id);
        }
    }

    /// As if the service told about it.
    #[doc(hidden)]
    pub fn privacy_for_tests(&mut self, now: Sensors, uses: Vec<Usage>) {
        let seen = self.privacy_seen(now, uses);
        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            bar.set_privacy_sensors(seen);
        }
        self.mark_dirty();
    }

    #[doc(hidden)]
    pub fn privacy_list_for_tests(&mut self) {
        self.open_privacy_list();
    }
}

fn dot_picture(size: i32) -> MemoryRenderBuffer {
    let r = f64::from(size) / 2.0;
    let rgba: Vec<u8> = (0..size * size)
        .flat_map(|i| {
            let (x, y) = (f64::from(i % size) + 0.5 - r, f64::from(i / size) + 0.5 - r);
            let a = (r - x.hypot(y) + 0.5).clamp(0.0, 1.0);
            [61.0, 220.0, 132.0, 255.0].map(|c: f64| (c * a).round() as u8)
        })
        .collect();
    MemoryRenderBuffer::from_slice(&rgba, Fourcc::Abgr8888, (size, size), 1, Transform::Normal, None)
}

impl super::BuiltinShell {
    pub(super) fn make_privacy_dot(&mut self, scale: f64) {
        let p = &mut self.privacy;
        if p.seen == Sensors::default() {
            p.dot = None;
            return;
        }
        let size = ((DOT * scale).round() as i32).max(3);
        if p.dot.as_ref().is_none_or(|d| d.0 != size) {
            p.dot = Some((size, dot_picture(size)));
        }
    }

    /// The dot where the top bar is not: over a film, a game and the screen lock.
    pub fn render_privacy_dot<R>(&self, output: &Output, primary: Option<&str>, renderer: &mut R) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.privacy_dot_on || primary.is_some_and(|p| p != output.name()) {
            return None;
        }
        let (size, picture) = self.privacy.dot.as_ref()?;
        let mode = output.current_transform().transform_size(output.current_mode()?.size);
        let scale = output.current_scale().fractional_scale();
        let at: Point<f64, Physical> = (f64::from(mode.w) - 10.0 * scale - f64::from(*size), 17.0 * scale - f64::from(*size) / 2.0).into();
        MemoryRenderBufferRenderElement::from_buffer(renderer, at.to_i32_round::<i32>().to_f64(), picture, None, None, None, Kind::Unspecified).ok().map(OutputRenderElements::Memory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(app: &str) -> Usage {
        Usage { sensor: "microphone".into(), app: app.into(), program: app.into() }
    }

    #[test]
    fn a_short_use_is_seen_for_five_seconds() {
        let (mut p, t) = (Privacy::default(), Instant::now());
        let after = |ms| t + Duration::from_millis(ms);
        let on = Sensors { microphone: true, ..Default::default() };
        assert_eq!(p.update(on, vec![mic("a")], t), (on, true, None));
        assert_eq!(p.update(Sensors::default(), vec![], after(1000)), (on, false, Some(Duration::from_secs(4))));
        assert_eq!(p.listed(), [(mic("a"), false)]);
        // It goes on before the end: nothing new to tell.
        assert_eq!(p.update(on, vec![mic("a")], after(3000)), (on, false, None));
        assert_eq!(p.update(Sensors::default(), vec![], after(9000)), (Sensors::default(), false, None));
        assert_eq!(p.listed(), [(mic("a"), false)]);
        assert_eq!(p.update(on, vec![mic("b")], after(30_000)), (on, true, None));
        assert_eq!(p.listed(), [(mic("b"), true)]);
    }
}
