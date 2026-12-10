//! Festive release intro logic («1 → UNO»): startup decision, release-name dictionary,
//! version formatting, and deterministic 60 fps choreography for both live playback and
//! `--screenshots`.

use std::f32::consts::TAU;
use std::path::{Path, PathBuf};

/// Total duration of the animated digit-to-word intro, in seconds.
pub const DURATION_WITH_DIGIT: f32 = 2.95;
/// Total duration when the release name has no mapped digit (word-only intro).
pub const DURATION_WORD_ONLY: f32 = 2.05;
/// Total duration when animations are disabled (`Theme.animations == false`).
pub const DURATION_REDUCED_MOTION: f32 = 1.20;

/// Four choreographed timestamps for `--screenshots` (`release-intro-1..4.png`):
/// 1. «1» emerging, 2. «1» in full glory, 3. mid-morph into «UNO», 4. «UNO» + «FavorOS 0.6».
pub const SCREENSHOT_TIMES: [f32; 4] = [0.16, 0.88, 1.59, 2.22];

/// Maps a FavorOS release codename to its numeral for the «1 → UNO» intro.
pub fn release_digit(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "uno" => Some("1"),
        "dos" => Some("2"),
        "tres" => Some("3"),
        "cuatro" => Some("4"),
        "cinco" => Some("5"),
        "seis" => Some("6"),
        "siete" => Some("7"),
        "ocho" => Some("8"),
        "nueve" => Some("9"),
        "diez" => Some("10"),
        "once" => Some("11"),
        "doce" => Some("12"),
        _ => None,
    }
}

/// Formats an OS version string without the build/patch number (`MAJOR.MINOR`, e.g. `0.6.0` → `0.6`).
pub fn short_version(raw: &str) -> String {
    if let Some(sv) = favor_sys::updater::SemVer::parse(raw) {
        format!("{}.{}", sv.major, sv.minor)
    } else {
        raw.trim().trim_start_matches(['v', 'V']).to_string()
    }
}

/// Path to `<favor_root>/system/release-intro-shown`.
pub fn intro_marker(root: &Path) -> PathBuf {
    // `release-intro-shown` (until 0.6.5) was written when the intro started, also behind the
    // lock screen: a new name so those who never saw it get it once.
    root.join("system").join("release-intro-seen")
}

/// Reads the last release name for which the intro was shown, if recorded.
pub fn read_intro_marker(root: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(intro_marker(root)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Records that the release intro was shown for `release_name`.
pub fn write_intro_marker(root: &Path, release_name: &str) {
    let path = intro_marker(root);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, format!("{}\n", release_name.trim()));
}

/// Content prepared for a release intro playback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntroSpec {
    /// Original trimmed release name written to `release-intro-shown` (e.g. `Uno`).
    pub release_name: String,
    /// Uppercase display word (e.g. `UNO`).
    pub word: String,
    /// Leading numeral from [`release_digit`], if any (e.g. `Some("1")`).
    pub digit: Option<String>,
    /// Subtitle below the word (e.g. `FavorOS 0.6`).
    pub subtitle: String,
}

impl IntroSpec {
    pub fn from_release(release_name: &str, installed_version: &str) -> Self {
        let clean = release_name.trim().to_string();
        let word = clean.to_uppercase();
        let digit = release_digit(&clean).map(str::to_string);
        let ver = short_version(installed_version);
        let subtitle = if ver.is_empty() {
            "FavorOS".to_string()
        } else {
            format!("FavorOS {ver}")
        };
        Self { release_name: clean, word, digit, subtitle }
    }
}

/// Startup decision for `favor-help`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupPlan {
    /// Nothing to show (`--first-run`, tour hidden, and intro already shown or no release name).
    Exit,
    /// Show the welcome tour immediately without the release intro.
    TourOnly,
    /// Play the release intro, then transition smoothly into the first page of the tour.
    IntroThenTour(IntroSpec),
    /// Play the release intro and close the window automatically once it ends.
    IntroOnly(IntroSpec),
}

/// Returns true when the festive release intro should play for `release_name` given the
/// previously recorded `shown_marker`.
pub fn should_show_intro(release_name: Option<&str>, shown_marker: Option<&str>) -> bool {
    let Some(name) = release_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    match shown_marker.map(str::trim).filter(|s| !s.is_empty()) {
        Some(shown) => !shown.eq_ignore_ascii_case(name),
        None => true,
    }
}

/// Decides what `favor-help` should display on launch.
pub fn plan_startup(
    first_run: bool,
    tour_hidden: bool,
    release_name: Option<&str>,
    shown_marker: Option<&str>,
    installed_version: &str,
) -> StartupPlan {
    if !first_run {
        return StartupPlan::TourOnly;
    }
    let show_intro = should_show_intro(release_name, shown_marker);
    match (show_intro, tour_hidden) {
        (true, false) => {
            let name = release_name.unwrap_or_default();
            StartupPlan::IntroThenTour(IntroSpec::from_release(name, installed_version))
        }
        (true, true) => {
            let name = release_name.unwrap_or_default();
            StartupPlan::IntroOnly(IntroSpec::from_release(name, installed_version))
        }
        (false, false) => StartupPlan::TourOnly,
        (false, true) => StartupPlan::Exit,
    }
}

/// Visual state of one letter in the release word at a given frame.
#[derive(Debug, Clone, PartialEq)]
pub struct LetterFrame {
    pub ch: String,
    /// 0..=1 horizontal position along the accent gradient.
    pub grad: f32,
    pub opacity: f32,
    /// Vertical offset in logical px (slides up from positive to 0).
    pub offset_y: f32,
    /// 0 = razor sharp, 1 = soft defocused bloom (optical focus pull).
    pub softness: f32,
    /// Scale multiplier for subtle pop-in.
    pub scale: f32,
}

/// Complete visual state of the release intro and tour crossfade at timestamp `t` (seconds).
#[derive(Debug, Clone, PartialEq)]
pub struct IntroFrame {
    pub digit_opacity: f32,
    pub digit_scale: f32,
    /// 1.0 = full width, approaches 0.14 as «1» compresses horizontally during morph.
    pub digit_squeeze_x: f32,
    /// Horizontal drift in px as «1» slides toward the first letter's left stem.
    pub digit_offset_x: f32,
    pub digit_offset_y: f32,
    /// Breathing glow intensity around the digit (0..=1).
    pub digit_glow: f32,
    /// Subtle expanding pulse ring during the digit's entrance.
    pub ring_alpha: f32,
    pub ring_scale: f32,
    /// Brief vertical light shimmer connecting «1» to «UNO» during morph.
    pub morph_beam_alpha: f32,
    pub morph_beam_x: f32,
    /// Ambient radial aura behind the centerpiece.
    pub halo_alpha: f32,
    pub halo_scale: f32,
    /// Individual letters of the release word.
    pub letters: Vec<LetterFrame>,
    /// Extra tracking between letters in px (tightens gently into equilibrium).
    pub letter_spacing: f32,
    /// Shared exit lift and opacity for the word + hairline + subtitle.
    pub word_offset_y: f32,
    pub word_opacity: f32,
    /// Decorative accent hairline below the word.
    pub rule_width: f32,
    pub rule_opacity: f32,
    /// «FavorOS 0.6» subtitle state.
    pub subtitle_opacity: f32,
    pub subtitle_offset_y: f32,
    /// Crossfade of the underlying tour page (when `!intro_only`).
    pub tour_opacity: f32,
    pub tour_offset_y: f32,
    /// True once the intro has reached its end timestamp.
    pub done: bool,
}

fn clamp01(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

fn ease_out_cubic(x: f32) -> f32 {
    let t = clamp01(x);
    1.0 - (1.0 - t).powi(3)
}

fn ease_out_quad(x: f32) -> f32 {
    let t = clamp01(x);
    1.0 - (1.0 - t) * (1.0 - t)
}

fn ease_in_out_cubic(x: f32) -> f32 {
    let t = clamp01(x);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Critically-soft underdamped spring (zeta ~ 0.68): reaches ~1.03 overshoot then settles smoothly.
fn soft_spring(x: f32) -> f32 {
    let t = clamp01(x);
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let omega: f32 = 8.2;
    let zeta: f32 = 0.68;
    let damping = (1.0 - zeta * zeta).sqrt();
    let omega_d = omega * damping;
    let decay = (-zeta * omega * t).exp();
    let val = 1.0 - decay * ((omega_d * t).cos() + (zeta / damping) * (omega_d * t).sin());
    // Smoothly blend the tiny tail at t -> 1 so there is no step at t == 1.
    let tail = ease_in_out_cubic((t - 0.85) / 0.15);
    val * (1.0 - tail) + tail
}

impl IntroFrame {
    /// Samples the complete intro state at elapsed time `t` (seconds).
    pub fn sample(spec: &IntroSpec, t: f32, animations_enabled: bool, intro_only: bool) -> Self {
        let chars: Vec<char> = spec.word.chars().collect();
        let n = chars.len().max(1);
        let grad_of = |i: usize| if n <= 1 { 0.0 } else { i as f32 / (n - 1) as f32 };

        if !animations_enabled {
            return Self::sample_reduced_motion(&chars, grad_of, t, intro_only);
        }
        if spec.digit.is_some() {
            Self::sample_with_digit(&chars, grad_of, t, intro_only)
        } else {
            Self::sample_word_only(&chars, grad_of, t, intro_only)
        }
    }

    fn sample_reduced_motion(
        chars: &[char],
        grad_of: impl Fn(usize) -> f32,
        t: f32,
        intro_only: bool,
    ) -> Self {
        let fade_in = clamp01(t / 0.18);
        let fade_out = 1.0 - clamp01((t - 1.04) / 0.16);
        let alpha = fade_in * fade_out;
        let letters = chars
            .iter()
            .enumerate()
            .map(|(i, c)| LetterFrame {
                ch: c.to_string(),
                grad: grad_of(i),
                opacity: alpha,
                offset_y: 0.0,
                softness: 0.0,
                scale: 1.0,
            })
            .collect();
        let tour_opacity = if intro_only { 0.0 } else { clamp01((t - 1.06) / 0.14) };
        Self {
            digit_opacity: 0.0,
            digit_scale: 1.0,
            digit_squeeze_x: 1.0,
            digit_offset_x: 0.0,
            digit_offset_y: 0.0,
            digit_glow: 0.0,
            ring_alpha: 0.0,
            ring_scale: 1.0,
            morph_beam_alpha: 0.0,
            morph_beam_x: 0.0,
            halo_alpha: 0.55 * alpha,
            halo_scale: 1.0,
            letters,
            letter_spacing: 22.0,
            word_offset_y: 0.0,
            word_opacity: alpha,
            rule_width: 84.0,
            rule_opacity: 0.7 * alpha,
            subtitle_opacity: alpha,
            subtitle_offset_y: 0.0,
            tour_opacity,
            tour_offset_y: 0.0,
            done: t >= DURATION_REDUCED_MOTION,
        }
    }

    fn sample_with_digit(
        chars: &[char],
        grad_of: impl Fn(usize) -> f32,
        t: f32,
        intro_only: bool,
    ) -> Self {
        // Phase 1: «1» entrance (0.00..0.55 s) — 0.85 -> 1.0 with soft spring.
        let d_in_alpha = ease_out_cubic(t / 0.36);
        let d_spring = soft_spring(t / 0.56);

        // Phase 2: gentle breathing glow while «1» holds (0.35..1.35 s, ~1 s hold).
        let breathe = 0.5 + 0.5 * ((t - 0.35).max(0.0) * TAU / 1.45).sin();

        // Phase 3: «1» compresses horizontally and dissolves into «U»'s left stem (1.32..1.66 s).
        let morph = ease_in_out_cubic((t - 1.32) / 0.34);
        let d_out_alpha = 1.0 - ease_out_quad((t - 1.35) / 0.29);

        let digit_opacity = (d_in_alpha * d_out_alpha).clamp(0.0, 1.0);
        let digit_scale = (0.85 + 0.15 * d_spring) * (1.0 - 0.22 * morph);
        let digit_squeeze_x = 1.0 - 0.86 * morph;
        let digit_offset_x = -126.0 * morph;
        let digit_offset_y = (1.0 - ease_out_cubic(t / 0.44)) * 10.0 - 4.0 * morph;
        let digit_glow = digit_opacity * (0.76 + 0.24 * breathe);

        // Subtle keynote halo ring pulsing once on «1» arrival.
        let ring_p = clamp01(t / 0.82);
        let ring_alpha = (ease_out_quad(t / 0.20) * (1.0 - ease_out_cubic((t - 0.22) / 0.60))).clamp(0.0, 1.0);
        let ring_scale = 0.68 + 0.62 * ease_out_cubic(ring_p);

        // Luminous accent orb sweeping left-to-right across «UNO» during morph.
        let beam_p = clamp01((t - 1.36) / 0.46);
        let morph_beam_alpha = if (1.36..=1.84).contains(&t) {
            (beam_p * std::f32::consts::PI).sin().powf(1.2) * 0.90
        } else {
            0.0
        };
        let morph_beam_x = -120.0 + 240.0 * ease_in_out_cubic(beam_p);

        // Phase 3b: letters of «UNO» appear left-to-right with rise + optical focus pull.
        let stagger = if chars.len() <= 4 { 0.10 } else { 0.32 / chars.len() as f32 };
        let letter_dur = 0.36;
        let letters: Vec<LetterFrame> = chars
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let start = 1.36 + i as f32 * stagger;
                let p = clamp01((t - start) / letter_dur);
                let rise = ease_out_cubic(p);
                let sharp = ease_out_quad(p);
                LetterFrame {
                    ch: c.to_string(),
                    grad: grad_of(i),
                    opacity: ease_out_quad(p * 1.15),
                    offset_y: (1.0 - rise) * 26.0,
                    softness: (1.0 - sharp).powf(1.25),
                    scale: 0.90 + 0.10 * rise,
                }
            })
            .collect();

        // Generous tracking gently settles as the word locks into focus.
        let track_p = ease_out_cubic((t - 1.36) / 0.56);
        let letter_spacing = 36.0 - 8.0 * track_p;

        // Hairline & «FavorOS 0.6» subtitle emerge right after the word resolves.
        let rule_p = ease_out_cubic((t - 1.64) / 0.34);
        let sub_p = ease_out_cubic((t - 1.70) / 0.32);

        // Phase 5: smooth upward exit (2.54..2.92 s) and crossfade to tour.
        let exit = ease_in_out_cubic((t - 2.54) / 0.38);
        let word_opacity = 1.0 - exit;
        let word_offset_y = -28.0 * exit;

        // Ambient glow smoothly follows both «1» and «UNO».
        let halo_in = ease_out_cubic(t / 0.50);
        let halo_alpha = halo_in * (1.0 - exit) * (0.82 + 0.18 * breathe);
        let halo_scale = 0.84 + 0.16 * halo_in + 0.05 * breathe + 0.08 * ease_out_cubic((t - 1.36) / 0.45);

        let tour_p = if intro_only { 0.0 } else { ease_out_cubic((t - 2.66) / 0.29) };

        Self {
            digit_opacity,
            digit_scale,
            digit_squeeze_x,
            digit_offset_x,
            digit_offset_y,
            digit_glow,
            ring_alpha,
            ring_scale,
            morph_beam_alpha,
            morph_beam_x,
            halo_alpha,
            halo_scale,
            letters,
            letter_spacing,
            word_offset_y,
            word_opacity,
            rule_width: 124.0 * rule_p,
            rule_opacity: rule_p * word_opacity,
            subtitle_opacity: sub_p * word_opacity,
            subtitle_offset_y: (1.0 - sub_p) * 10.0,
            tour_opacity: tour_p,
            tour_offset_y: (1.0 - tour_p) * 16.0,
            done: t >= DURATION_WITH_DIGIT,
        }
    }

    fn sample_word_only(
        chars: &[char],
        grad_of: impl Fn(usize) -> f32,
        t: f32,
        intro_only: bool,
    ) -> Self {
        let stagger = if chars.len() <= 4 { 0.10 } else { 0.32 / chars.len() as f32 };
        let letter_dur = 0.38;
        let letters: Vec<LetterFrame> = chars
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let start = 0.08 + i as f32 * stagger;
                let p = clamp01((t - start) / letter_dur);
                let rise = ease_out_cubic(p);
                let sharp = ease_out_quad(p);
                LetterFrame {
                    ch: c.to_string(),
                    grad: grad_of(i),
                    opacity: ease_out_quad(p * 1.15),
                    offset_y: (1.0 - rise) * 24.0,
                    softness: (1.0 - sharp).powf(1.25),
                    scale: 0.91 + 0.09 * rise,
                }
            })
            .collect();

        let track_p = ease_out_cubic((t - 0.08) / 0.56);
        let rule_p = ease_out_cubic((t - 0.34) / 0.34);
        let sub_p = ease_out_cubic((t - 0.40) / 0.32);
        let breathe = 0.5 + 0.5 * (t * TAU / 1.5).sin();

        let exit = ease_in_out_cubic((t - 1.65) / 0.38);
        let word_opacity = 1.0 - exit;
        let word_offset_y = -26.0 * exit;

        let halo_in = ease_out_cubic(t / 0.42);
        let halo_alpha = halo_in * word_opacity * (0.82 + 0.18 * breathe);
        let halo_scale = 0.88 + 0.12 * halo_in + 0.05 * breathe;

        let tour_p = if intro_only { 0.0 } else { ease_out_cubic((t - 1.76) / 0.29) };

        Self {
            digit_opacity: 0.0,
            digit_scale: 1.0,
            digit_squeeze_x: 1.0,
            digit_offset_x: 0.0,
            digit_offset_y: 0.0,
            digit_glow: 0.0,
            ring_alpha: 0.0,
            ring_scale: 1.0,
            morph_beam_alpha: 0.0,
            morph_beam_x: 0.0,
            halo_alpha,
            halo_scale,
            letters,
            letter_spacing: 30.0 - 8.0 * track_p,
            word_offset_y,
            word_opacity,
            rule_width: 124.0 * rule_p,
            rule_opacity: rule_p * word_opacity,
            subtitle_opacity: sub_p * word_opacity,
            subtitle_offset_y: (1.0 - sub_p) * 10.0,
            tour_opacity: tour_p,
            tour_offset_y: (1.0 - tour_p) * 16.0,
            done: t >= DURATION_WORD_ONLY,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_digit_dictionary() {
        assert_eq!(release_digit("Uno"), Some("1"));
        assert_eq!(release_digit("UNO"), Some("1"));
        assert_eq!(release_digit("  uno "), Some("1"));
        assert_eq!(release_digit("Dos"), Some("2"));
        assert_eq!(release_digit("Tres"), Some("3"));
        assert_eq!(release_digit("Cuatro"), Some("4"));
        assert_eq!(release_digit("Cinco"), Some("5"));
        assert_eq!(release_digit("Diez"), Some("10"));
        assert_eq!(release_digit("Doce"), Some("12"));
        assert_eq!(release_digit("Nova"), None);
        assert_eq!(release_digit(""), None);
    }

    #[test]
    fn short_version_strips_build_number() {
        assert_eq!(short_version("0.6.0"), "0.6");
        assert_eq!(short_version("0.6.14"), "0.6");
        assert_eq!(short_version("v1.2.3-rc1"), "1.2");
        assert_eq!(short_version("0.6"), "0.6");
    }

    #[test]
    fn should_show_intro_respects_marker_and_release_name() {
        // No release name (old /etc/favor-release) -> never show intro.
        assert!(!should_show_intro(None, None));
        assert!(!should_show_intro(Some(""), None));
        assert!(!should_show_intro(Some("   "), None));

        // First time seeing Uno -> show.
        assert!(should_show_intro(Some("Uno"), None));
        assert!(should_show_intro(Some("Uno"), Some("")));

        // Already shown for Uno (case-insensitive) -> do not repeat.
        assert!(!should_show_intro(Some("Uno"), Some("Uno")));
        assert!(!should_show_intro(Some("Uno"), Some("uno\n")));

        // Upgraded to Dos -> show again!
        assert!(should_show_intro(Some("Dos"), Some("Uno")));
    }

    #[test]
    fn startup_plan_matrix() {
        // Manual launch (without --first-run) always goes straight to the tour.
        assert_eq!(
            plan_startup(false, true, Some("Uno"), None, "0.6.0"),
            StartupPlan::TourOnly
        );
        assert_eq!(
            plan_startup(false, false, Some("Uno"), None, "0.6.0"),
            StartupPlan::TourOnly
        );

        // First run with fresh release + tour visible -> intro then tour.
        let plan = plan_startup(true, false, Some("Uno"), None, "0.6.0");
        assert_eq!(
            plan,
            StartupPlan::IntroThenTour(IntroSpec {
                release_name: "Uno".into(),
                word: "UNO".into(),
                digit: Some("1".into()),
                subtitle: "FavorOS 0.6".into(),
            })
        );

        // First run on a new release when tour is hidden -> intro only (window closes after).
        let plan = plan_startup(true, true, Some("Dos"), Some("Uno"), "0.7.2");
        assert_eq!(
            plan,
            StartupPlan::IntroOnly(IntroSpec {
                release_name: "Dos".into(),
                word: "DOS".into(),
                digit: Some("2".into()),
                subtitle: "FavorOS 0.7".into(),
            })
        );

        // Already shown for Uno, tour visible -> tour only.
        assert_eq!(
            plan_startup(true, false, Some("Uno"), Some("Uno"), "0.6.0"),
            StartupPlan::TourOnly
        );

        // Already shown for Uno, tour hidden -> exit immediately.
        assert_eq!(
            plan_startup(true, true, Some("Uno"), Some("Uno"), "0.6.0"),
            StartupPlan::Exit
        );

        // Old /etc/favor-release without release name -> old behaviour (no intro).
        assert_eq!(
            plan_startup(true, false, None, None, "0.5.0"),
            StartupPlan::TourOnly
        );
        assert_eq!(
            plan_startup(true, true, None, None, "0.5.0"),
            StartupPlan::Exit
        );

        // Release name not in digit dictionary -> intro without digit.
        let plan = plan_startup(true, false, Some("Nova"), None, "0.9.1");
        assert_eq!(
            plan,
            StartupPlan::IntroThenTour(IntroSpec {
                release_name: "Nova".into(),
                word: "NOVA".into(),
                digit: None,
                subtitle: "FavorOS 0.9".into(),
            })
        );
    }

    #[test]
    fn marker_roundtrip_on_disk() {
        let dir = std::env::temp_dir().join(format!("favor-help-intro-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(read_intro_marker(&dir), None);
        write_intro_marker(&dir, "Uno");
        assert_eq!(read_intro_marker(&dir).as_deref(), Some("Uno"));
        assert!(!should_show_intro(Some("Uno"), read_intro_marker(&dir).as_deref()));
        assert!(should_show_intro(Some("Dos"), read_intro_marker(&dir).as_deref()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn choreography_phases_progress_smoothly() {
        let spec = IntroSpec::from_release("Uno", "0.6.0");

        let f1 = IntroFrame::sample(&spec, SCREENSHOT_TIMES[0], true, false);
        assert!(f1.digit_opacity > 0.2 && f1.digit_opacity < 0.95);
        assert!(f1.digit_scale > 0.85 && f1.digit_scale < 1.03);
        assert!(f1.letters.iter().all(|l| l.opacity < 0.01));

        let f2 = IntroFrame::sample(&spec, SCREENSHOT_TIMES[1], true, false);
        assert!(f2.digit_opacity > 0.99);
        assert!((f2.digit_scale - 1.0).abs() < 0.02);
        assert!(f2.digit_glow > 0.5);

        let f3 = IntroFrame::sample(&spec, SCREENSHOT_TIMES[2], true, false);
        assert!(f3.digit_squeeze_x < 0.7);
        assert!(f3.letters[0].opacity > 0.3);
        assert!(f3.letters[0].softness > 0.05);

        let f4 = IntroFrame::sample(&spec, SCREENSHOT_TIMES[3], true, false);
        assert!(f4.digit_opacity < 0.01);
        assert!(f4.letters.iter().all(|l| l.opacity > 0.99 && l.softness < 0.01));
        assert!(f4.subtitle_opacity > 0.95);
        assert!(!f4.done);

        let end = IntroFrame::sample(&spec, DURATION_WITH_DIGIT, true, false);
        assert!(end.done);
        assert!(end.tour_opacity > 0.99);
    }

    #[test]
    fn reduced_motion_shows_static_word_for_1_2s() {
        let spec = IntroSpec::from_release("Uno", "0.6.0");
        let mid = IntroFrame::sample(&spec, 0.6, false, false);
        assert_eq!(mid.digit_opacity, 0.0);
        assert!(mid.word_opacity > 0.99);
        assert!(mid.letters.iter().all(|l| l.softness == 0.0 && l.offset_y == 0.0));
        assert!(!mid.done);

        let end = IntroFrame::sample(&spec, DURATION_REDUCED_MOTION, false, false);
        assert!(end.done);
    }
}
