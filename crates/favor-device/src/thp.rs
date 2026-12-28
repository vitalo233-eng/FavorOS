//! Touch screens that send raw frames (NT36532 of the Xiaomi Pad 8 Pro): where the electrodes lie
//! and how the pens measure is written in the factory partition of the tablet, in a file for each
//! maker of the panel. From it comes the calibration that piano-thp-live reads.

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const ROWS: usize = 40;
const COLUMNS: usize = 60;
const UNITS: i64 = 10;

fn bad(m: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, m.into())
}

/// `section.key` → value; a value in braces and one that ends in `\` go on over several lines.
struct Settings(HashMap<String, String>);

impl Settings {
    fn parse(text: &str) -> Result<Self> {
        let (mut all, mut section, mut line) = (HashMap::new(), String::new(), String::new());
        for l in text.lines() {
            let l = l.split('#').next().unwrap_or("").trim();
            if l.is_empty() {
                continue;
            }
            let part = l.strip_suffix('\\');
            line += part.unwrap_or(l);
            if part.is_some() || (line.contains('{') && !line.contains('}')) {
                continue;
            }
            match line.split_once('=') {
                Some((k, v)) => {
                    let key = format!("{section}.{}", k.trim());
                    if all.insert(key.clone(), v.trim().to_string()).is_some() {
                        return Err(bad(format!("{key} is there twice")));
                    }
                }
                None => section = line.trim().to_string(),
            }
            line.clear();
        }
        if line.is_empty() { Ok(Self(all)) } else { Err(bad("the file ends in the middle of a value")) }
    }

    fn text(&self, key: &str) -> Result<&str> {
        self.0.get(key).map(String::as_str).ok_or_else(|| bad(format!("no {key}")))
    }

    fn number(&self, key: &str) -> Result<i64> {
        self.text(key)?.parse::<i32>().map(i64::from).map_err(|_| bad(format!("{key} is not a number")))
    }

    fn numbers(&self, key: &str, len: usize) -> Result<Vec<i64>> {
        let list = self.text(key)?.strip_prefix('{').and_then(|t| t.strip_suffix('}')).ok_or_else(|| bad(format!("{key} is not a list")))?;
        let all: Vec<i64> = list
            .trim()
            .trim_end_matches(',')
            .split(',')
            .map(|n| n.trim().parse::<i32>().map(i64::from))
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| bad(format!("{key} is not a list of numbers")))?;
        if all.len() == len { Ok(all) } else { Err(bad(format!("{key} has {} numbers, not {len}", all.len()))) }
    }

    /// The full name of a key whose section does not matter; it must be the only one.
    fn whole(&self, key: &str) -> Result<String> {
        let mut found = self.0.keys().filter(|k| k.rsplit('.').next() == Some(key));
        match (found.next(), found.next()) {
            (Some(k), None) => Ok(k.clone()),
            (None, _) => Err(bad(format!("no {key}"))),
            _ => Err(bad(format!("{key} is there twice"))),
        }
    }

    fn only(&self, key: &str) -> Result<i64> {
        self.number(&self.whole(key)?)
    }
}

/// The rows and columns of electrodes in points of the screen, if the two tables say no more than that.
fn maps(s: &Settings, extent: (i64, i64)) -> Result<(Vec<i64>, Vec<i64>)> {
    let x = s.numbers(&s.whole("default_mapping_x")?, ROWS * COLUMNS)?;
    let y = s.numbers(&s.whole("default_mapping_y")?, ROWS * COLUMNS)?;
    let rows: Vec<i64> = x.iter().step_by(COLUMNS).copied().collect();
    let columns = y[..COLUMNS].to_vec();
    if (0..ROWS * COLUMNS).any(|i| x[i] != rows[i / COLUMNS] || y[i] != columns[i % COLUMNS]) {
        return Err(bad("the electrodes do not lie in rows and columns"));
    }
    for (map, end) in [(&rows, extent.0), (&columns, extent.1)] {
        if map[0] < 0 || map[map.len() - 1] >= end || map.windows(2).any(|w| w[0] >= w[1]) {
            return Err(bad("the electrodes lie outside the screen"));
        }
    }
    Ok((rows, columns))
}

fn one(s: &Settings, keys: [&str; 4]) -> Result<i64> {
    let v = s.only(keys[0])?;
    if keys.iter().all(|k| s.only(k).is_ok_and(|x| x == v)) { Ok(v) } else { Err(bad("the four edges differ")) }
}

/// Facts of the pen of this maker (the number is in the file): 3 is the P81c, 1 the M80p.
fn pen(s: &Settings, vendor: i64, rows: &[i64], columns: &[i64]) -> Result<Value> {
    for (key, want) in [
        ("hw.x_flip", 0), ("hw.y_flip", 0), ("hw.xy_flip", 0), ("project_infor.super_resolution", 100),
        ("stylus.stylus_num_col1", 12), ("stylus.stylus_num_row1", 40), ("stylus.stylus_num_col2", 60),
        ("stylus.stylus_num_row2", 8), ("stylus.stylus_en", 1),
    ] {
        if s.number(key)? != want {
            return Err(bad(format!("{key} is not {want}")));
        }
    }
    let mut of = ["stylus", "stylus_2", "stylus_3"].into_iter().filter(|p| s.number(&format!("stylus.{p}_vendor_id")).is_ok_and(|v| v == vendor));
    let (Some(own), None) = (of.next(), of.next()) else { return Err(bad(format!("no pen {vendor}"))) };
    let common = |k: &str| s.number(&format!("stylus.stylus_{k}"));
    let this = |k: &str| s.number(&format!("stylus.{own}_{k}")).or_else(|_| common(k));
    let mut out = Map::new();
    out.insert("coordinate_resolution".into(), 100.into());
    out.insert("mapping_40".into(), rows.into());
    out.insert("mapping_60".into(), columns.into());
    out.insert("coordinate_differences".into(), s.numbers(&format!("stylus.{own}_coor_diff"), 6)?.into());
    out.insert("tilt_angles".into(), s.numbers("stylus.stylus_angle", 6)?.into());
    out.insert("calibration_enabled".into(), (common("tilt_calibration_en")? != 0).into());
    for (name, key) in [
        ("calibration_threshold", "tilt_calibration_thd"), ("calibration_rate", "tilt_calibration_rate"),
        ("tip_slope_40", "tip_slope_rx"), ("tip_slope_60", "tip_slope_tx"),
    ] {
        out.insert(name.into(), this(key)?.into());
    }
    for (name, key) in [
        ("edge_40_left", "rx_l_edge_param"), ("edge_40_right", "rx_r_edge_param"),
        ("edge_60_left", "tx_l_edge_param"), ("edge_60_right", "tx_r_edge_param"),
        ("edge_limit_40_left", "limit_rx_start"), ("edge_limit_40_right", "limit_rx_end"),
        ("edge_limit_60_left", "limit_tx_start"), ("edge_limit_60_right", "limit_tx_end"),
        ("up_threshold", "up_threshold"), ("ring_threshold", "ring_threshold"),
        ("kalman_q_min", "kalman_q_div_min"), ("kalman_q_max", "kalman_q_div_max"),
        ("kalman_lambda_min", "kalman_lamda_div_min"), ("kalman_lambda_max", "kalman_lamda_div_max"),
        ("first_lock_dis", "first_jitter_lock_dis"), ("stable_lock_dis", "stable_jitter_lock_dis"),
        ("move_lock_dis", "move_jitter_lock_dis"),
    ] {
        out.insert(name.into(), common(key)?.into());
    }
    Ok(out.into())
}

fn calibration(text: &str) -> Result<Value> {
    let s = Settings::parse(text)?;
    if (s.only("hal_row_num")?, s.only("hal_col_num")?, s.only("normal_super_resolution")?) != (ROWS as i64, COLUMNS as i64, UNITS) {
        return Err(bad("another touch screen"));
    }
    let extent = (s.only("display_x_resolution")?, s.only("display_y_resolution")?);
    let (rows, columns) = maps(&s, extent)?;
    let mut out = json!({
        "schema": 1, "rows": ROWS, "columns": COLUMNS, "units_per_pixel": UNITS,
        "project_vendor_id": s.only("project_vendor_id")?,
        "calibration": {
            "row_map": rows, "column_map": columns,
            "row_maximum": extent.0 * UNITS, "column_maximum": extent.1 * UNITS,
            "edge_base": s.only("cfg_lcd_base_edge")? * UNITS,
            "edge_size": one(&s, ["cfg_lcd_x_l_edge", "cfg_lcd_x_r_edge", "cfg_lcd_y_u_edge", "cfg_lcd_y_d_edge"])? * UNITS,
            "edge_gain": one(&s, ["cfg_k_x_l_edge", "cfg_k_x_r_edge", "cfg_k_y_u_edge", "cfg_k_y_d_edge"])? * UNITS,
        },
    });
    // Fingers work without a pen.
    for (name, vendor) in [("pen", 3), ("m80p", 1)] {
        match pen(&s, vendor, &rows, &columns) {
            Ok(p) => out[name] = p,
            Err(e) => eprintln!("favor-device: pen {vendor}: {e}"),
        }
    }
    Ok(out)
}

/// Writes the calibration for the panel `vendor` ("boe", "csot") to `to` unless it is there.
pub fn write(vendor: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        return Ok(());
    }
    let vendor = std::fs::read_to_string(vendor)?.trim().to_ascii_lowercase();
    if vendor.is_empty() || !vendor.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(bad("the maker of the panel is not known"));
    }
    let disk = favor_sys::maker_partition::named("super").ok_or_else(|| Error::new(ErrorKind::NotFound, "no partition super"))?;
    let text = favor_sys::android_super::with_partition(&disk, "odm", |odm| {
        std::fs::read_to_string(odm.join(format!("firmware/piano_nova_{vendor}_thp_config.ini")))
    })?;
    let mut found = calibration(&text)?;
    if vendor == "boe" {
        // piano-thp-live takes the rows of these panels as they come; on the two known tablets with
        // the panel p81 35-02-0b that is upside down.
        found["invert_y"] = true.into();
    }
    let json = serde_json::to_vec_pretty(&found)?;
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    let part = to.with_extension("part");
    let _ = std::fs::remove_file(&part);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part)?;
    f.write_all(&json)?;
    f.sync_all()?;
    std::fs::rename(&part, to)?;
    println!("touch calibration of the {vendor} panel taken from the factory partition");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> String {
        let list = |f: &dyn Fn(usize) -> usize| (0..ROWS * COLUMNS).map(|i| format!("{}, ", f(i))).collect::<String>();
        let mut t = String::from("project_infor\n project_vendor_id=26\n super_resolution=100\nhw\n hal_row_num=40\n hal_col_num=60\n display_x_resolution=2136\n display_y_resolution=3200 # wide\n x_flip=0\n y_flip=0\n xy_flip=0\nfinger\n normal_super_resolution=10\n cfg_lcd_base_edge=270\n");
        for side in ["x_l", "x_r", "y_u", "y_d"] {
            t += &format!(" cfg_lcd_{side}_edge=60\n cfg_k_{side}_edge=435\n");
        }
        t + &format!("mapping\n default_mapping_x={{{}\n}}\n default_mapping_y={{{}}}\n", list(&|i| 20 + i / COLUMNS * 50), list(&|i| 25 + i % COLUMNS * 50))
    }

    #[test]
    fn the_electrodes_come_from_the_factory_file() {
        let c = calibration(&file()).unwrap();
        assert_eq!(c["project_vendor_id"], 26);
        assert_eq!(c["calibration"]["row_map"].as_array().unwrap().len(), ROWS);
        assert_eq!(c["calibration"]["row_map"][1], 70);
        assert_eq!(c["calibration"]["column_map"][59], 2975);
        assert_eq!((&c["calibration"]["edge_base"], &c["calibration"]["edge_gain"]), (&json!(2700), &json!(4350)));
        assert!(c.get("pen").is_none());
    }

    #[test]
    fn a_strange_file_is_refused() {
        assert!(calibration("").is_err());
        assert!(calibration(&file().replace("hal_row_num=40", "hal_row_num=41")).is_err());
        assert!(calibration(&file().replace("cfg_k_x_l_edge=435", "cfg_k_x_l_edge=1")).is_err());
        assert!(calibration(&file().replace("{20, ", "{21, ")).is_err());
        assert!(calibration(&file().replace("display_x_resolution=2136", "display_x_resolution=1000")).is_err());
    }

    /// FAVOR_THP_INI and FAVOR_THP_JSON: the file of a real tablet and what it must give.
    #[test]
    fn a_real_file_gives_the_known_calibration() {
        let (Ok(ini), Ok(json)) = (std::env::var("FAVOR_THP_INI"), std::env::var("FAVOR_THP_JSON")) else { return };
        let ours = calibration(&std::fs::read_to_string(ini).unwrap()).unwrap();
        let known: Value = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
        for key in ["schema", "rows", "columns", "units_per_pixel", "project_vendor_id", "calibration", "pen", "m80p"] {
            assert_eq!(ours[key], known[key], "{key}");
        }
    }
}
