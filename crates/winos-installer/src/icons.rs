//! Crisp vector SVG icons for WiLi OS Installer.

use iced::widget::svg;
use iced::{Color, Element, Length};

fn icon_tinted<'a, M: 'a>(bytes: &'static [u8], size: f32, color: Color) -> Element<'a, M> {
    svg(svg::Handle::from_memory(bytes))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}

pub fn ic_winos_logo<'a, M: 'a>(size: f32) -> Element<'a, M> {
    svg(svg::Handle::from_memory(
        br##"<svg viewBox="0 0 64 64" fill="none" xmlns="http://www.w3.org/2000/svg">
<defs>
  <linearGradient id="g1" x1="6" y1="6" x2="58" y2="58" gradientUnits="userSpaceOnUse">
    <stop offset="0%" stop-color="#38BDF8"/>
    <stop offset="55%" stop-color="#3B82F6"/>
    <stop offset="100%" stop-color="#8B5CF6"/>
  </linearGradient>
</defs>
<rect x="4" y="4" width="56" height="56" rx="16" fill="url(#g1)"/>
<rect x="16" y="16" width="13.5" height="13.5" rx="3.5" fill="white" fill-opacity="0.96"/>
<rect x="34.5" y="16" width="13.5" height="13.5" rx="3.5" fill="white" fill-opacity="0.82"/>
<rect x="16" y="34.5" width="13.5" height="13.5" rx="3.5" fill="white" fill-opacity="0.82"/>
<rect x="34.5" y="34.5" width="13.5" height="13.5" rx="3.5" fill="white" fill-opacity="0.96"/>
</svg>"##,
    ))
    .width(Length::Fixed(size))
    .height(Length::Fixed(size))
    .into()
}

pub fn ic_nvme<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<rect x="2" y="6" width="20" height="12" rx="2.5"/>
<rect x="6" y="9.5" width="4" height="5" rx="0.8"/>
<rect x="12.5" y="9.5" width="4" height="5" rx="0.8"/>
<path d="M2 10H4M2 14H4"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_drive<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<rect x="3" y="5" width="18" height="14" rx="3"/>
<path d="M3 13H21"/>
<circle cx="17" cy="16" r="1" fill="currentColor"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_raid<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<rect x="3" y="4" width="18" height="6" rx="2"/>
<rect x="3" y="14" width="18" height="6" rx="2"/>
<circle cx="7" cy="7" r="1" fill="currentColor"/>
<circle cx="7" cy="17" r="1" fill="currentColor"/>
<path d="M12 10V14"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_bolt<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<path d="M13 2L4 14H12L11 22L20 10H12L13 2Z"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_shield<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<path d="M12 3L4 6.5V12C4 16.8 7.4 20.6 12 22C16.6 20.6 20 16.8 20 12V6.5L12 3Z"/>
<path d="M9 12.2L11.2 14.4L15.5 10"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_check<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<path d="M5 12.5L10 17.5L19.5 7.5"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_warn<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<path d="M12 3L2.5 19.5H21.5L12 3Z"/>
<path d="M12 9.5V14"/>
<circle cx="12" cy="17" r="0.8" fill="currentColor"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_user<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<circle cx="12" cy="8.5" r="4"/>
<path d="M4.5 20C5.8 16.5 8.6 15 12 15C15.4 15 18.2 16.5 19.5 20"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_sun<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<circle cx="12" cy="12" r="4"/>
<path d="M12 2V4.5M12 19.5V22M4.9 4.9L6.7 6.7M17.3 17.3L19.1 19.1M2 12H4.5M19.5 12H22M4.9 19.1L6.7 17.3M17.3 6.7L19.1 4.9"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_moon<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<path d="M20.5 14.5A8.5 8.5 0 1 1 9.5 3.5A6.8 6.8 0 0 0 20.5 14.5Z"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_globe<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<circle cx="12" cy="12" r="9"/>
<path d="M3.5 12H20.5M12 3C14.5 5.5 15.8 8.6 15.8 12C15.8 15.4 14.5 18.5 12 21C9.5 18.5 8.2 15.4 8.2 12C8.2 8.6 9.5 5.5 12 3Z"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_arrow_right<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<path d="M5 12H19M13 6L19 12L13 18"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_arrow_left<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<path d="M19 12H5M11 6L5 12L11 18"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_reboot<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.0" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<path d="M20 12A8 8 0 1 1 17.5 6.2"/>
<path d="M20 4V9H15"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_lock<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<rect x="4.5" y="10.5" width="15" height="10" rx="2.5"/>
<path d="M8 10.5V7.5A4 4 0 0 1 16 7.5V10.5"/>
<circle cx="12" cy="15.5" r="1.2" fill="currentColor"/>
</svg>"##,
        size,
        c,
    )
}

pub fn ic_eye<'a, M: 'a>(size: f32, c: Color) -> Element<'a, M> {
    icon_tinted(
        br##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" xmlns="http://www.w3.org/2000/svg">
<path d="M2.5 12C4.8 7.5 8.1 5.5 12 5.5C15.9 5.5 19.2 7.5 21.5 12C19.2 16.5 15.9 18.5 12 18.5C8.1 18.5 4.8 16.5 2.5 12Z"/>
<circle cx="12" cy="12" r="3"/>
</svg>"##,
        size,
        c,
    )
}
