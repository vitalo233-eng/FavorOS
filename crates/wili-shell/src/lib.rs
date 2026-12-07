//! WiLi built-in shell: Slint UI layers rendered with FemtoVG on the compositor's GPU
//! (with automatic software-renderer fallback when running on Pixman).
//!
//! Each GPU layer owns an EGL context shared with the compositor's GLES renderer and a texture
//! with an FBO. Slint's FemtoVG renderer always draws into framebuffer 0, so the GL loader we
//! hand to Slint wraps `glBindFramebuffer` and redirects 0 to the layer's FBO. The compositor
//! then samples the texture like any other surface.

pub mod apps;
pub mod clock;
pub mod context_menu;
pub mod control;
pub mod desktop;
pub mod dock;
pub mod gl_layer;
pub mod lock;
pub mod notify;
pub mod overview;
pub mod platform;
pub mod power;
pub mod switcher;
pub mod titlebar;
pub mod topbar;

/// Generated Slint components for all shell layers (`ui/shell.slint`).
pub mod ui {
    slint::include_modules!();
}
