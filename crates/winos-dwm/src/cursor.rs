//! Sculpted anti-aliased WiLi OS pointer cursor + animated liquid metaball droplet
//! ("капелька") busy/app-launch spinner rendered at compositor level (`winos-dwm`).
//!
//! Features:
//! - Analytic 2D Polygon Signed-Distance-Field (SDF) modern pointer with crisp white
//!   outline, sculpted dark obsidian-satin fill, and soft Gaussian drop shadow.
//! - True polynomial `smin` liquid metaball bridge: when an app is launching or a
//!   system task is running, a glossy droplet buds out from the cursor with a curved
//!   surface-tension neck, detaches into a floating orb with a luminous rotating
//!   spinner arc, and flows smoothly back into the cursor upon completion or window map.
//! - Zero-dependency cross-process busy token protocol (`$XDG_RUNTIME_DIR/winos-busy.d/`).

use std::f32::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TAU: f32 = PI * 2.0;

/// Padding around the cursor hotspot `(0, 0)` so soft drop-shadows never clip.
pub const CURSOR_PAD_LEFT: i32 = 5;
pub const CURSOR_PAD_TOP: i32 = 5;
/// Static idle cursor bounding box (`30x34` covering hotspot + arrow + soft shadow).
pub const IDLE_W: i32 = 30;
pub const IDLE_H: i32 = 34;
/// Active animated cursor + droplet bounding box (`46x46` covering cursor + orb + shadow).
pub const ACTIVE_W: i32 = 46;
pub const ACTIVE_H: i32 = 46;

/// Sculpted 7-vertex modern desktop arrow cursor (hotspot at `(0.5, 0.5)`).
const ARROW_VERTS: [(f32, f32); 7] = [
    (0.5, 0.5),   // razor-crisp pointer tip (hotspot)
    (0.5, 18.8),  // vertical left spine
    (4.8, 14.7),  // crisp inner left bevel
    (8.1, 21.6),  // sleek angled stem left foot
    (10.5, 20.5), // sleek angled stem right foot
    (7.2, 13.7),  // inner right notch
    (13.6, 13.4), // sculpted right wing
];

/// Premultiplied ARGB8888 cursor render state for compositor dirty-rect blitting.
pub struct CursorRenderer {
    /// Pre-baked static idle cursor (`IDLE_W * IDLE_H`, hotspot at `(CURSOR_PAD_LEFT, CURSOR_PAD_TOP)`).
    idle_sprite: Vec<u32>,
    /// Reusable scratch buffer for animated metaball droplet frames (`ACTIVE_W * ACTIVE_H`).
    anim_sprite: Vec<u32>,
    /// Current animation state: `0.0` = fully merged (idle), `1.0` = detached & spinning.
    pub busy_progress: f32,
    /// Continuous spinner rotation angle in radians.
    pub spin_angle: f32,
    /// Logical busy target polled from `$XDG_RUNTIME_DIR/winos-busy.d/`.
    pub busy_target: bool,
    /// Optional forced preview state for deterministic headless screenshot verification.
    forced_preview: Option<(f32, f32)>,
    busy_dir: PathBuf,
    last_poll: Instant,
    last_step: Instant,
}

impl CursorRenderer {
    pub fn new(runtime_dir: &Path) -> Self {
        let busy_dir = runtime_dir.join("winos-busy.d");
        let _ = fs::create_dir_all(&busy_dir);

        // Optional deterministic preview hook for automated visual inspection:
        // WINOS_CURSOR_PREVIEW=idle | emerge | spin | merge
        let forced_preview = match std::env::var("WINOS_CURSOR_PREVIEW")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "emerge" => Some((0.40, 0.6)),
            "spin" => Some((1.0, 1.35)),
            "merge" => Some((0.52, 2.8)),
            "idle" => Some((0.0, 0.0)),
            _ => None,
        };

        let mut idle_sprite = vec![0u32; (IDLE_W * IDLE_H) as usize];
        render_cursor_frame(&mut idle_sprite, IDLE_W, IDLE_H, 0.0, 0.0);

        let (busy_progress, spin_angle) = forced_preview.unwrap_or((0.0, 0.0));
        let mut anim_sprite = vec![0u32; (ACTIVE_W * ACTIVE_H) as usize];
        if busy_progress > 0.001 {
            render_cursor_frame(&mut anim_sprite, ACTIVE_W, ACTIVE_H, busy_progress, spin_angle);
        }

        Self {
            idle_sprite,
            anim_sprite,
            busy_progress,
            spin_angle,
            busy_target: busy_progress > 0.001,
            forced_preview,
            busy_dir,
            last_poll: Instant::now() - Duration::from_secs(1),
            last_step: Instant::now(),
        }
    }

    /// Directory where external clients (`winos-shell`, `winos-exec`) drop busy tokens.
    pub fn busy_dir(&self) -> &Path {
        &self.busy_dir
    }

    /// Immediately clears all `launch-*` busy tokens when a new Wayland application
    /// window commits its first frame, so the droplet merges back into the cursor
    /// at the exact instant the launched program appears on screen.
    pub fn notify_app_window_mapped(&mut self) {
        if self.forced_preview.is_some() {
            return;
        }
        clear_launch_tokens(&self.busy_dir);
        self.busy_target = has_active_busy_tokens(&self.busy_dir);
        self.last_poll = Instant::now();
    }

    /// Advances busy-token polling and droplet/spinner physics.
    /// Returns `true` if the cursor image visually changed and needs a dirty-rect present.
    pub fn tick(&mut self) -> bool {
        if let Some((p, ang)) = self.forced_preview {
            self.busy_progress = p;
            self.spin_angle = ang;
            if p > 0.001 {
                render_cursor_frame(&mut self.anim_sprite, ACTIVE_W, ACTIVE_H, p, ang);
            }
            return false;
        }

        let now = Instant::now();
        if now.duration_since(self.last_poll) >= Duration::from_millis(40) {
            self.busy_target = has_active_busy_tokens(&self.busy_dir);
            self.last_poll = now;
        }

        let dt = now
            .duration_since(self.last_step)
            .as_secs_f32()
            .clamp(0.001, 0.05);

        let was_active = self.busy_progress > 0.001;
        if !self.busy_target && !was_active {
            self.last_step = now;
            return false;
        }

        // Pace animated cursor updates to ~60 FPS (16ms) for silky fluidity & low CPU
        if dt < 0.015 {
            return false;
        }
        self.last_step = now;

        // Smooth emerge (340ms) and merge-back (300ms)
        if self.busy_target {
            self.busy_progress = (self.busy_progress + dt / 0.34).min(1.0);
        } else {
            self.busy_progress = (self.busy_progress - dt / 0.30).max(0.0);
        }

        // Continuous fluid rotation (~1.28 rev/s)
        self.spin_angle = (self.spin_angle + dt * 8.05) % TAU;

        if self.busy_progress > 0.001 {
            render_cursor_frame(
                &mut self.anim_sprite,
                ACTIVE_W,
                ACTIVE_H,
                self.busy_progress,
                self.spin_angle,
            );
            true
        } else {
            // Final settle frame transitioning back to crisp idle sprite
            was_active
        }
    }

    /// Returns `(pixels_premul_argb, width, height, hotspot_x, hotspot_y)`.
    pub fn current_sprite(&self) -> (&[u32], i32, i32, i32, i32) {
        if self.busy_progress > 0.001 {
            (
                &self.anim_sprite,
                ACTIVE_W,
                ACTIVE_H,
                CURSOR_PAD_LEFT,
                CURSOR_PAD_TOP,
            )
        } else {
            (
                &self.idle_sprite,
                IDLE_W,
                IDLE_H,
                CURSOR_PAD_LEFT,
                CURSOR_PAD_TOP,
            )
        }
    }

    /// Screen-space bounding rectangle `(x0, y0, x1, y1)` for cursor placed at `(cx, cy)`.
    pub fn bounds_at(&self, cx: i32, cy: i32) -> (i32, i32, i32, i32) {
        let (_, w, h, hx, hy) = self.current_sprite();
        (cx - hx, cy - hy, cx - hx + w, cy - hy + h)
    }

    /// Composites the current sculpted cursor (+ animated liquid droplet) directly onto
    /// an XRGB8888 backbuffer using premultiplied alpha blending.
    pub fn blit_into(&self, backbuffer: &mut [u32], sw: i32, sh: i32, cx: i32, cy: i32) {
        let (sprite, w, h, hx, hy) = self.current_sprite();
        let ox = cx - hx;
        let oy = cy - hy;
        let stride = sw as usize;

        for dy in 0..h {
            let sy = oy + dy;
            if sy < 0 || sy >= sh {
                continue;
            }
            let dst_row = (sy as usize) * stride;
            let src_row = (dy as usize) * (w as usize);
            for dx in 0..w {
                let sx = ox + dx;
                if sx < 0 || sx >= sw {
                    continue;
                }
                let src = sprite[src_row + dx as usize];
                let a = (src >> 24) & 0xFF;
                if a == 0 {
                    continue;
                }
                let idx = dst_row + sx as usize;
                if a == 255 {
                    backbuffer[idx] = src;
                } else {
                    let dst = backbuffer[idx];
                    let inv = 255 - a;
                    let sr = (src >> 16) & 0xFF;
                    let sg = (src >> 8) & 0xFF;
                    let sb = src & 0xFF;
                    let dr = (dst >> 16) & 0xFF;
                    let dg = (dst >> 8) & 0xFF;
                    let db = dst & 0xFF;
                    let r = (sr + ((dr * inv + 127) / 255)).min(255);
                    let g = (sg + ((dg * inv + 127) / 255)).min(255);
                    let b = (sb + ((db * inv + 127) / 255)).min(255);
                    backbuffer[idx] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                }
            }
        }
    }
}

/// Checks `$XDG_RUNTIME_DIR/winos-busy.d/` for non-expired busy tokens (pruning stale ones).
pub fn has_active_busy_tokens(busy_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(busy_dir) else {
        return false;
    };
    let now_ms = unix_now_ms();
    let mut active = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(expiry_ms) = raw.trim().parse::<u128>() {
            if expiry_ms > now_ms {
                active = true;
            } else {
                let _ = fs::remove_file(&path);
            }
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    active
}

/// Removes all `launch-*` tokens when a newly launched app window maps.
pub fn clear_launch_tokens(busy_dir: &Path) {
    let Ok(entries) = fs::read_dir(busy_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            if name.starts_with("launch-") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn unix_now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

// ============================================================================
// Analytic SDF Cursor + Polynomial Metaball Liquid Droplet Renderer
// ============================================================================

/// Renders a single frame of the sculpted cursor + optional emerging/spinning liquid
/// metaball droplet into a premultiplied ARGB8888 pixel buffer (`w * h`).
pub fn render_cursor_frame(buf: &mut [u32], w: i32, h: i32, busy_p: f32, spin_angle: f32) {
    let p = busy_p.clamp(0.0, 1.0);
    let e = smootherstep(p);

    // Droplet motion choreography:
    // - Starts nestled inside cursor belly `(6.4, 12.2)`
    // - Arcs gracefully outward to resting orbit `(22.5, 22.8)` beside the cursor
    // - Slight organic spring overshoot in radius around detachment (`p ≈ 0.78`)
    let drop_x = lerp(6.4, 22.8, e) + (e * PI).sin() * 1.4;
    let drop_y = lerp(12.2, 23.0, e) - (e * PI).sin() * 1.1;

    let overshoot = if p > 0.0 {
        1.0 + 0.08 * ((p - 0.55) * PI * 1.6).sin().max(0.0) * (1.0 - p)
    } else {
        1.0
    };
    let drop_r = (8.6 * smoothstep(0.0, 0.72, p) * overshoot).max(0.0);

    // Liquid surface-tension metaball neck radius `k`:
    // Peaks during budding (`p ≈ 0.35..0.55`) to pull a glossy liquid bridge,
    // then pinches cleanly down to 0.0 as the droplet separates (`p >= 0.80`)!
    let neck_k = if p > 0.01 && p < 0.84 {
        let rise = smoothstep(0.02, 0.30, p);
        let pinch = 1.0 - smoothstep(0.48, 0.82, p);
        8.8 * rise * pinch
    } else {
        0.0
    };

    // Spinner visibility fades smoothly in as the droplet detaches
    let spinner_vis = smoothstep(0.42, 0.90, p);

    let ox = CURSOR_PAD_LEFT as f32;
    let oy = CURSOR_PAD_TOP as f32;
    let border_w = 1.45_f32;
    let shadow_dx = 1.4_f32;
    let shadow_dy = 2.3_f32;

    for iy in 0..h {
        let py = (iy as f32 + 0.5) - oy;
        let row = (iy as usize) * (w as usize);
        for ix in 0..w {
            let px = (ix as f32 + 0.5) - ox;

            // 1. Unified Signed Distance Field: sculpted arrow U_smooth liquid droplet
            let sd_a = sd_polygon(px, py, &ARROW_VERTS);
            let sd_d = if drop_r > 0.1 {
                ((px - drop_x).powi(2) + (py - drop_y).powi(2)).sqrt() - drop_r
            } else {
                1000.0
            };
            let sd = smin(sd_a, sd_d, neck_k);

            // 2. Soft ambient drop-shadow SDF (slightly offset down-right)
            let sh_a = sd_polygon(px - shadow_dx, py - shadow_dy, &ARROW_VERTS);
            let sh_d = if drop_r > 0.1 {
                ((px - shadow_dx - drop_x).powi(2) + (py - shadow_dy - drop_y).powi(2)).sqrt()
                    - drop_r
            } else {
                1000.0
            };
            let sd_sh = smin(sh_a, sh_d, neck_k) - border_w * 0.85;

            // Early reject pixels far outside both cursor silhouette & shadow
            if sd > border_w + 1.5 && sd_sh > 6.5 {
                buf[row + ix as usize] = 0;
                continue;
            }

            // Start with soft feathered dark shadow
            let sh_alpha = if sd_sh <= 0.0 {
                0.34
            } else {
                0.34 * (-sd_sh * sd_sh / 5.2).exp()
            };
            let mut out_r = 2.0_f32;
            let mut out_g = 6.0_f32;
            let mut out_b = 18.0_f32;
            let mut out_a = sh_alpha;

            // 3. Outer crisp pure-white anti-aliased contour (`sd <= border_w`)
            let outer_cov = smoothstep(border_w + 0.62, border_w - 0.62, sd);
            if outer_cov > 0.001 {
                let (br, bg, bb) = (248.0_f32, 251.0_f32, 255.0_f32);
                (out_r, out_g, out_b, out_a) =
                    blend_over(out_r, out_g, out_b, out_a, br, bg, bb, outer_cov);
            }

            // 4. Inner sculpted obsidian-glass fill (`sd <= 0.0`)
            let inner_cov = smoothstep(0.55, -0.55, sd);
            if inner_cov > 0.001 {
                // Distinguish arrow body vs droplet orb smoothly for subtle shading
                let in_drop_weight = if drop_r > 0.1 {
                    smoothstep(2.5, -2.5, sd_d - sd_a)
                } else {
                    0.0
                };

                // Sculpted obsidian-slate gradient on arrow pointer
                let grad = ((px * 0.028) + (py * 0.032)).clamp(0.0, 1.0);
                let ridge_glint = (-((px - 2.6).powi(2) / 5.5 + (py - 6.0).powi(2) / 28.0)).exp();
                let mut fr = lerp(28.0, 11.0, grad) + ridge_glint * 22.0;
                let mut fg = lerp(35.0, 16.0, grad) + ridge_glint * 28.0;
                let mut fb = lerp(52.0, 28.0, grad) + ridge_glint * 40.0;

                // Subtle glossy glass dome shading on the liquid droplet
                if in_drop_weight > 0.01 && drop_r > 1.0 {
                    let dx = (px - drop_x) / drop_r;
                    let dy = (py - drop_y) / drop_r;
                    let dome_hi =
                        (-((dx + 0.34).powi(2) + (dy + 0.38).powi(2)) * 4.2).exp() * 0.85;
                    let rim_tint = (dx * dx + dy * dy).clamp(0.0, 1.0).powi(2) * 0.45;
                    let dr = 16.0 + dome_hi * 78.0 + rim_tint * 14.0;
                    let dg = 24.0 + dome_hi * 108.0 + rim_tint * 42.0;
                    let db = 44.0 + dome_hi * 148.0 + rim_tint * 78.0;
                    fr = lerp(fr, dr, in_drop_weight);
                    fg = lerp(fg, dg, in_drop_weight);
                    fb = lerp(fb, db, in_drop_weight);
                }

                (out_r, out_g, out_b, out_a) =
                    blend_over(out_r, out_g, out_b, out_a, fr, fg, fb, inner_cov);

                // 5. Luminous rotating cyan-sapphire comet spinner inside the droplet!
                if spinner_vis > 0.005 && drop_r > 3.5 && sd_d < -0.6 {
                    let ddx = px - drop_x;
                    let ddy = py - drop_y;
                    let dist = (ddx * ddx + ddy * ddy).sqrt();
                    let ring_r = drop_r * 0.59;
                    let ring_dist = (dist - ring_r).abs();

                    // Faint recessed circular glass track
                    let track_cov = smoothstep(1.25, 0.35, ring_dist) * spinner_vis * 0.16;
                    if track_cov > 0.002 {
                        (out_r, out_g, out_b, out_a) = blend_over(
                            out_r,
                            out_g,
                            out_b,
                            out_a,
                            186.0,
                            230.0,
                            253.0,
                            track_cov,
                        );
                    }

                    // Angular distance behind the rotating comet head (0 = head, TAU = full behind)
                    let ang = ddy.atan2(ddx);
                    let behind = (spin_angle - ang).rem_euclid(TAU);
                    let arc_span = PI * 1.48; // ~266° tapered luminous sweep

                    if behind <= arc_span {
                        let tail_frac = 1.0 - (behind / arc_span); // 1 at head, 0 at tail
                        let arc_w = 0.70 + 0.55 * tail_frac;
                        let stroke_cov = smoothstep(arc_w + 0.60, arc_w - 0.35, ring_dist);
                        let glow_cov = (-ring_dist * ring_dist / 3.4).exp() * 0.36;
                        let intensity = (tail_frac.powf(1.35)) * spinner_vis;

                        // Luminous gradient along arc: sapphire -> electric cyan -> white tip
                        let sr = lerp(37.0, 238.0, tail_frac.powi(3));
                        let sg = lerp(165.0, 248.0, tail_frac.powf(1.4));
                        let sb = 255.0_f32;

                        let total_a = ((stroke_cov + glow_cov) * intensity).clamp(0.0, 0.98);
                        if total_a > 0.002 {
                            (out_r, out_g, out_b, out_a) =
                                blend_over(out_r, out_g, out_b, out_a, sr, sg, sb, total_a);
                        }
                    }

                    // Crisp glowing pearl head bead at the exact leading tip of the spinner
                    let hx = drop_x + spin_angle.cos() * ring_r;
                    let hy = drop_y + spin_angle.sin() * ring_r;
                    let hd = ((px - hx).powi(2) + (py - hy).powi(2)).sqrt();
                    let head_cov = smoothstep(1.75, 0.55, hd) * spinner_vis;
                    if head_cov > 0.002 {
                        (out_r, out_g, out_b, out_a) = blend_over(
                            out_r,
                            out_g,
                            out_b,
                            out_a,
                            255.0,
                            255.0,
                            255.0,
                            head_cov,
                        );
                    }
                }
            }

            // Pack premultiplied ARGB8888
            let a_u8 = (out_a.clamp(0.0, 1.0) * 255.0).round() as u32;
            if a_u8 == 0 {
                buf[row + ix as usize] = 0;
            } else {
                let pr = ((out_r * out_a).clamp(0.0, 255.0)).round() as u32;
                let pg = ((out_g * out_a).clamp(0.0, 255.0)).round() as u32;
                let pb = ((out_b * out_a).clamp(0.0, 255.0)).round() as u32;
                buf[row + ix as usize] = (a_u8 << 24) | (pr << 16) | (pg << 8) | pb;
            }
        }
    }
}

/// Exact signed distance from point `(px, py)` to a simple closed 2D polygon.
/// Negative strictly inside, positive outside.
#[inline]
fn sd_polygon(px: f32, py: f32, verts: &[(f32, f32)]) -> f32 {
    let n = verts.len();
    let mut min_d2 = f32::MAX;
    let mut inside = false;
    let mut j = n - 1;

    for i in 0..n {
        let (ax, ay) = verts[j];
        let (bx, by) = verts[i];

        // Segment squared distance
        let ex = bx - ax;
        let ey = by - ay;
        let wx = px - ax;
        let wy = py - ay;
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-8 {
            ((wx * ex + wy * ey) / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dx = wx - ex * t;
        let dy = wy - ey * t;
        let d2 = dx * dx + dy * dy;
        if d2 < min_d2 {
            min_d2 = d2;
        }

        // Winding-independent even-odd ray-cast inside test
        if (ay > py) != (by > py) {
            let x_int = ax + (py - ay) * (bx - ax) / (by - ay);
            if px < x_int {
                inside = !inside;
            }
        }
        j = i;
    }

    let dist = min_d2.sqrt();
    if inside {
        -dist
    } else {
        dist
    }
}

/// Polynomial smooth-minimum (Inigo Quilez) producing authentic liquid metaball bridges.
#[inline]
fn smin(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.001 {
        return a.min(b);
    }
    let h = (k - (a - b).abs()).max(0.0) / k;
    a.min(b) - h * h * k * 0.25
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let denom = edge1 - edge0;
    if denom.abs() < 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / denom).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn smootherstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Porter-Duff `src over dst` on straight RGB + alpha channels.
#[inline]
fn blend_over(
    dr: f32,
    dg: f32,
    db: f32,
    da: f32,
    sr: f32,
    sg: f32,
    sb: f32,
    sa: f32,
) -> (f32, f32, f32, f32) {
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-5 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let r = (sr * sa + dr * da * (1.0 - sa)) / out_a;
    let g = (sg * sa + dg * da * (1.0 - sa)) / out_a;
    let b = (sb * sa + db * da * (1.0 - sa)) / out_a;
    (r, g, b, out_a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sculpted_cursor_and_metaball_droplet_render_cleanly() {
        // 1. Idle cursor: opaque dark body inside arrow, crisp white border, transparent corner
        let mut idle = vec![0u32; (IDLE_W * IDLE_H) as usize];
        render_cursor_frame(&mut idle, IDLE_W, IDLE_H, 0.0, 0.0);
        // Far bottom-right corner of idle sprite must be fully transparent
        assert_eq!(idle[(IDLE_H - 1) as usize * IDLE_W as usize + (IDLE_W - 1) as usize], 0);
        // Inside the arrow body `(4, 9)` relative to hotspot -> opaque dark obsidian fill
        let body_px = idle[(CURSOR_PAD_TOP + 9) as usize * IDLE_W as usize + (CURSOR_PAD_LEFT + 4) as usize];
        assert_eq!((body_px >> 24) & 0xFF, 255);
        assert!(((body_px >> 16) & 0xFF) < 60, "expected dark obsidian arrow body");

        // 2. Active spinning droplet (`p = 1.0`): orb center `(23, 23)` is non-transparent!
        let mut spin = vec![0u32; (ACTIVE_W * ACTIVE_H) as usize];
        render_cursor_frame(&mut spin, ACTIVE_W, ACTIVE_H, 1.0, 0.8);
        let orb_px =
            spin[(CURSOR_PAD_TOP + 23) as usize * ACTIVE_W as usize + (CURSOR_PAD_LEFT + 23) as usize];
        assert_eq!((orb_px >> 24) & 0xFF, 255, "droplet orb center must be opaque");

        // 3. Emerging metaball bridge (`p = 0.42`): smooth bridge forms between cursor & droplet
        let mut emerge = vec![0u32; (ACTIVE_W * ACTIVE_H) as usize];
        render_cursor_frame(&mut emerge, ACTIVE_W, ACTIVE_H, 0.42, 0.2);
        let bridge_px =
            emerge[(CURSOR_PAD_TOP + 16) as usize * ACTIVE_W as usize + (CURSOR_PAD_LEFT + 12) as usize];
        assert!(((bridge_px >> 24) & 0xFF) > 120, "liquid metaball neck should connect cursor & droplet");
    }

    #[test]
    fn busy_tokens_expire_and_launch_tokens_clear_on_window_map() {
        let dir = std::env::temp_dir().join(format!("winos-busy-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let future = unix_now_ms() + 10_000;
        let past = unix_now_ms().saturating_sub(1_000);
        fs::write(dir.join("launch-app1"), future.to_string()).unwrap();
        fs::write(dir.join("stale-task"), past.to_string()).unwrap();
        assert!(has_active_busy_tokens(&dir));
        // Stale token should be auto-pruned
        assert!(!dir.join("stale-task").exists());

        // Window map clears launch-* tokens immediately
        clear_launch_tokens(&dir);
        assert!(!has_active_busy_tokens(&dir));

        let _ = fs::remove_dir_all(&dir);
    }
}
