//! Handcrafted vector SVG icons for WiLi OS Shell.
//!
//! Includes two families:
//! 1. Rich macOS/Windows-inspired layered squircle icons (Dock, Launcher, Explorer).
//! 2. Minimal monochrome 16px symbols (GNOME Top Bar, Sidebar, Headerbar, Control Center).

use crate::store::AppIconKind;
use iced::widget::svg;
use iced::{Color, Length};

fn svg_colored<'a>(bytes: &'static [u8], size: f32) -> svg::Svg<'a> {
    svg(svg::Handle::from_memory(bytes))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
}

fn svg_mono<'a>(bytes: &'static [u8], size: f32, color: Color) -> svg::Svg<'a> {
    svg(svg::Handle::from_memory(bytes))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_, _| svg::Style { color: Some(color) })
}

// ---------- Rich Squircle App Icons (Dock & Launcher) ----------

pub fn app_launcher<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#38BDF8"/>
      <stop offset="52%" stop-color="#6366F1"/>
      <stop offset="100%" stop-color="#A855F7"/>
    </linearGradient>
  </defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <rect x="2.5" y="2.5" width="59" height="59" rx="14.5" fill="none" stroke="#FFFFFF" stroke-opacity="0.28" stroke-width="1.2"/>
  <rect x="16" y="16" width="13" height="13" rx="3.5" fill="#FFFFFF" fill-opacity="0.95"/>
  <rect x="35" y="16" width="13" height="13" rx="3.5" fill="#FFFFFF" fill-opacity="0.78"/>
  <rect x="16" y="35" width="13" height="13" rx="3.5" fill="#FFFFFF" fill-opacity="0.78"/>
  <rect x="35" y="35" width="13" height="13" rx="3.5" fill="#FFFFFF" fill-opacity="0.95"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn app_explorer<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#3B82F6"/>
      <stop offset="100%" stop-color="#1D4ED8"/>
    </linearGradient>
    <linearGradient id="fl" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#BAE6FD"/>
      <stop offset="100%" stop-color="#38BDF8"/>
    </linearGradient>
  </defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#bg)"/>
  <rect x="2.5" y="2.5" width="59" height="59" rx="14.5" fill="none" stroke="#FFFFFF" stroke-opacity="0.28" stroke-width="1.2"/>
  <path d="M13 21 C13 18 15 16 18 16 L26 16 L30 20 L46 20 C49 20 51 22 51 25 L51 44 C51 47 49 49 46 49 L18 49 C15 49 13 47 13 44 Z" fill="#1E3A8A" fill-opacity="0.55"/>
  <rect x="13" y="23" width="38" height="25" rx="5" fill="url(#fl)"/>
  <rect x="19" y="29" width="26" height="3" rx="1.5" fill="#FFFFFF" fill-opacity="0.65"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn app_terminal<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="tg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#1E293B"/>
      <stop offset="100%" stop-color="#0B1120"/>
    </linearGradient>
  </defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#tg)"/>
  <rect x="2.5" y="2.5" width="59" height="59" rx="14.5" fill="none" stroke="#38BDF8" stroke-opacity="0.35" stroke-width="1.2"/>
  <path d="M18 24 L29 32 L18 40" fill="none" stroke="#38BDF8" stroke-width="4.2" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="33" y1="40" x2="46" y2="40" stroke="#F8FAFC" stroke-width="4.2" stroke-linecap="round"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn app_run<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="rg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#6366F1"/>
      <stop offset="100%" stop-color="#4338CA"/>
    </linearGradient>
  </defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#rg)"/>
  <rect x="2.5" y="2.5" width="59" height="59" rx="14.5" fill="none" stroke="#FFFFFF" stroke-opacity="0.28" stroke-width="1.2"/>
  <polygon points="24,19 47,32 24,45" fill="#FFFFFF"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn app_monitor<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="mg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#10B981"/>
      <stop offset="100%" stop-color="#0F766E"/>
    </linearGradient>
  </defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#mg)"/>
  <rect x="2.5" y="2.5" width="59" height="59" rx="14.5" fill="none" stroke="#FFFFFF" stroke-opacity="0.28" stroke-width="1.2"/>
  <path d="M12 35 L21 35 L26 20 L34 45 L40 28 L45 35 L52 35" fill="none" stroke="#FFFFFF" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn app_settings<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="sg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#64748B"/>
      <stop offset="100%" stop-color="#334155"/>
    </linearGradient>
  </defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#sg)"/>
  <rect x="2.5" y="2.5" width="59" height="59" rx="14.5" fill="none" stroke="#FFFFFF" stroke-opacity="0.28" stroke-width="1.2"/>
  <circle cx="32" cy="32" r="14" fill="none" stroke="#F1F5F9" stroke-width="5.5" stroke-dasharray="6 4.5"/>
  <circle cx="32" cy="32" r="6.5" fill="#F1F5F9"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn app_firewall<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="fwbg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#10B981"/>
      <stop offset="55%" stop-color="#0EA5E9"/>
      <stop offset="100%" stop-color="#1D4ED8"/>
    </linearGradient>
  </defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#fwbg)"/>
  <rect x="2.5" y="2.5" width="59" height="59" rx="14.5" fill="none" stroke="#FFFFFF" stroke-opacity="0.32" stroke-width="1.2"/>
  <path d="M32 13 L48 19 V32 C48 42.5 41.2 49.8 32 53 C22.8 49.8 16 42.5 16 32 V19 Z" fill="#FFFFFF" fill-opacity="0.22" stroke="#FFFFFF" stroke-width="3.2" stroke-linejoin="round"/>
  <polyline points="24.5,33 30,38.5 40.5,27" fill="none" stroke="#FFFFFF" stroke-width="3.8" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn folder_large<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="fb" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#60A5FA"/>
      <stop offset="100%" stop-color="#2563EB"/>
    </linearGradient>
    <linearGradient id="ft" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#93C5FD"/>
      <stop offset="100%" stop-color="#3B82F6"/>
    </linearGradient>
  </defs>
  <path d="M6 16 C6 12.7 8.7 10 12 10 L25 10 L30 16 L52 16 C55.3 16 58 18.7 58 22 L58 48 C58 51.3 55.3 54 52 54 L12 54 C8.7 54 6 51.3 6 48 Z" fill="url(#fb)"/>
  <rect x="6" y="21" width="52" height="33" rx="6" fill="url(#ft)"/>
  <line x1="12" y1="26" x2="52" y2="26" stroke="#FFFFFF" stroke-opacity="0.35" stroke-width="2" stroke-linecap="round"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn drive_ssd<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="dg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#94A3B8"/>
      <stop offset="100%" stop-color="#475569"/>
    </linearGradient>
  </defs>
  <rect x="8" y="14" width="48" height="36" rx="8" fill="url(#dg)"/>
  <rect x="9" y="15" width="46" height="34" rx="7" fill="none" stroke="#FFFFFF" stroke-opacity="0.32" stroke-width="1.2"/>
  <rect x="14" y="37" width="36" height="7" rx="3.5" fill="#0F172A" fill-opacity="0.55"/>
  <circle cx="20" cy="40.5" r="2.2" fill="#38BDF8"/>
  <rect x="27" y="39.5" width="18" height="2" rx="1" fill="#CBD5E1" fill-opacity="0.6"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn file_generic<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="fg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#E2E8F0"/>
      <stop offset="100%" stop-color="#94A3B8"/>
    </linearGradient>
  </defs>
  <path d="M16 8 L39 8 L50 19 L50 54 C50 56.2 48.2 58 46 58 L16 58 C13.8 58 12 56.2 12 54 L12 12 C12 9.8 13.8 8 16 8 Z" fill="url(#fg)"/>
  <path d="M39 8 L39 19 L50 19 Z" fill="#64748B" fill-opacity="0.45"/>
  <rect x="19" y="28" width="24" height="3.2" rx="1.6" fill="#475569" fill-opacity="0.55"/>
  <rect x="19" y="36" width="18" height="3.2" rx="1.6" fill="#475569" fill-opacity="0.45"/>
</svg>"##;
    svg_colored(SVG, size)
}

// ---------- Crisp 16px Monochrome Symbols ----------

pub fn ic_computer<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><line x1="8" y1="21" x2="16" y2="21"/><line x1="12" y1="17" x2="12" y2="21"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_desktop<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><line x1="3" y1="16" x2="21" y2="16"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_download<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_document<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_apps<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_drive<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="6" width="20" height="12" rx="2"/><line x1="6" y1="12" x2="6.01" y2="12"/><line x1="10" y1="12" x2="10.01" y2="12"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_search<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_grid<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    ic_apps(size, color)
}

pub fn ic_list<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="8" y1="6" x2="21" y2="6"/><line x1="8" y1="12" x2="21" y2="12"/><line x1="8" y1="18" x2="21" y2="18"/><line x1="3" y1="6" x2="3.01" y2="6"/><line x1="3" y1="12" x2="3.01" y2="12"/><line x1="3" y1="18" x2="3.01" y2="18"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_back<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="15 18 9 12 15 6"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_up<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="18 15 12 9 6 15"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_refresh<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="23 4 23 10 17 10"/><path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_wifi<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12.55a11 11 0 0 1 14.08 0"/><path d="M1.42 9a16 16 0 0 1 21.16 0"/><path d="M8.53 16.11a6 6 0 0 1 6.95 0"/><line x1="12" y1="20" x2="12.01" y2="20"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_volume<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_moon<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_sun<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><line x1="12" y1="2" x2="12" y2="5"/><line x1="12" y1="19" x2="12" y2="22"/><line x1="4.93" y1="4.93" x2="7.05" y2="7.05"/><line x1="16.95" y1="16.95" x2="19.07" y2="19.07"/><line x1="2" y1="12" x2="5" y2="12"/><line x1="19" y1="12" x2="22" y2="12"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_power<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18.36 6.64a9 9 0 1 1-12.73 0"/><line x1="12" y1="2" x2="12" y2="12"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_play<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><polygon points="6 4 20 12 6 20 6 4"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_sliders<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="4" y1="21" x2="4" y2="14"/><line x1="4" y1="10" x2="4" y2="3"/><line x1="12" y1="21" x2="12" y2="12"/><line x1="12" y1="8" x2="12" y2="3"/><line x1="20" y1="21" x2="20" y2="16"/><line x1="20" y1="12" x2="20" y2="3"/><line x1="1" y1="14" x2="7" y2="14"/><line x1="9" y1="8" x2="15" y2="8"/><line x1="17" y1="16" x2="23" y2="16"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_plus<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><line x1="12" y1="5" x2="12" y2="19"/><line x1="5" y1="12" x2="19" y2="12"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_close<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_chevron_right<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="9 18 15 12 9 6"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_bell<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 8A6 6 0 0 0 6 8c0 7-3 9-3 9h18s-3-2-3-9"/><path d="M13.73 21a2 2 0 0 1-3.46 0"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_database<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M21 12c0 1.66-4 3-9 3s-9-1.34-9-3"/><path d="M3 5v14c0 1.66 4 3 9 3s9-1.34 9-3V5"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_copy<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_info<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_trash<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 6 5 6 21 6"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/><path d="M10 11v6"/><path d="M14 11v6"/><path d="M9 6V4a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_lock<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="11" width="18" height="11" rx="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_battery<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="7" width="18" height="10" rx="2"/><line x1="22" y1="11" x2="22" y2="13"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_bluetooth<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="6.5 6.5 17.5 17.5 12 23 12 1 17.5 6.5 6.5 17.5"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_folder_plus<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/><line x1="12" y1="11" x2="12" y2="17"/><line x1="9" y1="14" x2="15" y2="14"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_edit<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_snap_left<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><line x1="12" y1="4" x2="12" y2="20"/><rect x="5" y="6" width="5" height="12" fill="currentColor" fill-opacity="0.35" stroke="none"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_snap_right<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><line x1="12" y1="4" x2="12" y2="20"/><rect x="14" y="6" width="5" height="12" fill="currentColor" fill-opacity="0.35" stroke="none"/></svg>"#;
    svg_mono(SVG, size, color)
}

// ---------- WiLi OS Store (Flatpak + Flathub) Icons ----------

pub fn app_store<'a>(size: f32) -> svg::Svg<'a> {
    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs>
    <linearGradient id="stbg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#0EA5E9"/>
      <stop offset="52%" stop-color="#3B82F6"/>
      <stop offset="100%" stop-color="#8B5CF6"/>
    </linearGradient>
    <linearGradient id="stbag" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="#FFFFFF"/>
      <stop offset="100%" stop-color="#DBEAFE"/>
    </linearGradient>
  </defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#stbg)"/>
  <rect x="2.5" y="2.5" width="59" height="59" rx="14.5" fill="none" stroke="#FFFFFF" stroke-opacity="0.30" stroke-width="1.2"/>
  <path d="M23 23 V19 C23 14.5 27 11 32 11 C37 11 41 14.5 41 19 V23" fill="none" stroke="#FFFFFF" stroke-width="3.6" stroke-linecap="round"/>
  <rect x="15" y="22" width="34" height="30" rx="7" fill="url(#stbag)"/>
  <path d="M32 29 L41 34 L32 39 L23 34 Z" fill="#3B82F6"/>
  <path d="M23 34 L32 39 V46 L23 41 Z" fill="#2563EB" fill-opacity="0.85"/>
  <path d="M41 34 L32 39 V46 L41 41 Z" fill="#6366F1" fill-opacity="0.9"/>
</svg>"##;
    svg_colored(SVG, size)
}

pub fn store_app_icon<'a>(kind: AppIconKind, size: f32) -> svg::Svg<'a> {
    match kind {
        AppIconKind::Browser => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#F97316"/><stop offset="55%" stop-color="#EF4444"/><stop offset="100%" stop-color="#9333EA"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <circle cx="32" cy="32" r="16" fill="none" stroke="#FFFFFF" stroke-width="3.4"/>
  <ellipse cx="32" cy="32" rx="8" ry="16" fill="none" stroke="#FFFFFF" stroke-opacity="0.85" stroke-width="2.6"/>
  <line x1="16" y1="32" x2="48" y2="32" stroke="#FFFFFF" stroke-opacity="0.85" stroke-width="2.6"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Chat => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#38BDF8"/><stop offset="100%" stop-color="#2563EB"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <path d="M47 18 L15 31 L27 36 L41 24 L31 38 L39 46 Z" fill="#FFFFFF" fill-opacity="0.95"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Code => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#0284C7"/><stop offset="100%" stop-color="#1E3A8A"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <path d="M24 22 L14 32 L24 42" fill="none" stroke="#FFFFFF" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/>
  <path d="M40 22 L50 32 L40 42" fill="none" stroke="#FFFFFF" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="35" y1="19" x2="29" y2="45" stroke="#7DD3FC" stroke-width="3.6" stroke-linecap="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Game => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#6366F1"/><stop offset="100%" stop-color="#1E1B4B"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <rect x="13" y="22" width="38" height="22" rx="11" fill="#FFFFFF" fill-opacity="0.93"/>
  <line x1="20" y1="33" x2="28" y2="33" stroke="#312E81" stroke-width="3.2" stroke-linecap="round"/>
  <line x1="24" y1="29" x2="24" y2="37" stroke="#312E81" stroke-width="3.2" stroke-linecap="round"/>
  <circle cx="40" cy="30.5" r="2.4" fill="#6366F1"/>
  <circle cx="45" cy="35" r="2.4" fill="#0EA5E9"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Stream => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#334155"/><stop offset="100%" stop-color="#0F172A"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <circle cx="32" cy="32" r="16" fill="none" stroke="#F8FAFC" stroke-width="3.5"/>
  <circle cx="32" cy="32" r="7" fill="#EF4444"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Design3D => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#FB923C"/><stop offset="100%" stop-color="#EA580C"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <path d="M32 14 L48 23 L32 32 L16 23 Z" fill="#FFFFFF" fill-opacity="0.96"/>
  <path d="M16 23 L32 32 V50 L16 41 Z" fill="#FFFFFF" fill-opacity="0.72"/>
  <path d="M48 23 L32 32 V50 L48 41 Z" fill="#FFFFFF" fill-opacity="0.48"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Media => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#F59E0B"/><stop offset="100%" stop-color="#DC2626"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <polygon points="25,19 47,32 25,45" fill="#FFFFFF" fill-opacity="0.95"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Office => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#8B5CF6"/><stop offset="100%" stop-color="#4F46E5"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <rect x="17" y="14" width="30" height="36" rx="5" fill="#FFFFFF" fill-opacity="0.94"/>
  <line x1="23" y1="24" x2="41" y2="24" stroke="#6366F1" stroke-width="3.2" stroke-linecap="round"/>
  <line x1="23" y1="32" x2="41" y2="32" stroke="#818CF8" stroke-width="3.2" stroke-linecap="round"/>
  <line x1="23" y1="40" x2="34" y2="40" stroke="#A5B4FC" stroke-width="3.2" stroke-linecap="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Paint => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#EC4899"/><stop offset="100%" stop-color="#8B5CF6"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <circle cx="32" cy="32" r="16" fill="#FFFFFF" fill-opacity="0.92"/>
  <circle cx="26" cy="27" r="3" fill="#EC4899"/>
  <circle cx="35" cy="24" r="3" fill="#3B82F6"/>
  <circle cx="40" cy="32" r="3" fill="#10B981"/>
  <circle cx="34" cy="40" r="3.2" fill="#F59E0B"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Music => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#22C55E"/><stop offset="100%" stop-color="#15803D"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <path d="M18 27 C27 23 39 24 47 29" fill="none" stroke="#FFFFFF" stroke-width="4" stroke-linecap="round"/>
  <path d="M21 35 C28 32 37 33 44 37" fill="none" stroke="#FFFFFF" stroke-opacity="0.9" stroke-width="3.6" stroke-linecap="round"/>
  <path d="M24 42 C29 40 36 41 41 44" fill="none" stroke="#FFFFFF" stroke-opacity="0.8" stroke-width="3.2" stroke-linecap="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Shield => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#14B8A6"/><stop offset="100%" stop-color="#0F766E"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <path d="M32 14 L47 20 V33 C47 42 40.5 48.5 32 51 C23.5 48.5 17 42 17 33 V20 Z" fill="#FFFFFF" fill-opacity="0.94"/>
  <path d="M25 32 L30 37 L40 26" fill="none" stroke="#0F766E" stroke-width="3.8" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        AppIconKind::Utility => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#06B6D4"/><stop offset="100%" stop-color="#2563EB"/></linearGradient></defs>
  <rect x="2" y="2" width="60" height="60" rx="15" fill="url(#g)"/>
  <rect x="16" y="16" width="13" height="13" rx="3.5" fill="#FFFFFF" fill-opacity="0.95"/>
  <rect x="35" y="16" width="13" height="13" rx="3.5" fill="#FFFFFF" fill-opacity="0.72"/>
  <rect x="16" y="35" width="13" height="13" rx="3.5" fill="#FFFFFF" fill-opacity="0.72"/>
  <rect x="35" y="35" width="13" height="13" rx="3.5" fill="#FFFFFF" fill-opacity="0.95"/>
</svg>"##;
            svg_colored(SVG, size)
        }
    }
}

pub fn ic_store<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M6 2L3 6v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V6l-3-4z"/><line x1="3" y1="6" x2="21" y2="6"/><path d="M16 10a4 4 0 0 1-8 0"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_shield<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/><path d="M9 12l2 2 4-4"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_check<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_star<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2"/></svg>"#;
    svg_mono(SVG, size, color)
}

pub fn ic_code<'a>(size: f32, color: Color) -> svg::Svg<'a> {
    const SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="16 18 22 12 16 6"/><polyline points="8 6 2 12 8 18"/></svg>"#;
    svg_mono(SVG, size, color)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsBadgeKind {
    User,
    Wifi,
    Bluetooth,
    RemoteAccess,
    Appearance,
    Panels,
    Display,
    Sound,
    Power,
    Input,
    Storage,
    Apps,
    DateTime,
    Updates,
    About,
}

/// macOS Sequoia / GNOME 47 style colorful rounded-square sidebar icon badges.
pub fn settings_badge<'a>(kind: SettingsBadgeKind, size: f32) -> svg::Svg<'a> {
    match kind {
        SettingsBadgeKind::User => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#60A5FA"/><stop offset="100%" stop-color="#6366F1"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <circle cx="16" cy="12" r="4.5" fill="#FFF"/>
  <path d="M8.5 24 C9.5 19.2 12.4 17.5 16 17.5 C19.6 17.5 22.5 19.2 23.5 24" fill="#FFF"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Wifi => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#38BDF8"/><stop offset="100%" stop-color="#2563EB"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <path d="M7.5 13.5 C12.5 9.2 19.5 9.2 24.5 13.5" fill="none" stroke="#FFF" stroke-width="2.3" stroke-linecap="round"/>
  <path d="M10.8 17.4 C13.8 14.8 18.2 14.8 21.2 17.4" fill="none" stroke="#FFF" stroke-width="2.3" stroke-linecap="round"/>
  <circle cx="16" cy="21.5" r="2" fill="#FFF"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Bluetooth => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#3B82F6"/><stop offset="100%" stop-color="#1D4ED8"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <path d="M11 11 L21 20 L16 24.5 V7.5 L21 12 L11 21" fill="none" stroke="#FFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::RemoteAccess => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#06B6D4"/><stop offset="55%" stop-color="#3B82F6"/><stop offset="100%" stop-color="#4F46E5"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <rect x="6.5" y="7.5" width="19" height="12.5" rx="2.4" fill="none" stroke="#FFF" stroke-width="2"/>
  <path d="M11 12.2 L14 14.3 L11 16.4" fill="none" stroke="#FFF" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"/>
  <line x1="16" y1="16.4" x2="21" y2="16.4" stroke="#FFF" stroke-width="1.9" stroke-linecap="round"/>
  <line x1="12" y1="23.5" x2="20" y2="23.5" stroke="#FFF" stroke-width="2" stroke-linecap="round"/>
  <line x1="16" y1="20" x2="16" y2="23.5" stroke="#FFF" stroke-width="2"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Appearance => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#EC4899"/><stop offset="100%" stop-color="#8B5CF6"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <circle cx="16" cy="16" r="7.5" fill="none" stroke="#FFF" stroke-width="2"/>
  <path d="M16 8.5 A7.5 7.5 0 0 1 16 23.5 Z" fill="#FFF"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Panels => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#22D3EE"/><stop offset="100%" stop-color="#6366F1"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <rect x="6" y="7.5" width="20" height="3.2" rx="1.6" fill="#FFF" fill-opacity="0.92"/>
  <rect x="8" y="20.5" width="16" height="4.5" rx="2.2" fill="#FFF"/>
  <circle cx="11.5" cy="22.7" r="1.1" fill="#6366F1"/>
  <circle cx="16" cy="22.7" r="1.1" fill="#22D3EE"/>
  <circle cx="20.5" cy="22.7" r="1.1" fill="#6366F1"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Display => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#0EA5E9"/><stop offset="100%" stop-color="#4F46E5"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <rect x="7" y="8.5" width="18" height="12" rx="2.2" fill="none" stroke="#FFF" stroke-width="2.1"/>
  <line x1="12" y1="24" x2="20" y2="24" stroke="#FFF" stroke-width="2.1" stroke-linecap="round"/>
  <line x1="16" y1="20.5" x2="16" y2="24" stroke="#FFF" stroke-width="2.1"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Sound => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#FB7185"/><stop offset="100%" stop-color="#E11D48"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <polygon points="8,13 12.5,13 17,9 17,23 12.5,19 8,19" fill="#FFF"/>
  <path d="M20 12.5 C21.8 14.3 21.8 17.7 20 19.5" fill="none" stroke="#FFF" stroke-width="2" stroke-linecap="round"/>
  <path d="M22.8 10 C25.6 13.2 25.6 18.8 22.8 22" fill="none" stroke="#FFF" stroke-width="2" stroke-linecap="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Power => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#34D399"/><stop offset="100%" stop-color="#059669"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <rect x="6.5" y="11" width="16.5" height="10" rx="2.3" fill="none" stroke="#FFF" stroke-width="2"/>
  <rect x="9" y="13.5" width="9.5" height="5" rx="1" fill="#FFF"/>
  <rect x="24" y="14" width="2" height="4" rx="0.8" fill="#FFF"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Input => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#64748B"/><stop offset="100%" stop-color="#334155"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <rect x="6.5" y="10" width="19" height="12" rx="2.5" fill="none" stroke="#FFF" stroke-width="2"/>
  <line x1="10" y1="14" x2="12" y2="14" stroke="#FFF" stroke-width="2" stroke-linecap="round"/>
  <line x1="15" y1="14" x2="17" y2="14" stroke="#FFF" stroke-width="2" stroke-linecap="round"/>
  <line x1="20" y1="14" x2="22" y2="14" stroke="#FFF" stroke-width="2" stroke-linecap="round"/>
  <line x1="11" y1="18.2" x2="21" y2="18.2" stroke="#FFF" stroke-width="2" stroke-linecap="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Storage => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#F59E0B"/><stop offset="100%" stop-color="#D97706"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <rect x="7" y="9" width="18" height="14" rx="3" fill="none" stroke="#FFF" stroke-width="2"/>
  <line x1="7" y1="17.5" x2="25" y2="17.5" stroke="#FFF" stroke-width="1.8"/>
  <circle cx="21" cy="20.2" r="1.2" fill="#FFF"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Apps => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#818CF8"/><stop offset="100%" stop-color="#4F46E5"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <rect x="8" y="8" width="6.5" height="6.5" rx="1.8" fill="#FFF"/>
  <rect x="17.5" y="8" width="6.5" height="6.5" rx="1.8" fill="#FFF" fill-opacity="0.78"/>
  <rect x="8" y="17.5" width="6.5" height="6.5" rx="1.8" fill="#FFF" fill-opacity="0.78"/>
  <rect x="17.5" y="17.5" width="6.5" height="6.5" rx="1.8" fill="#FFF"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::DateTime => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#14B8A6"/><stop offset="100%" stop-color="#0D9488"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <circle cx="16" cy="16" r="8" fill="none" stroke="#FFF" stroke-width="2.1"/>
  <polyline points="16,11.5 16,16 19.5,18" fill="none" stroke="#FFF" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::Updates => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#10B981"/><stop offset="100%" stop-color="#0284C7"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <path d="M22.5 13.5 A7 7 0 0 0 10.2 11.2" fill="none" stroke="#FFF" stroke-width="2.2" stroke-linecap="round"/>
  <polyline points="23,9.2 22.8,14 18.2,13.6" fill="none" stroke="#FFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>
  <path d="M9.5 18.5 A7 7 0 0 0 21.8 20.8" fill="none" stroke="#FFF" stroke-width="2.2" stroke-linecap="round"/>
  <polyline points="9,22.8 9.2,18 13.8,18.4" fill="none" stroke="#FFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
        SettingsBadgeKind::About => {
            const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#38BDF8"/><stop offset="55%" stop-color="#6366F1"/><stop offset="100%" stop-color="#1E293B"/></linearGradient></defs>
  <rect x="1" y="1" width="30" height="30" rx="8" fill="url(#g)"/>
  <circle cx="16" cy="11.2" r="1.7" fill="#FFF"/>
  <line x1="16" y1="15.5" x2="16" y2="22.2" stroke="#FFF" stroke-width="2.6" stroke-linecap="round"/>
</svg>"##;
            svg_colored(SVG, size)
        }
    }
}

pub const AVATAR_NAMES: [&str; 20] = [
    "Астронавт",
    "Кот",
    "Лиса",
    "Панда",
    "Робот",
    "Волк",
    "Сова",
    "Пингвин",
    "Медведь",
    "Кролик",
    "Дракон",
    "Самурай",
    "Киберпанк",
    "Горы",
    "Океан",
    "Космос",
    "Кристалл",
    "Геймер",
    "Музыка",
    "Феникс",
];

/// 20 hand-crafted vector user avatars (macOS / GNOME profile style) rendered crisply at any size.
pub fn user_avatar<'a>(id: usize, size: f32) -> svg::Svg<'a> {
    const AVATARS: [&[u8]; 20] = [
        // 0: Астронавт
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#1E1B4B"/><stop offset="100%" stop-color="#0284C7"/></linearGradient>
  <linearGradient id="vis" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#FDE047"/><stop offset="100%" stop-color="#EA580C"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <circle cx="14" cy="16" r="1.4" fill="#FFF"/><circle cx="50" cy="14" r="1.8" fill="#BAE6FD"/><circle cx="52" cy="28" r="1.2" fill="#FFF"/>
  <path d="M16 58 C18 46 24 42 32 42 C40 42 46 46 48 58 Z" fill="#E2E8F0"/>
  <rect x="26" y="47" width="12" height="6" rx="2" fill="#38BDF8"/>
  <circle cx="32" cy="29" r="15" fill="#F8FAFC"/>
  <rect x="20" y="21" width="24" height="15" rx="7.5" fill="url(#vis)"/>
  <path d="M24 25 Q28 22 33 24" fill="none" stroke="#FFF" stroke-opacity="0.7" stroke-width="2" stroke-linecap="round"/>
</svg>"##,
        // 1: Кот
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#FEF08A"/><stop offset="100%" stop-color="#F59E0B"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <polygon points="15,28 19,12 30,22" fill="#EA580C"/><polygon points="49,28 45,12 34,22" fill="#EA580C"/>
  <polygon points="18,26 20.5,16 27,22.5" fill="#FDA4AF"/><polygon points="46,26 43.5,16 37,22.5" fill="#FDA4AF"/>
  <ellipse cx="32" cy="36" rx="18" ry="15" fill="#F97316"/>
  <ellipse cx="32" cy="41" rx="11" ry="8" fill="#FFEDD5"/>
  <circle cx="24.5" cy="34" r="3.2" fill="#064E3B"/><circle cx="39.5" cy="34" r="3.2" fill="#064E3B"/>
  <circle cx="23.5" cy="33" r="1.1" fill="#FFF"/><circle cx="38.5" cy="33" r="1.1" fill="#FFF"/>
  <polygon points="32,38 29,41 35,41" fill="#FB7185"/>
  <path d="M27 43 Q32 46 37 43" fill="none" stroke="#9A3412" stroke-width="1.8" stroke-linecap="round"/>
  <line x1="12" y1="38" x2="21" y2="39" stroke="#9A3412" stroke-width="1.4" stroke-linecap="round"/>
  <line x1="52" y1="38" x2="43" y2="39" stroke="#9A3412" stroke-width="1.4" stroke-linecap="round"/>
</svg>"##,
        // 2: Лиса
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#0F766E"/><stop offset="100%" stop-color="#134E4A"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <polygon points="14,32 18,12 31,24" fill="#EA580C"/><polygon points="50,32 46,12 33,24" fill="#EA580C"/>
  <polygon points="17.5,27 20,16 26,23" fill="#1E293B"/><polygon points="46.5,27 44,16 38,23" fill="#1E293B"/>
  <polygon points="14,32 32,52 50,32 32,20" fill="#F97316"/>
  <polygon points="14,32 32,52 26,35" fill="#FFF"/><polygon points="50,32 32,52 38,35" fill="#FFF"/>
  <circle cx="25" cy="34" r="2.6" fill="#0F172A"/><circle cx="39" cy="34" r="2.6" fill="#0F172A"/>
  <circle cx="24.2" cy="33.2" r="0.9" fill="#FFF"/><circle cx="38.2" cy="33.2" r="0.9" fill="#FFF"/>
  <circle cx="32" cy="48" r="3" fill="#0F172A"/>
</svg>"##,
        // 3: Панда
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#6EE7B7"/><stop offset="100%" stop-color="#059669"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <circle cx="17" cy="20" r="7.5" fill="#1E293B"/><circle cx="47" cy="20" r="7.5" fill="#1E293B"/>
  <ellipse cx="32" cy="35" rx="19" ry="16" fill="#FFFFFF"/>
  <ellipse cx="23.5" cy="34" rx="5.5" ry="6.5" transform="rotate(-15 23.5 34)" fill="#1E293B"/>
  <ellipse cx="40.5" cy="34" rx="5.5" ry="6.5" transform="rotate(15 40.5 34)" fill="#1E293B"/>
  <circle cx="24" cy="33" r="1.8" fill="#FFF"/><circle cx="40" cy="33" r="1.8" fill="#FFF"/>
  <ellipse cx="32" cy="41" rx="3.4" ry="2.2" fill="#1E293B"/>
  <path d="M27 45 Q32 48 37 45" fill="none" stroke="#1E293B" stroke-width="1.8" stroke-linecap="round"/>
</svg>"##,
        // 4: Робот
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#38BDF8"/><stop offset="100%" stop-color="#1D4ED8"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <line x1="32" y1="10" x2="32" y2="19" stroke="#E2E8F0" stroke-width="3" stroke-linecap="round"/>
  <circle cx="32" cy="10" r="3.5" fill="#FDE047"/>
  <rect x="15" y="19" width="34" height="28" rx="9" fill="#F1F5F9"/>
  <rect x="20" y="25" width="24" height="12" rx="5" fill="#0F172A"/>
  <circle cx="26.5" cy="31" r="3" fill="#22D3EE"/><circle cx="37.5" cy="31" r="3" fill="#22D3EE"/>
  <rect x="24" y="40" width="16" height="3.2" rx="1.6" fill="#64748B"/>
  <rect x="11" y="28" width="4" height="10" rx="2" fill="#CBD5E1"/><rect x="49" y="28" width="4" height="10" rx="2" fill="#CBD5E1"/>
</svg>"##,
        // 5: Волк
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#334155"/><stop offset="100%" stop-color="#0F172A"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <circle cx="48" cy="16" r="6" fill="#E2E8F0" fill-opacity="0.25"/>
  <polygon points="15,31 19,12 29,23" fill="#64748B"/><polygon points="49,31 45,12 35,23" fill="#64748B"/>
  <polygon points="16,32 32,53 48,32 32,20" fill="#94A3B8"/>
  <polygon points="22,36 32,53 42,36 32,31" fill="#F1F5F9"/>
  <polygon points="21,31 28,33 24,35" fill="#38BDF8"/><polygon points="43,31 36,33 40,35" fill="#38BDF8"/>
  <polygon points="32,46 28.5,43 35.5,43" fill="#0F172A"/>
</svg>"##,
        // 6: Сова
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#7C3AED"/><stop offset="100%" stop-color="#312E81"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <ellipse cx="32" cy="36" rx="18" ry="18" fill="#78350F"/>
  <polygon points="16,24 19,13 28,21" fill="#78350F"/><polygon points="48,24 45,13 36,21" fill="#78350F"/>
  <ellipse cx="32" cy="43" rx="11" ry="9" fill="#FDE68A"/>
  <circle cx="24" cy="31" r="7.5" fill="#FFF"/><circle cx="40" cy="31" r="7.5" fill="#FFF"/>
  <circle cx="24" cy="31" r="4.2" fill="#F59E0B"/><circle cx="40" cy="31" r="4.2" fill="#F59E0B"/>
  <circle cx="24" cy="31" r="2.2" fill="#0F172A"/><circle cx="40" cy="31" r="2.2" fill="#0F172A"/>
  <polygon points="32,34 29,40 35,40" fill="#F97316"/>
</svg>"##,
        // 7: Пингвин
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#BAE6FD"/><stop offset="100%" stop-color="#0284C7"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <ellipse cx="32" cy="38" rx="19" ry="20" fill="#0F172A"/>
  <ellipse cx="32" cy="42" rx="13" ry="14" fill="#FFFFFF"/>
  <circle cx="25" cy="29" r="3.4" fill="#FFF"/><circle cx="39" cy="29" r="3.4" fill="#FFF"/>
  <circle cx="25.5" cy="29" r="1.7" fill="#0F172A"/><circle cx="38.5" cy="29" r="1.7" fill="#0F172A"/>
  <polygon points="32,33 26,38 38,38" fill="#F59E0B"/>
  <polygon points="32,41 27,38 37,38" fill="#EA580C"/>
</svg>"##,
        // 8: Медведь
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#4ADE80"/><stop offset="100%" stop-color="#15803D"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <circle cx="17" cy="21" r="7" fill="#78350F"/><circle cx="47" cy="21" r="7" fill="#78350F"/>
  <circle cx="17" cy="21" r="3.5" fill="#D97706"/><circle cx="47" cy="21" r="3.5" fill="#D97706"/>
  <circle cx="32" cy="35" r="18" fill="#92400E"/>
  <ellipse cx="32" cy="41" rx="9" ry="7" fill="#FDE68A"/>
  <circle cx="24.5" cy="32" r="2.6" fill="#1E293B"/><circle cx="39.5" cy="32" r="2.6" fill="#1E293B"/>
  <ellipse cx="32" cy="38.5" rx="3.5" ry="2.4" fill="#1E293B"/>
  <path d="M28 43 Q32 46 36 43" fill="none" stroke="#451A03" stroke-width="1.8" stroke-linecap="round"/>
</svg>"##,
        // 9: Кролик
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#FDA4AF"/><stop offset="100%" stop-color="#E11D48"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <ellipse cx="23" cy="20" rx="5" ry="13" fill="#FFF"/><ellipse cx="41" cy="20" rx="5" ry="13" fill="#FFF"/>
  <ellipse cx="23" cy="21" rx="2.4" ry="8.5" fill="#FDA4AF"/><ellipse cx="41" cy="21" rx="2.4" ry="8.5" fill="#FDA4AF"/>
  <circle cx="32" cy="40" r="16" fill="#FFFFFF"/>
  <circle cx="25.5" cy="38" r="2.6" fill="#1E293B"/><circle cx="38.5" cy="38" r="2.6" fill="#1E293B"/>
  <circle cx="20" cy="43" r="2.6" fill="#FECDD3"/><circle cx="44" cy="43" r="2.6" fill="#FECDD3"/>
  <polygon points="32,41 29.5,43.5 34.5,43.5" fill="#FB7185"/>
</svg>"##,
        // 10: Дракон
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#B91C1C"/><stop offset="100%" stop-color="#450A0A"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <polygon points="15,24 12,11 25,20" fill="#F59E0B"/><polygon points="49,24 52,11 39,20" fill="#F59E0B"/>
  <polygon points="16,30 32,52 48,30 38,19 26,19" fill="#DC2626"/>
  <polygon points="24,36 32,50 40,36" fill="#FCA5A5"/>
  <polygon points="20,29 28,31 23,34" fill="#FDE047"/><polygon points="44,29 36,31 41,34" fill="#FDE047"/>
  <circle cx="28" cy="44" r="1.6" fill="#450A0A"/><circle cx="36" cy="44" r="1.6" fill="#450A0A"/>
</svg>"##,
        // 11: Самурай
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#DC2626"/><stop offset="100%" stop-color="#1E1B4B"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <path d="M14 48 C14 34 22 24 32 24 C42 24 50 34 50 48 Z" fill="#1E293B"/>
  <path d="M18 27 Q32 10 46 27 Q32 21 18 27 Z" fill="#FACC15"/>
  <rect x="21" y="34" width="22" height="12" rx="4" fill="#0F172A"/>
  <line x1="24" y1="39" x2="29" y2="39" stroke="#F87171" stroke-width="2.4" stroke-linecap="round"/>
  <line x1="35" y1="39" x2="40" y2="39" stroke="#F87171" stroke-width="2.4" stroke-linecap="round"/>
  <path d="M24 46 L32 51 L40 46" fill="none" stroke="#FACC15" stroke-width="2" stroke-linecap="round"/>
</svg>"##,
        // 12: Киберпанк
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#D946EF"/><stop offset="100%" stop-color="#0EA5E9"/></linearGradient>
  <linearGradient id="sh" x1="0" y1="0" x2="1" y2="0"><stop offset="0%" stop-color="#22D3EE"/><stop offset="100%" stop-color="#F43F5E"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <path d="M16 58 C18 46 24 42 32 42 C40 42 46 46 48 58 Z" fill="#0F172A"/>
  <circle cx="32" cy="29" r="13" fill="#1E293B"/>
  <path d="M17 26 L47 26 L44 34 L34 32 L30 32 L20 34 Z" fill="url(#sh)"/>
  <line x1="20" y1="29" x2="44" y2="29" stroke="#FFF" stroke-opacity="0.7" stroke-width="1.5"/>
</svg>"##,
        // 13: Горы
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#312E81"/><stop offset="60%" stop-color="#6366F1"/><stop offset="100%" stop-color="#2DD4BF"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <circle cx="44" cy="18" r="6" fill="#FEF08A"/>
  <polygon points="6,52 24,22 42,52" fill="#1E293B"/>
  <polygon points="26,52 42,27 58,52" fill="#0F172A"/>
  <polygon points="24,22 19,31 24,29 29,31" fill="#F8FAFC"/>
  <polygon points="42,27 38,34 42,32 46,34" fill="#E2E8F0"/>
</svg>"##,
        // 14: Океан
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#FDE047"/><stop offset="45%" stop-color="#FB923C"/><stop offset="100%" stop-color="#0284C7"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <circle cx="32" cy="24" r="10" fill="#FFFBEB"/>
  <path d="M2 38 Q16 28 32 38 T62 38 L62 64 L2 64 Z" fill="#0369A1"/>
  <path d="M2 46 Q18 37 34 46 T62 46 L62 64 L2 64 Z" fill="#0EA5E9"/>
  <path d="M12 41 Q20 36 28 40" fill="none" stroke="#BAE6FD" stroke-width="2.2" stroke-linecap="round"/>
</svg>"##,
        // 15: Космос
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#090D1F"/><stop offset="100%" stop-color="#3B0764"/></linearGradient>
  <linearGradient id="pl" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#FDE047"/><stop offset="100%" stop-color="#F97316"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <circle cx="16" cy="17" r="1.6" fill="#FFF"/><circle cx="48" cy="16" r="1.4" fill="#C4B5FD"/><circle cx="20" cy="48" r="1.3" fill="#FFF"/>
  <circle cx="32" cy="32" r="13" fill="url(#pl)"/>
  <ellipse cx="32" cy="32" rx="25" ry="7" transform="rotate(-22 32 32)" fill="none" stroke="#38BDF8" stroke-width="3.6"/>
</svg>"##,
        // 16: Кристалл
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#065F46"/><stop offset="100%" stop-color="#0F172A"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <polygon points="32,11 49,26 32,53 15,26" fill="#10B981"/>
  <polygon points="32,11 49,26 32,29" fill="#6EE7B7"/>
  <polygon points="32,11 15,26 32,29" fill="#34D399"/>
  <polygon points="32,29 49,26 32,53" fill="#059669"/>
  <polygon points="32,29 15,26 32,53" fill="#047857"/>
</svg>"##,
        // 17: Геймер
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#6366F1"/><stop offset="100%" stop-color="#9333EA"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <rect x="12" y="22" width="40" height="22" rx="11" fill="#F8FAFC"/>
  <line x1="20" y1="33" x2="28" y2="33" stroke="#1E293B" stroke-width="3.2" stroke-linecap="round"/>
  <line x1="24" y1="29" x2="24" y2="37" stroke="#1E293B" stroke-width="3.2" stroke-linecap="round"/>
  <circle cx="40" cy="30" r="2.4" fill="#EC4899"/><circle cx="45" cy="34" r="2.4" fill="#3B82F6"/>
  <circle cx="40" cy="37" r="2.4" fill="#10B981"/><circle cx="35" cy="34" r="2.4" fill="#F59E0B"/>
</svg>"##,
        // 18: Музыка
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#FB7185"/><stop offset="100%" stop-color="#F97316"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <path d="M16 36 V32 A16 16 0 0 1 48 32 V36" fill="none" stroke="#FFF" stroke-width="4.5" stroke-linecap="round"/>
  <rect x="12" y="32" width="8" height="15" rx="4" fill="#FFF"/>
  <rect x="44" y="32" width="8" height="15" rx="4" fill="#FFF"/>
  <line x1="26" y1="36" x2="26" y2="44" stroke="#FEF08A" stroke-width="3" stroke-linecap="round"/>
  <line x1="32" y1="31" x2="32" y2="47" stroke="#FEF08A" stroke-width="3" stroke-linecap="round"/>
  <line x1="38" y1="35" x2="38" y2="43" stroke="#FEF08A" stroke-width="3" stroke-linecap="round"/>
</svg>"##,
        // 19: Феникс
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#F59E0B"/><stop offset="55%" stop-color="#EA580C"/><stop offset="100%" stop-color="#7C2D12"/></linearGradient></defs>
  <circle cx="32" cy="32" r="31" fill="url(#bg)"/>
  <path d="M32 14 C36 22 46 22 52 17 C49 29 43 35 36 37 L42 49 L32 43 L22 49 L28 37 C21 35 15 29 12 17 C18 22 28 22 32 14 Z" fill="#FEF08A"/>
  <path d="M32 22 C35 28 40 31 35 37 L32 42 L29 37 C24 31 29 28 32 22 Z" fill="#F97316"/>
</svg>"##,
    ];
    svg_colored(AVATARS[id % AVATARS.len()], size)
}
