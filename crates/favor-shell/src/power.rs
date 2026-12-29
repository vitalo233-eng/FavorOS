//! Full-screen modal `PowerMenu` layer (`PowerMenuWindow`) and Linux power action helpers
//! (Lock, Log out, Sleep via `/sys/power/state`, Restart via PID 1 `SIGTERM`, Shutdown via PID 1 `SIGUSR2`).

use std::cell::{Cell, RefCell};
use std::fs;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, SharedString};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;

use crate::gl_layer::GlLayer;
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, LayerWindowAdapter,
};
use crate::topbar::SoftwareFrame;
use crate::ui::{PowerMenuWindow, Theme};

/// Appear/disappear animation duration for `PowerMenu` (200 ms per task 11).
pub const POWER_MENU_ANIM_DURATION: Duration = Duration::from_millis(200);

/// User action chosen from `PowerMenu`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Lock,
    /// Locks, and only the password lets in.
    Lockdown,
    Logout,
    Sleep,
    Hibernate,
    Restart,
    Shutdown,
    Cancel,
}

/// Requests a clean system reboot by sending `SIGTERM` to PID 1 (`favor-init`).
pub fn signal_init_restart() -> io::Result<()> {
    // SAFETY: `libc::kill(1, SIGTERM)` is a standard POSIX syscall; `favor-init` traps
    // `SIGTERM` on PID 1 to unmount filesystems and reboot cleanly.
    let rc = unsafe { libc::kill(1, libc::SIGTERM) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Requests a clean system poweroff by sending `SIGUSR2` to PID 1 (`favor-init`).
pub fn signal_init_shutdown() -> io::Result<()> {
    // SAFETY: `libc::kill(1, SIGUSR2)` is a standard POSIX syscall; `favor-init` traps
    // `SIGUSR2` on PID 1 to unmount filesystems and power off cleanly.
    let rc = unsafe { libc::kill(1, libc::SIGUSR2) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Triggers suspend-to-RAM (`echo mem > /sys/power/state`).
pub fn write_sys_power_mem() -> io::Result<()> {
    fs::write("/sys/power/state", b"mem")
}

/// Hibernation is ready: the kernel supports it and favor-init pointed it at the swap file.
pub fn hibernation_available() -> bool {
    let states = fs::read_to_string("/sys/power/state").unwrap_or_default();
    let resume = fs::read_to_string("/sys/power/resume").unwrap_or_default();
    states.split_whitespace().any(|s| s == "disk") && !resume.trim().is_empty() && resume.trim() != "0:0"
}

/// Hibernates (memory image to the swap file, power off); falls back to suspend-to-RAM.
pub fn hibernate_or_suspend() -> io::Result<()> {
    if hibernation_available() {
        let _ = fs::write("/sys/power/disk", b"shutdown");
        if fs::write("/sys/power/state", b"disk").is_ok() {
            return Ok(());
        }
    }
    write_sys_power_mem()
}

/// Embedded Slint `PowerMenuWindow` layer supporting GPU (FemtoVG) and software rendering.
pub struct PowerMenuLayer {
    component: PowerMenuWindow,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<PowerAction>>>,
    open: bool,
    output_w: u32,
    output_h: u32,
    scale: f32,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
}

impl PowerMenuLayer {
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let output_w = output_w.max(1);
        let output_h = output_h.max(1);
        let scale = sanitize_scale(scale);
        let pw = ((output_w as f32) * scale).round().max(1.0) as u32;
        let ph = ((output_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, output_w, output_h, scale, settings)
    }

    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let output_w = output_w.max(1);
        let output_h = output_h.max(1);
        let scale = sanitize_scale(scale);
        let adapter = LayerWindowAdapter::new_software(
            output_w,
            output_h,
            scale,
            RepaintBufferType::ReusedBuffer,
        );
        Self::finish_init(adapter, output_w, output_h, scale, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &Settings,
    ) -> Result<Self, String> {
        let component = with_prepared_adapter(adapter.clone(), PowerMenuWindow::new)
            .map_err(|e| format!("PowerMenuWindow::new failed: {e}"))?;
        let actions = Rc::new(RefCell::new(Vec::new()));

        macro_rules! bind_cb {
            ($on:ident, $act:expr) => {{
                let q = actions.clone();
                component.$on(move || q.borrow_mut().push($act));
            }};
        }
        bind_cb!(on_lock, PowerAction::Lock);
        bind_cb!(on_lock_down, PowerAction::Lockdown);
        bind_cb!(on_logout, PowerAction::Logout);
        bind_cb!(on_sleep, PowerAction::Sleep);
        bind_cb!(on_hibernate, PowerAction::Hibernate);
        bind_cb!(on_restart, PowerAction::Restart);
        bind_cb!(on_shutdown, PowerAction::Shutdown);
        bind_cb!(on_cancel, PowerAction::Cancel);

        component
            .show()
            .map_err(|e| format!("PowerMenuWindow::show failed: {e}"))?;
        adapter.scale_with_elements();
        adapter.sync_initial_geometry(output_w, output_h, scale);

        let mut layer = Self {
            component,
            adapter,
            actions,
            open: false,
            output_w,
            output_h,
            scale,
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
        };
        layer.apply_settings(settings);
        Ok(layer)
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn resize(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let output_w = output_w.max(1);
        let output_h = output_h.max(1);
        let scale = sanitize_scale(scale);
        let changed = self
            .adapter
            .set_logical_size_and_scale(output_w, output_h, scale);
        self.output_w = output_w;
        self.output_h = output_h;
        self.scale = self.adapter.scale_factor();
        changed
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        favor_ui::apply_language(&settings.locale.language);
        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );
        if self.component.get_user_name().as_str() != settings.session.user_name {
            self.component
                .set_user_name(SharedString::from(settings.session.user_name.as_str()));
        }
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    /// Opens the power menu overlay (`from_lock_screen` hides Lock and Log out). With `lockdown`,
    /// in touch mode, the lock is the one that asks for the password, on the locked screen too.
    pub fn open(&mut self, user_name: &str, from_lock_screen: bool, lockdown: bool) {
        let lockdown = lockdown && self.component.global::<Theme>().get_touch();
        self.component.set_lockdown(lockdown);
        self.open = true;
        self.actions.borrow_mut().clear();
        self.component
            .set_user_name(SharedString::from(user_name));
        self.component.set_show_lock(!from_lock_screen || lockdown);
        self.component.set_show_logout(!from_lock_screen);
        self.component.set_show_hibernate(hibernation_available());
        self.adapter.request_redraw_now();
    }

    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.on_pointer_leave();
            self.actions.borrow_mut().clear();
        }
    }

    pub fn set_progress(&mut self, progress: f32) {
        let p = progress.clamp(0.0, 1.0);
        if (self.component.get_progress() - p).abs() > 0.002 {
            self.component.set_progress(p);
            if self.open {
                self.adapter.request_redraw_now();
            }
        }
    }

    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        if !self.open {
            return;
        }
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    pub fn on_pointer_leave(&self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    pub fn on_pointer_button(&self, evdev_button: u32, pressed: bool) {
        if !self.open {
            return;
        }
        let position = self.last_pointer.get();
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
    }

    pub fn on_key(&self, keysym: u32, pressed: bool) {
        if !self.open || !pressed {
            return;
        }
        if keysym == 0xff1b {
            self.actions.borrow_mut().push(PowerAction::Cancel);
        }
    }

    pub fn take_actions(&self) -> Vec<PowerAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    /// Invokes the corresponding Slint callback on the open `PowerMenuWindow`.
    pub fn invoke_action(&self, action: PowerAction) {
        if !self.open {
            return;
        }
        match action {
            PowerAction::Lock => self.component.invoke_lock(),
            PowerAction::Lockdown => self.component.invoke_lock_down(),
            PowerAction::Logout => self.component.invoke_logout(),
            PowerAction::Sleep => self.component.invoke_sleep(),
            PowerAction::Hibernate => self.component.invoke_hibernate(),
            PowerAction::Restart => self.component.invoke_restart(),
            PowerAction::Shutdown => self.component.invoke_shutdown(),
            PowerAction::Cancel => self.component.invoke_cancel(),
        }
    }

    pub fn needs_redraw(&self) -> bool {
        self.open && self.adapter.needs_redraw()
    }

    pub fn has_active_animations(&self) -> bool {
        self.open && self.adapter.has_active_animations()
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        if !self.open {
            return Ok(None);
        }
        self.adapter.render_gl_if_needed()
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        if !self.open {
            return None;
        }
        let (phys_w, phys_h) = self.adapter.physical_size();
        let pixel_count = (phys_w as usize).saturating_mul(phys_h as usize);
        if self.sw_buf.len() != pixel_count {
            self.sw_buf.clear();
            self.sw_buf
                .resize(pixel_count, PremultipliedRgbaColor::default());
        }
        let damage = self
            .adapter
            .render_software_if_needed(&mut self.sw_buf, phys_w as usize)?;

        self.sw_rgba.clear();
        self.sw_rgba.reserve(pixel_count * 4);
        for px in &self.sw_buf {
            self.sw_rgba.push(px.red);
            self.sw_rgba.push(px.green);
            self.sw_rgba.push(px.blue);
            self.sw_rgba.push(px.alpha);
        }
        Some(SoftwareFrame {
            width: phys_w,
            height: phys_h,
            rgba: &self.sw_rgba,
            damage,
        })
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.1 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::update_timers_and_animations;

    /// Touch mode: "Lockdown" stands where the lock did, on the locked screen too.
    #[test]
    fn lockdown_is_for_a_finger_and_a_password() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.desktop.tablet_mode = true;
        let mut menu = PowerMenuLayer::new_software(400, 860, 1.0, &settings).unwrap();
        for (locked, lockdown, there) in [(false, true, Some(PowerAction::Lockdown)), (false, false, Some(PowerAction::Lock)), (true, true, Some(PowerAction::Lockdown)), (true, false, None)] {
            menu.open("Alex", locked, lockdown);
            menu.set_progress(1.0);
            update_timers_and_animations();
            menu.force_redraw();
            let _ = menu.render_software_if_needed();
            let mut seen = Vec::new();
            for y in (100..780).step_by(40) {
                for x in [130.0, 200.0, 270.0] {
                    menu.on_pointer_motion(x, y as f32);
                    menu.on_pointer_button(0x110, true);
                    menu.on_pointer_button(0x110, false);
                    seen.extend(menu.take_actions());
                }
            }
            let locks: Vec<_> = [PowerAction::Lock, PowerAction::Lockdown].into_iter().filter(|a| seen.contains(a)).collect();
            assert_eq!(locks, there.into_iter().collect::<Vec<_>>(), "locked {locked}, lockdown {lockdown}");
            assert!(seen.contains(&PowerAction::Restart));
        }
    }

    #[test]
    fn power_menu_clicks_select_each_action_and_escape_cancels() {
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        let mut menu = PowerMenuLayer::new_software(1280, 720, 1.0, &settings).expect("create power menu");
        menu.open("Alex", false, true);
        menu.set_progress(1.0);
        update_timers_and_animations();
        assert!(menu.render_software_if_needed().is_some());

        // Scan across the center row (y=360) and verify all 5 distinct power actions are clickable.
        let mut seen = Vec::new();
        for x in (200..1080).step_by(20) {
            menu.on_pointer_motion(x as f32, 360.0);
            menu.on_pointer_button(0x110, true);
            menu.on_pointer_button(0x110, false);
            for act in menu.take_actions() {
                if !seen.contains(&act) {
                    seen.push(act);
                }
            }
        }
        for expected in [
            PowerAction::Lock,
            PowerAction::Logout,
            PowerAction::Sleep,
            PowerAction::Restart,
            PowerAction::Shutdown,
        ] {
            assert!(
                seen.contains(&expected),
                "expected PowerAction::{expected:?} in clickable row, saw {seen:?}"
            );
        }

        // Backdrop click cancels.
        menu.on_pointer_motion(40.0, 40.0);
        menu.on_pointer_button(0x110, true);
        menu.on_pointer_button(0x110, false);
        assert_eq!(menu.take_actions(), vec![PowerAction::Cancel]);

        // Escape key cancels.
        menu.on_key(0xff1b, true);
        assert_eq!(menu.take_actions(), vec![PowerAction::Cancel]);
    }
}
