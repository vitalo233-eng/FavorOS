//! Where the sun is: drives the automatic light/dark theme (dark while the sun is below the
//! horizon, like "Auto" on macOS). NOAA low-precision formulas, good to a fraction of a degree.

/// Sun elevation above the horizon in degrees at `unix` seconds for a place.
pub fn elevation(lat: f64, lon: f64, unix: f64) -> f64 {
    let n = unix / 86_400.0 + 2_440_587.5 - 2_451_545.0;
    let l = (280.460 + 0.985_647_4 * n).rem_euclid(360.0);
    let g = (357.528 + 0.985_600_3 * n).rem_euclid(360.0).to_radians();
    let lambda = (l + 1.915 * g.sin() + 0.020 * (2.0 * g).sin()).to_radians();
    let eps = (23.439 - 0.000_000_4 * n).to_radians();
    let ra = (eps.cos() * lambda.sin()).atan2(lambda.cos());
    let dec = (eps.sin() * lambda.sin()).asin();
    let gmst = (280.460_618_37 + 360.985_647_366_29 * n).rem_euclid(360.0);
    let h = (gmst + lon).to_radians() - ra;
    let lat = lat.to_radians();
    (lat.sin() * dec.sin() + lat.cos() * dec.cos() * h.cos()).asin().to_degrees()
}

/// Dark theme from a little after sunset until a little before sunrise.
pub const DARK_BELOW_DEG: f64 = -3.0;

pub fn is_dark(lat: f64, lon: f64, unix: f64) -> bool {
    elevation(lat, lon, unix) < DARK_BELOW_DEG
}

/// The next moment (unix seconds, 5-minute steps, within a day) when `is_dark` flips.
pub fn next_change(lat: f64, lon: f64, unix: f64) -> Option<f64> {
    let now = is_dark(lat, lon, unix);
    (1..=288).map(|k| unix + k as f64 * 300.0).find(|t| is_dark(lat, lon, *t) != now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kyiv_day_and_night() {
        let (lat, lon) = (50.4333, 30.5167);
        // 2026-06-21 09:00 UTC (12:00 in Kyiv): high sun.
        assert!(elevation(lat, lon, 1_782_032_400.0) > 55.0);
        // 2026-12-21 20:00 UTC (22:00 in Kyiv): night.
        let night = 1_797_883_200.0;
        assert!(is_dark(lat, lon, night));
        // The next change is the morning, roughly 10–12 h later.
        let next = next_change(lat, lon, night).unwrap();
        assert!((9.0..13.0).contains(&((next - night) / 3600.0)), "{}", (next - night) / 3600.0);
    }
}
