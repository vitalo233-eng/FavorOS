//! The weather now at a place, from Open-Meteo (no account, no key). Asked only when the person
//! turned the weather on; the service is told nothing but the place.

use std::process::{Command, Stdio};

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sky {
    Clear,
    ClearNight,
    Partly,
    Cloud,
    Fog,
    Rain,
    Snow,
    Storm,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Weather {
    pub sky: Sky,
    pub celsius: f32,
}

impl Weather {
    pub fn text(&self, fahrenheit: bool) -> String {
        let t = if fahrenheit { self.celsius * 1.8 + 32.0 } else { self.celsius };
        // "-0" is not a temperature.
        format!("{}°", t.round() as i32)
    }
}

fn get(url: &str, fields: &[String]) -> Result<Value, String> {
    let mut c = Command::new("curl");
    c.args(["-fsS", "--max-time", "10", "-A", "FavorOS", "--get", url]).stdin(Stdio::null());
    for f in fields {
        c.arg("--data-urlencode").arg(f);
    }
    let out = c.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}

/// Where a place is: name as the service knows it, latitude, longitude. `Ok(None)`: no such place.
pub fn find_place(name: &str, language: &str) -> Result<Option<(String, f64, f64)>, String> {
    let v = get(
        "https://geocoding-api.open-meteo.com/v1/search",
        &[format!("name={name}"), "count=1".into(), format!("language={language}")],
    )?;
    Ok(place_in(&v))
}

fn place_in(v: &Value) -> Option<(String, f64, f64)> {
    let r = v.get("results")?.get(0)?;
    Some((r.get("name")?.as_str()?.to_string(), r.get("latitude")?.as_f64()?, r.get("longitude")?.as_f64()?))
}

pub fn now_at(latitude: f64, longitude: f64) -> Result<Weather, String> {
    let v = get(
        "https://api.open-meteo.com/v1/forecast",
        &[format!("latitude={latitude:.2}"), format!("longitude={longitude:.2}"), "current=temperature_2m,weather_code,is_day".into()],
    )?;
    weather_in(&v).ok_or_else(|| "unexpected answer".into())
}

fn weather_in(v: &Value) -> Option<Weather> {
    let c = v.get("current")?;
    let day = c.get("is_day").and_then(Value::as_i64) != Some(0);
    Some(Weather { sky: sky(c.get("weather_code")?.as_i64()?, day), celsius: c.get("temperature_2m")?.as_f64()? as f32 })
}

/// WMO weather codes.
fn sky(code: i64, day: bool) -> Sky {
    match code {
        0 | 1 if day => Sky::Clear,
        0 | 1 => Sky::ClearNight,
        2 => Sky::Partly,
        45 | 48 => Sky::Fog,
        51..=67 | 80..=82 => Sky::Rain,
        71..=77 | 85 | 86 => Sky::Snow,
        95..=99 => Sky::Storm,
        _ => Sky::Cloud,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        let v = serde_json::json!({"current": {"temperature_2m": -0.4, "weather_code": 1, "is_day": 0}});
        let w = weather_in(&v).unwrap();
        assert_eq!((w.sky, w.text(false).as_str(), w.text(true).as_str()), (Sky::ClearNight, "0°", "31°"));
        assert_eq!(weather_in(&serde_json::json!({"error": true})), None);
        let v = serde_json::json!({"results": [{"name": "Oslo", "latitude": 59.91, "longitude": 10.75}]});
        assert_eq!(place_in(&v), Some(("Oslo".into(), 59.91, 10.75)));
        assert_eq!(place_in(&serde_json::json!({"generationtime_ms": 0.3})), None);
        assert_eq!((sky(63, true), sky(75, true), sky(95, false), sky(3, true)), (Sky::Rain, Sky::Snow, Sky::Storm, Sky::Cloud));
    }
}
