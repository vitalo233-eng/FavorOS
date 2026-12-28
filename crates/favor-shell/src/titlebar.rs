//! Slint-rendered server-side window titlebar (replaces the temporary bitmap font rasterizer).

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::{Color, ComponentHandle, SharedString};

use crate::platform::{init_platform, with_prepared_adapter, LayerWindowAdapter};
use crate::ui::WindowTitleBar;

/// Which circular titlebar control button is hovered or pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TitleBarButton {
    #[default]
    None = 0,
    Minimize = 1,
    Maximize = 2,
    Close = 3,
}

/// Parameters describing one server-side window titlebar snapshot.
#[derive(Debug, Clone)]
pub struct TitleBarParams<'a> {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub title: &'a str,
    pub active: bool,
    pub maximized: bool,
    pub rounded: bool,
    /// The window has one size: no maximize button.
    pub one_size: bool,
    pub hovered: TitleBarButton,
    pub pressed: TitleBarButton,
    pub dark: bool,
    pub accent_rgb: [u8; 3],
}

struct CachedTitleBar {
    adapter: Rc<LayerWindowAdapter>,
    component: WindowTitleBar,
    buf: Vec<PremultipliedRgbaColor>,
}

impl CachedTitleBar {
    fn new() -> Result<Self, String> {
        init_platform()?;
        let adapter = LayerWindowAdapter::new_software(320, 38, 1.0, RepaintBufferType::NewBuffer);
        let component = with_prepared_adapter(adapter.clone(), WindowTitleBar::new)
            .map_err(|e| format!("WindowTitleBar::new failed: {e}"))?;
        component
            .show()
            .map_err(|e| format!("WindowTitleBar::show failed: {e}"))?;
        adapter.sync_initial_geometry(320, 38, 1.0);
        Ok(Self {
            adapter,
            component,
            buf: Vec::new(),
        })
    }

    fn render(&mut self, params: &TitleBarParams<'_>) -> (u32, u32, Vec<u8>) {
        let w = params.width.max(1);
        let h = params.height.max(1);
        let scale = params.scale.clamp(1.0, 3.0);

        self.adapter.set_logical_size_and_scale(w, h, scale);
        let theme = self.component.global::<crate::ui::Theme>();
        theme.set_elements(crate::elements());
        theme.set_text_scale(crate::text());
        self.component.set_dark(params.dark);
        self.component.set_accent(Color::from_rgb_u8(
            params.accent_rgb[0],
            params.accent_rgb[1],
            params.accent_rgb[2],
        ));
        self.component.set_window_title(SharedString::from(params.title));
        self.component.set_active(params.active);
        self.component.set_is_maximized(params.maximized);
        self.component.set_rounded(params.rounded);
        self.component.set_one_size(params.one_size);
        self.component.set_hovered_button(params.hovered as i32);
        self.component.set_pressed_button(params.pressed as i32);

        let (phys_w, phys_h) = self.adapter.physical_size();
        let pixel_count = (phys_w as usize).saturating_mul(phys_h as usize);
        self.buf.clear();
        self.buf.resize(pixel_count, PremultipliedRgbaColor::default());

        self.adapter.request_redraw_now();
        let _ = self
            .adapter
            .render_software_if_needed(&mut self.buf, phys_w as usize);

        let mut rgba = Vec::with_capacity(pixel_count * 4);
        for px in &self.buf {
            rgba.push(px.red);
            rgba.push(px.green);
            rgba.push(px.blue);
            rgba.push(px.alpha);
        }
        (phys_w, phys_h, rgba)
    }
}

thread_local! {
    static TITLEBAR_RENDERER: RefCell<Option<CachedTitleBar>> = const { RefCell::new(None) };
}

/// Renders a FavorOS SSD `WindowTitleBar` via Slint into premultiplied RGBA (`Fourcc::Abgr8888`)
/// bytes, returning `(phys_width, phys_height, pixels)`.
pub fn render_titlebar_rgba(params: &TitleBarParams<'_>) -> Result<(u32, u32, Vec<u8>), String> {
    TITLEBAR_RENDERER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(CachedTitleBar::new()?);
        }
        let renderer = slot
            .as_mut()
            .ok_or_else(|| "titlebar renderer unavailable".to_string())?;
        Ok(renderer.render(params))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_cyrillic_and_latin_titlebars_with_non_empty_pixels() {
        let params = TitleBarParams {
            width: 480,
            height: 38,
            scale: 1.5,
            title: "Параметры — FavorOS",
            active: true,
            maximized: false,
            rounded: true,
            one_size: false,
            hovered: TitleBarButton::Close,
            pressed: TitleBarButton::None,
            dark: true,
            accent_rgb: [0x38, 0xBD, 0xF8],
        };
        let (pw, ph, rgba) = render_titlebar_rgba(&params).expect("render titlebar");
        assert_eq!(pw, 720);
        assert_eq!(ph, 57);
        assert_eq!(rgba.len(), (pw * ph * 4) as usize);
        // Top-left corner pixel (0, 0) should be transparent because of 12 px rounded corners.
        assert_eq!(rgba[3], 0, "rounded top-left corner must be transparent");
        // Center pixel should be opaque titlebar fill.
        let mid = ((ph / 2) * pw + (pw / 2)) as usize * 4;
        assert_eq!(rgba[mid + 3], 255, "center of titlebar must be opaque");
    }
}
