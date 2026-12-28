//! Display configuration, EDID parsing, mode/scale selection, multi-monitor layout,
//! window relocation, and `favor-ctl outputs` JSON formatting.

use std::collections::BTreeMap;

use smithay::{
    reexports::calloop::RegistrationToken,
    utils::{Logical, Point, Rectangle, Size, Transform},
};
use favor_config::{Display as DisplayConfig, OutputConfig};

/// One display mode advertised by a connector or backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub preferred: bool,
}

/// Runtime state of a connected output (both enabled and disabled).
#[derive(Debug, Clone)]
pub struct OutputInfo {
    pub name: String,
    pub make: String,
    pub model: String,
    pub physical_mm: (u32, u32),
    pub enabled: bool,
    pub primary: bool,
    pub current: Option<DisplayMode>,
    pub modes: Vec<DisplayMode>,
    pub scale: f64,
    pub transform: String,
    pub position: (i32, i32),
    pub explicit_position: Option<(i32, i32)>,
    pub vrr_capable: bool,
    pub vrr: bool,
}

impl OutputInfo {
    /// Combined `"make model"` identifier used to recognize a display across ports.
    pub fn make_model(&self) -> String {
        format_make_model(&self.make, &self.model)
    }

    /// Logical size of this output for layout calculation.
    pub fn logical_size(&self) -> Size<i32, Logical> {
        let Some(mode) = self.current else {
            return Size::from((0, 0));
        };
        let transform = parse_transform(&self.transform).unwrap_or(Transform::Normal);
        logical_output_size(mode, self.scale, transform)
    }

    pub fn to_output_config(&self) -> OutputConfig {
        OutputConfig {
            name: self.name.clone(),
            make_model: self.make_model(),
            enabled: self.enabled,
            mode: self
                .current
                .map(|m| (m.width, m.height, m.refresh_mhz)),
            scale: self.scale,
            transform: self.transform.clone(),
            position: self.explicit_position,
            vrr: self.vrr,
            primary: self.primary,
        }
    }
}

/// Snapshot of an output's mutable display properties for `--try` rollback.
#[derive(Debug, Clone)]
pub struct OutputSnapshot {
    pub name: String,
    pub enabled: bool,
    pub primary: bool,
    pub current: Option<DisplayMode>,
    pub scale: f64,
    pub transform: String,
    pub explicit_position: Option<(i32, i32)>,
    pub vrr: bool,
}

impl From<&OutputInfo> for OutputSnapshot {
    fn from(o: &OutputInfo) -> Self {
        Self {
            name: o.name.clone(),
            enabled: o.enabled,
            primary: o.primary,
            current: o.current,
            scale: o.scale,
            transform: o.transform.clone(),
            explicit_position: o.explicit_position,
            vrr: o.vrr,
        }
    }
}

/// Active `--try <secs>` rollback timer and pre-trial snapshot.
#[derive(Debug)]
pub struct DisplayTrial {
    pub snapshots: Vec<OutputSnapshot>,
    pub timer_token: Option<RegistrationToken>,
}

/// Compositor-wide registry of connected displays and active trial state.
#[derive(Debug, Default)]
pub struct DisplayState {
    pub outputs: Vec<OutputInfo>,
    pub trial: Option<DisplayTrial>,
    /// Every monitor shows the main one's picture.
    pub mirror: bool,
    /// Modes the monitors had before mirroring changed them, restored on extend.
    pub premirror: Vec<(String, (u32, u32, u32))>,
}

impl DisplayState {
    pub fn get(&self, name: &str) -> Option<&OutputInfo> {
        self.outputs.iter().find(|o| o.name == name)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut OutputInfo> {
        self.outputs.iter_mut().find(|o| o.name == name)
    }

    /// Adds or updates a monitor. One that comes with `primary` set is the user's choice (saved
    /// in favor.toml) and takes over from a monitor made primary only because it was connected
    /// first — at boot the monitors appear one by one, in no fixed order.
    pub fn upsert(&mut self, info: OutputInfo) {
        let chosen = (info.enabled && info.primary).then(|| info.name.clone());
        if let Some(slot) = self.outputs.iter_mut().find(|o| o.name == info.name) {
            *slot = info;
        } else {
            self.outputs.push(info);
        }
        if let Some(name) = chosen {
            for o in &mut self.outputs {
                o.primary = o.name == name;
            }
        }
        self.ensure_single_primary();
    }

    pub fn remove(&mut self, name: &str) -> Option<OutputInfo> {
        let pos = self.outputs.iter().position(|o| o.name == name)?;
        let removed = self.outputs.remove(pos);
        self.ensure_single_primary();
        Some(removed)
    }

    pub fn primary_name(&self) -> Option<&str> {
        self.outputs
            .iter()
            .find(|o| o.enabled && o.primary)
            .or_else(|| self.outputs.iter().find(|o| o.enabled))
            .map(|o| o.name.as_str())
    }

    pub fn enabled_count(&self) -> usize {
        self.outputs.iter().filter(|o| o.enabled).count()
    }

    pub fn set_primary(&mut self, name: &str) -> Result<(), String> {
        let Some(target) = self.outputs.iter().find(|o| o.name == name) else {
            return Err(format!("unknown output: {name}"));
        };
        if !target.enabled {
            return Err(format!("cannot set disabled output {name} as primary"));
        }
        for out in &mut self.outputs {
            out.primary = out.name == name;
        }
        Ok(())
    }

    /// Guarantee that exactly one enabled output is marked primary whenever any output is enabled.
    pub fn ensure_single_primary(&mut self) {
        let mut seen_primary = false;
        for out in &mut self.outputs {
            if !out.enabled {
                out.primary = false;
            } else if out.primary {
                if seen_primary {
                    out.primary = false;
                } else {
                    seen_primary = true;
                }
            }
        }
        if !seen_primary {
            if let Some(first) = self.outputs.iter_mut().find(|o| o.enabled) {
                first.primary = true;
            }
        }
    }

    /// Names of the monitors showing the main one's picture (not the main one itself).
    pub fn mirror_names(&self) -> Vec<String> {
        if !self.mirror {
            return Vec::new();
        }
        self.outputs
            .iter()
            .filter(|o| o.enabled && !o.primary)
            .map(|o| o.name.clone())
            .collect()
    }

    /// The largest resolution every enabled monitor can show (for mirroring).
    pub fn common_mode(&self) -> Option<(u32, u32)> {
        let enabled: Vec<&OutputInfo> = self.outputs.iter().filter(|o| o.enabled).collect();
        let first = enabled.first()?;
        first
            .modes
            .iter()
            .map(|m| (m.width, m.height))
            .filter(|&(w, h)| enabled.iter().all(|o| o.modes.iter().any(|m| m.width == w && m.height == h)))
            .max_by_key(|&(w, h)| u64::from(w) * u64::from(h))
    }

    pub fn snapshot(&self) -> Vec<OutputSnapshot> {
        self.outputs.iter().map(OutputSnapshot::from).collect()
    }

    /// Recompute logical positions for all enabled outputs and write them back into `self.outputs`.
    pub fn recompute_positions(&mut self) -> Vec<(String, Point<i32, Logical>)> {
        self.ensure_single_primary();
        let inputs: Vec<LayoutInput> = self
            .outputs
            .iter()
            .filter(|o| o.enabled)
            .map(|o| LayoutInput {
                name: o.name.clone(),
                size: o.logical_size(),
                explicit_position: o.explicit_position,
                primary: o.primary,
            })
            .collect();
        let placed = if self.mirror {
            let at = inputs
                .iter()
                .find(|o| o.primary)
                .and_then(|o| o.explicit_position)
                .unwrap_or((0, 0));
            inputs.iter().map(|o| (o.name.clone(), Point::from(at))).collect()
        } else {
            compute_output_positions(&inputs)
        };
        for (name, pos) in &placed {
            if let Some(out) = self.get_mut(name) {
                out.position = (pos.x, pos.y);
            }
        }
        placed
    }

    /// Merge live output states into `existing` config, preserving entries for disconnected displays.
    pub fn merge_into_config(&self, existing: &DisplayConfig) -> DisplayConfig {
        let mut merged = existing.clone();
        for info in &self.outputs {
            let new_cfg = info.to_output_config();
            let mm = info.make_model();
            if let Some(slot) = merged.outputs.iter_mut().find(|c| {
                c.name == info.name || (!mm.is_empty() && !c.make_model.is_empty() && c.make_model == mm)
            }) {
                *slot = new_cfg;
            } else {
                merged.outputs.push(new_cfg);
            }
        }
        merged
    }

    /// Format the JSON array required by `favor-ctl outputs` and `favor-settings`.
    pub fn format_outputs_json(&self) -> String {
        let mut out = String::from("[");
        for (i, o) in self.outputs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('{');
            out.push_str("\"name\":");
            push_json_str(&mut out, &o.name);
            out.push_str(",\"make\":");
            push_json_str(&mut out, &o.make);
            out.push_str(",\"model\":");
            push_json_str(&mut out, &o.model);
            out.push_str(&format!(
                ",\"physical_mm\":[{},{}]",
                o.physical_mm.0, o.physical_mm.1
            ));
            out.push_str(&format!(",\"enabled\":{}", o.enabled));
            out.push_str(&format!(",\"primary\":{}", o.primary));
            if o.enabled {
                if let Some(cur) = o.current {
                    out.push_str(&format!(
                        ",\"current\":{{\"width\":{},\"height\":{},\"refresh_mhz\":{}}}",
                        cur.width, cur.height, cur.refresh_mhz
                    ));
                } else {
                    out.push_str(",\"current\":null");
                }
            } else {
                out.push_str(",\"current\":null");
            }
            out.push_str(",\"modes\":[");
            let grouped = group_modes_for_json(&o.modes);
            for (mi, gm) in grouped.iter().enumerate() {
                if mi > 0 {
                    out.push(',');
                }
                out.push_str(&format!(
                    "{{\"width\":{},\"height\":{},\"refresh_mhz\":[",
                    gm.width, gm.height
                ));
                for (ri, r) in gm.refresh_mhz.iter().enumerate() {
                    if ri > 0 {
                        out.push(',');
                    }
                    out.push_str(&r.to_string());
                }
                out.push_str(&format!("],\"preferred\":{}}}", gm.preferred));
            }
            out.push(']');
            out.push_str(&format!(",\"scale\":{}", format_scale_json(o.scale)));
            out.push_str(",\"transform\":");
            push_json_str(&mut out, &o.transform);
            out.push_str(&format!(",\"position\":[{},{}]", o.position.0, o.position.1));
            out.push_str(&format!(",\"vrr_capable\":{}", o.vrr_capable));
            out.push_str(&format!(",\"vrr\":{}", o.vrr));
            out.push('}');
        }
        out.push(']');
        out
    }
}

/// Grouped resolution entry for JSON output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedMode {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: Vec<u32>,
    pub preferred: bool,
}

/// Group raw modes into unique resolutions sorted by descending area, with refresh rates descending.
pub fn group_modes_for_json(modes: &[DisplayMode]) -> Vec<GroupedMode> {
    let mut map: BTreeMap<(u32, u32), (Vec<u32>, bool)> = BTreeMap::new();
    for m in modes {
        let entry = map.entry((m.width, m.height)).or_insert_with(|| (Vec::new(), false));
        if !entry.0.contains(&m.refresh_mhz) {
            entry.0.push(m.refresh_mhz);
        }
        if m.preferred {
            entry.1 = true;
        }
    }

    let mut result: Vec<GroupedMode> = map
        .into_iter()
        .map(|((width, height), (mut rates, preferred))| {
            rates.sort_unstable_by(|a, b| b.cmp(a));
            GroupedMode {
                width,
                height,
                refresh_mhz: rates,
                preferred,
            }
        })
        .collect();

    result.sort_by(|a, b| {
        let area_a = u64::from(a.width) * u64::from(a.height);
        let area_b = u64::from(b.width) * u64::from(b.height);
        area_b
            .cmp(&area_a)
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| b.height.cmp(&a.height))
    });
    result
}

/// Format `"make model"`, returning empty string if both are empty or `"Unknown"`.
pub fn format_make_model(make: &str, model: &str) -> String {
    fn clean(s: &str) -> &str {
        let t = s.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("unknown") {
            ""
        } else {
            t
        }
    }
    let mk = clean(make);
    let md = clean(model);
    match (mk, md) {
        ("", "") => String::new(),
        (a, "") => a.to_string(),
        ("", b) => b.to_string(),
        (a, b) => format!("{a} {b}"),
    }
}

/// Find a saved [`OutputConfig`] matching `name` first, or falling back to `make_model`
/// so a monitor plugged into a different connector keeps its settings.
pub fn find_saved_output_config<'a>(
    cfg: &'a DisplayConfig,
    name: &str,
    make_model: &str,
) -> Option<&'a OutputConfig> {
    cfg.outputs.iter().find(|o| o.name == name).or_else(|| {
        if make_model.is_empty() {
            None
        } else {
            cfg.outputs
                .iter()
                .find(|o| !o.make_model.is_empty() && o.make_model == make_model)
        }
    })
}

/// Parse EDID v1.x bytes into `(make, model)` (3-letter PNP ID and ASCII monitor name descriptor).
pub fn parse_edid(data: &[u8]) -> Option<(String, String)> {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if data.len() < 128 || data[..8] != HEADER {
        return None;
    }

    // Bytes 8..10: big-endian 16-bit packed 3-letter PNP manufacturer ID.
    let raw_id = u16::from_be_bytes([data[8], data[9]]);
    let c1 = ((raw_id >> 10) & 0x1F) as u8;
    let c2 = ((raw_id >> 5) & 0x1F) as u8;
    let c3 = (raw_id & 0x1F) as u8;
    let make = if (1..=26).contains(&c1) && (1..=26).contains(&c2) && (1..=26).contains(&c3) {
        let mut s = String::with_capacity(3);
        s.push((b'A' + c1 - 1) as char);
        s.push((b'A' + c2 - 1) as char);
        s.push((b'A' + c3 - 1) as char);
        s
    } else {
        String::new()
    };

    // Four 18-byte descriptor blocks at offsets 54, 72, 90, 108.
    let mut model = String::new();
    for offset in [54usize, 72, 90, 108] {
        let block = &data[offset..offset + 18];
        if block[0] == 0 && block[1] == 0 && block[2] == 0 && block[3] == 0xFC {
            let text_bytes = &block[5..18];
            let end = text_bytes
                .iter()
                .position(|&b| b == 0x0A || b == 0x00)
                .unwrap_or(text_bytes.len());
            let parsed = String::from_utf8_lossy(&text_bytes[..end]).trim().to_string();
            if !parsed.is_empty() {
                model = parsed;
                break;
            }
        }
    }

    if model.is_empty() {
        let product = u16::from_le_bytes([data[10], data[11]]);
        if product != 0 {
            model = format!("{product:04X}");
        }
    }

    if make.is_empty() && model.is_empty() {
        None
    } else {
        Some((make, model))
    }
}

/// Select the default mode: preferred resolution with the highest refresh rate at that resolution.
/// Falls back to the highest-area mode with the highest refresh rate if none is preferred.
pub fn select_default_mode(modes: &[DisplayMode]) -> Option<DisplayMode> {
    if modes.is_empty() {
        return None;
    }

    if let Some(pref) = modes
        .iter()
        .filter(|m| m.preferred)
        .max_by(|a, b| {
            let area_a = u64::from(a.width) * u64::from(a.height);
            let area_b = u64::from(b.width) * u64::from(b.height);
            area_a
                .cmp(&area_b)
                .then_with(|| a.refresh_mhz.cmp(&b.refresh_mhz))
        })
    {
        return modes
            .iter()
            .filter(|m| m.width == pref.width && m.height == pref.height)
            .max_by_key(|m| m.refresh_mhz)
            .copied();
    }

    modes
        .iter()
        .max_by(|a, b| {
            let area_a = u64::from(a.width) * u64::from(a.height);
            let area_b = u64::from(b.width) * u64::from(b.height);
            area_a
                .cmp(&area_b)
                .then_with(|| a.refresh_mhz.cmp(&b.refresh_mhz))
        })
        .copied()
}

/// `select_default_mode` among the modes the pen of the screen works in.
pub fn select_default_mode_for_pen(modes: &[DisplayMode], pen_max_hz: Option<u32>) -> Option<DisplayMode> {
    let Some(max) = pen_max_hz else { return select_default_mode(modes) };
    let slow: Vec<DisplayMode> = modes.iter().copied().filter(|m| m.refresh_mhz <= max * 1000 + 500).collect();
    select_default_mode(if slow.is_empty() { modes } else { &slow })
}

/// Find the mode matching `(width, height)` and optional `refresh_mhz` (within 1 Hz tolerance).
/// When `refresh_mhz` is `None`, selects the highest refresh rate for `(width, height)`.
pub fn match_mode(
    modes: &[DisplayMode],
    width: u32,
    height: u32,
    refresh_mhz: Option<u32>,
) -> Option<DisplayMode> {
    let mut matching: Vec<DisplayMode> = modes
        .iter()
        .copied()
        .filter(|m| m.width == width && m.height == height)
        .collect();
    if matching.is_empty() {
        return None;
    }

    match refresh_mhz {
        Some(target_mhz) => matching
            .into_iter()
            .filter(|m| m.refresh_mhz.abs_diff(target_mhz) <= 1000)
            .min_by_key(|m| m.refresh_mhz.abs_diff(target_mhz)),
        None => {
            matching.sort_by_key(|m| m.refresh_mhz);
            matching.pop()
        }
    }
}

/// Automatic scale factor from physical dimensions and pixel resolution. Full HD laptops
/// (13–17″, ≈130–170 DPI) stay at 100 % like in Ubuntu/GNOME; only real HiDPI panels get more:
/// 125 % above 170 DPI, 150 % above 200, 200 % above 235, 250 % above 300.
pub fn auto_scale_for_dpi(width_px: u32, height_px: u32, phys_w_mm: u32, phys_h_mm: u32) -> f64 {
    if width_px == 0 || height_px == 0 || phys_w_mm == 0 || phys_h_mm == 0 {
        return 1.0;
    }
    let diag_px = ((width_px as f64).powi(2) + (height_px as f64).powi(2)).sqrt();
    let diag_in = (((phys_w_mm as f64).powi(2) + (phys_h_mm as f64).powi(2)).sqrt()) / 25.4;
    if diag_in <= 0.0 {
        return 1.0;
    }
    let dpi = diag_px / diag_in;
    if dpi > 300.0 {
        2.5
    } else if dpi > 235.0 {
        2.0
    } else if dpi > 200.0 {
        1.5
    } else if dpi > 170.0 {
        1.25
    } else {
        1.0
    }
}

/// Clamp scale to `1.0..=3.0` and snap to increments of `0.25`.
pub fn sanitize_scale(scale: f64) -> f64 {
    if !scale.is_finite() {
        return 1.0;
    }
    let clamped = scale.clamp(1.0, 3.0);
    (clamped * 4.0).round() / 4.0
}

/// Parse a scale string and validate it is within `1.0..=3.0` (step `0.25`).
pub fn parse_scale(raw: &str) -> Result<f64, String> {
    let val = raw
        .parse::<f64>()
        .map_err(|_| format!("invalid scale value: {raw}"))?;
    if !val.is_finite() || !(1.0..=3.0).contains(&val) {
        return Err(format!("scale must be between 1.0 and 3.0, got {raw}"));
    }
    let snapped = sanitize_scale(val);
    if (val - snapped).abs() > 0.01 {
        return Err(format!("scale must be in steps of 0.25 (got {raw})"));
    }
    Ok(snapped)
}

/// Parse `"normal"`, `"90"`, `"180"`, `"270"` into Smithay's [`Transform`].
pub fn parse_transform(s: &str) -> Option<Transform> {
    match s.trim().to_ascii_lowercase().as_str() {
        "normal" | "0" => Some(Transform::Normal),
        "90" => Some(Transform::_90),
        "180" => Some(Transform::_180),
        "270" => Some(Transform::_270),
        _ => None,
    }
}

/// Canonical string name for a [`Transform`].
pub fn transform_to_str(t: Transform) -> &'static str {
    match t {
        Transform::Normal | Transform::Flipped | Transform::Flipped180 => "normal",
        Transform::_90 | Transform::Flipped90 => "90",
        Transform::_180 => "180",
        Transform::_270 | Transform::Flipped270 => "270",
    }
}

/// Compute logical output size after applying rotation and fractional scale.
pub fn logical_output_size(mode: DisplayMode, scale: f64, transform: Transform) -> Size<i32, Logical> {
    let phys: Size<i32, smithay::utils::Physical> = (mode.width as i32, mode.height as i32).into();
    let rotated = transform.transform_size(phys);
    let safe_scale = sanitize_scale(scale);
    let logical: Size<i32, Logical> = rotated.to_f64().to_logical(safe_scale).to_i32_round();
    Size::from((logical.w.max(1), logical.h.max(1)))
}

/// Input entry for [`compute_output_positions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutInput {
    pub name: String,
    pub size: Size<i32, Logical>,
    pub explicit_position: Option<(i32, i32)>,
    pub primary: bool,
}

/// Compute logical positions for enabled outputs.
///
/// Outputs with explicit configured positions keep them; remaining outputs are placed
/// left-to-right starting at `(0, 0)` (or to the right of explicitly placed outputs),
/// with the primary output placed first when auto-positioned.
pub fn compute_output_positions(outputs: &[LayoutInput]) -> Vec<(String, Point<i32, Logical>)> {
    struct PlacedOutput {
        name: String,
        loc: Point<i32, Logical>,
        size: Size<i32, Logical>,
    }

    let mut placed: Vec<PlacedOutput> = Vec::with_capacity(outputs.len());

    // Place outputs that have explicit coordinates first.
    let mut auto_indices: Vec<usize> = Vec::new();
    for (idx, o) in outputs.iter().enumerate() {
        if let Some((x, y)) = o.explicit_position {
            placed.push(PlacedOutput {
                name: o.name.clone(),
                loc: Point::from((x, y)),
                size: o.size,
            });
        } else {
            auto_indices.push(idx);
        }
    }

    // Place primary output first among auto-positioned outputs so it gets (0, 0) by default.
    auto_indices.sort_by_key(|&idx| (!outputs[idx].primary, idx));

    let mut next_x = placed
        .iter()
        .map(|p| p.loc.x + p.size.w)
        .max()
        .unwrap_or(0);

    for idx in auto_indices {
        let o = &outputs[idx];
        placed.push(PlacedOutput {
            name: o.name.clone(),
            loc: Point::from((next_x, 0)),
            size: o.size,
        });
        next_x += o.size.w.max(1);
    }

    // The layout starts at (0, 0): a saved position of a monitor that is now alone (its
    // neighbour unplugged, or moved to another GPU) left a gap at the origin. X11 programs map
    // the root window from the origin, so Wine put the cursor beside its windows and clicks
    // missed (the Xbox app did nothing); absolute pointers could not reach the screen.
    let min_x = placed.iter().map(|p| p.loc.x).min().unwrap_or(0);
    let min_y = placed.iter().map(|p| p.loc.y).min().unwrap_or(0);
    for p in &mut placed {
        p.loc.x -= min_x;
        p.loc.y -= min_y;
    }

    // Return in original output order.
    outputs
        .iter()
        .filter_map(|o| {
            placed
                .iter()
                .find(|p| p.name == o.name)
                .map(|p| (p.name.clone(), p.loc))
        })
        .collect()
}

/// Where a window of `old_output` goes on `target_output`. The free room around it is shared out as
/// before: a window in the middle stays in the middle, one at an edge at that edge, and on the way
/// back it returns to its place.
pub fn relocate_window_rect(
    window_rect: Rectangle<i32, Logical>,
    old_output: Rectangle<i32, Logical>,
    target_output: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let along = |at: i32, len: i32, old: (i32, i32), new: (i32, i32)| {
        let room = |total: i32| f64::from((total - len).max(0));
        let part = if room(old.1) > 0.0 { (f64::from(at - old.0) / room(old.1)).clamp(0.0, 1.0) } else { 0.5 };
        new.0 + (part * room(new.1)).round() as i32
    };
    let (w, old, new) = (window_rect, old_output, target_output);
    Point::from((
        along(w.loc.x, w.size.w, (old.loc.x, old.size.w), (new.loc.x, new.size.w)),
        along(w.loc.y, w.size.h, (old.loc.y, old.size.h), (new.loc.y, new.size.h)),
    ))
}

/// Parsed subcommand of `output <name> ...`.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputAction {
    Mode {
        width: u32,
        height: u32,
        refresh_mhz: Option<u32>,
    },
    Scale(f64),
    Transform(String),
    Enable,
    Disable,
    Primary,
    Position(i32, i32),
    Vrr(bool),
}

/// Parsed `output <name> <action> [--try <secs>]` IPC command.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputCommand {
    pub name: String,
    pub action: OutputAction,
    pub try_secs: Option<u64>,
}

/// Parse arguments after the leading `output` keyword.
pub fn parse_output_command(rest: &str) -> Result<OutputCommand, String> {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.len() < 2 {
        return Err(
            "usage: output <name> <mode|scale|transform|enable|disable|primary|position|vrr> ... [--try <sec>]"
                .to_string(),
        );
    }

    let name = tokens[0].to_string();
    let mut try_secs: Option<u64> = None;
    let mut core_tokens: Vec<&str> = Vec::with_capacity(tokens.len() - 1);
    let mut i = 1usize;
    while i < tokens.len() {
        if tokens[i] == "--try" {
            let Some(sec_str) = tokens.get(i + 1) else {
                return Err("--try requires a duration in seconds".to_string());
            };
            let secs = sec_str
                .parse::<u64>()
                .map_err(|_| format!("invalid --try duration: {sec_str}"))?;
            if secs == 0 || secs > 300 {
                return Err("--try duration must be between 1 and 300 seconds".to_string());
            }
            try_secs = Some(secs);
            i += 2;
        } else {
            core_tokens.push(tokens[i]);
            i += 1;
        }
    }

    if core_tokens.is_empty() {
        return Err("missing output action".to_string());
    }

    let action = match core_tokens[0] {
        "mode" => {
            if core_tokens.len() != 2 {
                return Err("usage: output <name> mode <w>x<h>[@<hz>] [--try <sec>]".to_string());
            }
            let (width, height, refresh_mhz) = parse_mode_spec(core_tokens[1])?;
            OutputAction::Mode {
                width,
                height,
                refresh_mhz,
            }
        }
        "scale" => {
            if core_tokens.len() != 2 {
                return Err("usage: output <name> scale <1.0..3.0>".to_string());
            }
            OutputAction::Scale(parse_scale(core_tokens[1])?)
        }
        "transform" => {
            if core_tokens.len() != 2 {
                return Err("usage: output <name> transform <normal|90|180|270>".to_string());
            }
            let norm = core_tokens[1].to_ascii_lowercase();
            let canonical = match norm.as_str() {
                "normal" | "0" => "normal",
                "90" => "90",
                "180" => "180",
                "270" => "270",
                _ => return Err(format!("invalid transform: {}", core_tokens[1])),
            };
            OutputAction::Transform(canonical.to_string())
        }
        "enable" => {
            if core_tokens.len() != 1 {
                return Err("usage: output <name> enable".to_string());
            }
            OutputAction::Enable
        }
        "disable" => {
            if core_tokens.len() != 1 {
                return Err("usage: output <name> disable".to_string());
            }
            OutputAction::Disable
        }
        "primary" => {
            if core_tokens.len() != 1 {
                return Err("usage: output <name> primary".to_string());
            }
            OutputAction::Primary
        }
        "position" => {
            if core_tokens.len() == 2 {
                let (xs, ys) = core_tokens[1]
                    .split_once(',')
                    .ok_or_else(|| "usage: output <name> position <x>,<y>".to_string())?;
                let x = xs
                    .parse::<i32>()
                    .map_err(|_| format!("invalid x coordinate: {xs}"))?;
                let y = ys
                    .parse::<i32>()
                    .map_err(|_| format!("invalid y coordinate: {ys}"))?;
                OutputAction::Position(x, y)
            } else if core_tokens.len() == 3 {
                let x = core_tokens[1]
                    .parse::<i32>()
                    .map_err(|_| format!("invalid x coordinate: {}", core_tokens[1]))?;
                let y = core_tokens[2]
                    .parse::<i32>()
                    .map_err(|_| format!("invalid y coordinate: {}", core_tokens[2]))?;
                OutputAction::Position(x, y)
            } else {
                return Err("usage: output <name> position <x>,<y>".to_string());
            }
        }
        "vrr" => {
            if core_tokens.len() != 2 {
                return Err("usage: output <name> vrr <on|off>".to_string());
            }
            let enabled = match core_tokens[1].to_ascii_lowercase().as_str() {
                "on" | "true" | "1" => true,
                "off" | "false" | "0" => false,
                other => return Err(format!("invalid vrr value: {other}")),
            };
            OutputAction::Vrr(enabled)
        }
        other => return Err(format!("unknown output action: {other}")),
    };

    Ok(OutputCommand {
        name,
        action,
        try_secs,
    })
}

/// Parse `<w>x<h>` or `<w>x<h>@<hz>` (where `<hz>` may be integer or decimal, e.g. `60` or `59.94`).
pub fn parse_mode_spec(spec: &str) -> Result<(u32, u32, Option<u32>), String> {
    let (res_part, hz_part) = match spec.split_once('@') {
        Some((r, h)) => (r, Some(h)),
        None => (spec, None),
    };
    let (w_str, h_str) = res_part
        .split_once('x')
        .or_else(|| res_part.split_once('X'))
        .ok_or_else(|| format!("invalid mode specification: {spec}"))?;
    let width = w_str
        .parse::<u32>()
        .map_err(|_| format!("invalid mode width: {w_str}"))?;
    let height = h_str
        .parse::<u32>()
        .map_err(|_| format!("invalid mode height: {h_str}"))?;
    if width == 0 || height == 0 {
        return Err(format!("mode dimensions must be positive: {spec}"));
    }

    let refresh_mhz = match hz_part {
        Some(h) => {
            let hz_str = h.trim_end_matches("Hz").trim_end_matches("hz");
            let hz = hz_str
                .parse::<f64>()
                .map_err(|_| format!("invalid refresh rate: {h}"))?;
            if !hz.is_finite() || hz <= 0.0 {
                return Err(format!("refresh rate must be positive: {h}"));
            }
            Some((hz * 1000.0).round() as u32)
        }
        None => None,
    };

    Ok((width, height, refresh_mhz))
}

fn format_scale_json(scale: f64) -> String {
    let s = sanitize_scale(scale);
    if ((s * 2.0) - (s * 2.0).round()).abs() < 1e-6 {
        format!("{:.1}", s)
    } else {
        format!("{:.2}", s)
    }
}

fn push_json_str(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_default_mode_picks_preferred_resolution_highest_refresh() {
        let modes = vec![
            DisplayMode { width: 1920, height: 1080, refresh_mhz: 144_000, preferred: false },
            DisplayMode { width: 2560, height: 1600, refresh_mhz: 60_000, preferred: true },
            DisplayMode { width: 2560, height: 1600, refresh_mhz: 165_000, preferred: false },
            DisplayMode { width: 3840, height: 2160, refresh_mhz: 60_000, preferred: false },
        ];
        let picked = select_default_mode(&modes).expect("mode selected");
        assert_eq!(picked.width, 2560);
        assert_eq!(picked.height, 1600);
        assert_eq!(picked.refresh_mhz, 165_000);
    }

    #[test]
    fn a_screen_with_a_pen_starts_at_the_rate_the_pen_works_at() {
        let mode = |hz: u32| DisplayMode { width: 1904, height: 3040, refresh_mhz: hz * 1000, preferred: hz == 120 };
        let modes = [120, 60, 30, 165, 144, 90].map(mode);
        assert_eq!(select_default_mode_for_pen(&modes, Some(120)).unwrap().refresh_mhz, 120_000);
        assert_eq!(select_default_mode_for_pen(&modes, None).unwrap().refresh_mhz, 165_000);
        // No such rate: the screen still lights up.
        assert_eq!(select_default_mode_for_pen(&modes, Some(10)).unwrap().refresh_mhz, 165_000);
    }

    #[test]
    fn select_default_mode_falls_back_to_largest_area_and_highest_rate() {
        let modes = vec![
            DisplayMode { width: 1280, height: 800, refresh_mhz: 75_000, preferred: false },
            DisplayMode { width: 1920, height: 1080, refresh_mhz: 60_000, preferred: false },
            DisplayMode { width: 1920, height: 1080, refresh_mhz: 120_000, preferred: false },
        ];
        let picked = select_default_mode(&modes).expect("mode selected");
        assert_eq!((picked.width, picked.height, picked.refresh_mhz), (1920, 1080, 120_000));
    }

    #[test]
    fn auto_scale_by_dpi_thresholds() {
        // Unknown physical size -> 1.0
        assert_eq!(auto_scale_for_dpi(1920, 1080, 0, 0), 1.0);
        // 24" 1920x1080 (~92 DPI) -> 1.0
        assert_eq!(auto_scale_for_dpi(1920, 1080, 531, 299), 1.0);
        // 15.6" 1920x1080 (~141 DPI) and 14" 1920x1080 (~157 DPI) laptops -> 1.0
        assert_eq!(auto_scale_for_dpi(1920, 1080, 344, 194), 1.0);
        assert_eq!(auto_scale_for_dpi(1920, 1080, 309, 174), 1.0);
        // 16" 2560x1600 (~189 DPI) -> 1.25
        assert_eq!(auto_scale_for_dpi(2560, 1600, 344, 215), 1.25);
        // 13.3" 2560x1600 (~227 DPI) -> 1.5
        assert_eq!(auto_scale_for_dpi(2560, 1600, 286, 179), 1.5);
        // 14" 2880x1800 (~243 DPI, > 190) -> 2.0
        assert!(auto_scale_for_dpi(2880, 1800, 302, 189) >= 2.0);
        assert_eq!(auto_scale_for_dpi(2880, 1800, 302, 189), 2.0);
    }

    #[test]
    fn compute_output_positions_left_to_right_with_primary_first_and_explicit_override() {
        let inputs = vec![
            LayoutInput {
                name: "HDMI-A-1".into(),
                size: (1920, 1080).into(),
                explicit_position: None,
                primary: false,
            },
            LayoutInput {
                name: "eDP-1".into(),
                size: (1707, 1067).into(),
                explicit_position: None,
                primary: true,
            },
        ];
        let pos = compute_output_positions(&inputs);
        assert_eq!(pos[0], ("HDMI-A-1".into(), Point::from((1707, 0))));
        assert_eq!(pos[1], ("eDP-1".into(), Point::from((0, 0))));

        let explicit = vec![
            LayoutInput {
                name: "eDP-1".into(),
                size: (1280, 800).into(),
                explicit_position: Some((1920, 200)),
                primary: true,
            },
            LayoutInput {
                name: "DP-1".into(),
                size: (1920, 1080).into(),
                explicit_position: Some((0, 0)),
                primary: false,
            },
        ];
        let pos2 = compute_output_positions(&explicit);
        assert_eq!(pos2[0], ("eDP-1".into(), Point::from((1920, 200))));
        assert_eq!(pos2[1], ("DP-1".into(), Point::from((0, 0))));
    }

    #[test]
    fn compute_output_positions_starts_the_layout_at_the_origin() {
        // The left monitor of a saved pair is unplugged: the right one moves to (0, 0).
        let alone = vec![LayoutInput {
            name: "HDMI-A-3".into(),
            size: (1920, 1080).into(),
            explicit_position: Some((1920, 0)),
            primary: true,
        }];
        assert_eq!(compute_output_positions(&alone), vec![("HDMI-A-3".into(), Point::from((0, 0)))]);

        // Saved positions keep their arrangement, shifted as a whole.
        let pair = vec![
            LayoutInput {
                name: "DP-1".into(),
                size: (1920, 1080).into(),
                explicit_position: Some((-1920, 300)),
                primary: false,
            },
            LayoutInput {
                name: "HDMI-A-1".into(),
                size: (1920, 1080).into(),
                explicit_position: Some((0, 0)),
                primary: true,
            },
        ];
        assert_eq!(
            compute_output_positions(&pair),
            vec![("DP-1".into(), Point::from((0, 300))), ("HDMI-A-1".into(), Point::from((1920, 0)))]
        );
    }

    #[test]
    fn relocate_window_rect_preserves_relative_position_and_clamps() {
        let old = Rectangle::new((1920, 0).into(), (1920, 1080).into());
        let target = Rectangle::new((0, 0).into(), (1280, 800).into());

        // In the middle it stays in the middle.
        let win = Rectangle::new((1920 + 760, 390).into(), (400, 300).into());
        let moved = relocate_window_rect(win, old, target);
        assert_eq!(moved, Point::from((440, 250)));

        // There and back again, past a panel at the top of one of them: the same place.
        let panel = Rectangle::new((1920, 34).into(), (1920, 1046).into());
        let win = Rectangle::new((1920 + 560, 238).into(), (800, 638).into());
        let there = Rectangle::new(relocate_window_rect(win, panel, target), win.size);
        assert_eq!(relocate_window_rect(there, target, panel), win.loc);

        // Window near bottom-right corner gets clamped inside target bounds.
        let corner = Rectangle::new((1920 + 1800, 1000).into(), (500, 400).into());
        let clamped = relocate_window_rect(corner, old, target);
        assert_eq!(clamped, Point::from((1280 - 500, 800 - 400)));
    }

    #[test]
    fn parse_output_commands_valid_and_invalid() {
        assert_eq!(
            parse_output_command("eDP-1 mode 1920x1080@60 --try 15"),
            Ok(OutputCommand {
                name: "eDP-1".into(),
                action: OutputAction::Mode {
                    width: 1920,
                    height: 1080,
                    refresh_mhz: Some(60_000),
                },
                try_secs: Some(15),
            })
        );
        assert_eq!(
            parse_output_command("DP-1 mode 2560x1440@59.94"),
            Ok(OutputCommand {
                name: "DP-1".into(),
                action: OutputAction::Mode {
                    width: 2560,
                    height: 1440,
                    refresh_mhz: Some(59_940),
                },
                try_secs: None,
            })
        );
        assert_eq!(
            parse_output_command("eDP-1 scale 1.5"),
            Ok(OutputCommand {
                name: "eDP-1".into(),
                action: OutputAction::Scale(1.5),
                try_secs: None,
            })
        );
        assert_eq!(
            parse_output_command("eDP-1 transform 90 --try 15"),
            Ok(OutputCommand {
                name: "eDP-1".into(),
                action: OutputAction::Transform("90".into()),
                try_secs: Some(15),
            })
        );
        assert_eq!(
            parse_output_command("HDMI-A-1 disable"),
            Ok(OutputCommand {
                name: "HDMI-A-1".into(),
                action: OutputAction::Disable,
                try_secs: None,
            })
        );
        assert_eq!(
            parse_output_command("HDMI-A-1 enable"),
            Ok(OutputCommand {
                name: "HDMI-A-1".into(),
                action: OutputAction::Enable,
                try_secs: None,
            })
        );
        assert_eq!(
            parse_output_command("HDMI-A-1 primary"),
            Ok(OutputCommand {
                name: "HDMI-A-1".into(),
                action: OutputAction::Primary,
                try_secs: None,
            })
        );
        assert_eq!(
            parse_output_command("HDMI-A-1 position 1920,0"),
            Ok(OutputCommand {
                name: "HDMI-A-1".into(),
                action: OutputAction::Position(1920, 0),
                try_secs: None,
            })
        );

        assert!(parse_output_command("").is_err());
        assert!(parse_output_command("eDP-1").is_err());
        assert!(parse_output_command("eDP-1 scale 0.5").is_err());
        assert!(parse_output_command("eDP-1 scale 1.3").is_err());
        assert!(parse_output_command("eDP-1 transform 45").is_err());
        assert!(parse_output_command("eDP-1 mode bad").is_err());
        assert!(parse_output_command("eDP-1 mode 1920x1080@60 --try 0").is_err());
        assert!(parse_output_command("eDP-1 position 1920").is_err());
    }

    #[test]
    fn edid_parsing_extracts_pnp_and_monitor_name() {
        let mut edid = [0u8; 128];
        edid[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        // "BOE" -> B=2, O=15, E=5 -> (2<<10)|(15<<5)|5 = 0x09E5
        edid[8] = 0x09;
        edid[9] = 0xE5;
        // Descriptor block at offset 54 with tag 0xFC (monitor name)
        edid[54..58].copy_from_slice(&[0x00, 0x00, 0x00, 0xFC]);
        edid[59..68].copy_from_slice(b"NE160QDM\n");
        let (make, model) = parse_edid(&edid).expect("valid EDID");
        assert_eq!(make, "BOE");
        assert_eq!(model, "NE160QDM");
    }

    #[test]
    fn saved_primary_wins_whatever_order_monitors_appear_in() {
        let out = |name: &str, primary: bool| OutputInfo {
            name: name.into(),
            make: String::new(),
            model: String::new(),
            physical_mm: (0, 0),
            enabled: true,
            primary,
            current: None,
            modes: vec![],
            scale: 1.0,
            transform: "normal".into(),
            position: (0, 0),
            explicit_position: None,
            vrr_capable: false,
            vrr: false,
        };
        let mut state = DisplayState::default();
        state.upsert(out("DP-1", false));
        assert_eq!(state.primary_name(), Some("DP-1"));
        state.upsert(out("HDMI-A-1", true));
        assert_eq!(state.primary_name(), Some("HDMI-A-1"));
        let mut state = DisplayState::default();
        state.upsert(out("HDMI-A-1", true));
        state.upsert(out("DP-1", false));
        assert_eq!(state.primary_name(), Some("HDMI-A-1"));
    }

    #[test]
    fn json_outputs_matches_settings_format() {
        let mut state = DisplayState::default();
        state.upsert(OutputInfo {
            name: "eDP-1".into(),
            make: "BOE".into(),
            model: "NE160QDM".into(),
            physical_mm: (344, 215),
            enabled: true,
            primary: true,
            current: Some(DisplayMode {
                width: 2560,
                height: 1600,
                refresh_mhz: 165_000,
                preferred: true,
            }),
            modes: vec![
                DisplayMode { width: 1920, height: 1200, refresh_mhz: 60_000, preferred: false },
                DisplayMode { width: 2560, height: 1600, refresh_mhz: 60_000, preferred: false },
                DisplayMode { width: 2560, height: 1600, refresh_mhz: 165_000, preferred: true },
            ],
            scale: 1.5,
            transform: "normal".into(),
            position: (0, 0),
            explicit_position: None,
            vrr_capable: true,
            vrr: false,
        });
        let json = state.format_outputs_json();
        assert_eq!(
            json,
            r#"[{"name":"eDP-1","make":"BOE","model":"NE160QDM","physical_mm":[344,215],"enabled":true,"primary":true,"current":{"width":2560,"height":1600,"refresh_mhz":165000},"modes":[{"width":2560,"height":1600,"refresh_mhz":[165000,60000],"preferred":true},{"width":1920,"height":1200,"refresh_mhz":[60000],"preferred":false}],"scale":1.5,"transform":"normal","position":[0,0],"vrr_capable":true,"vrr":false}]"#
        );
    }
}
