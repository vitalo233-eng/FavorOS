//! Pixel-exact procedural rasterizer for Box Drawing (U+2500..=U+257F),
//! Block Elements (U+2580..=U+259F), Braille Patterns (U+2800..=U+28FF),
//! and Powerline symbols (U+E0B0..=U+E0B7).
//!
//! Rasterizing these directly to the exact integer cell grid guarantees zero seams
//! between adjacent cells in `htop`, `mc`, `tmux`, `vim`, and Powerline prompts.

/// Returns `true` if `ch` is drawn procedurally instead of via font outlines.
pub fn is_procedural(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2500..=0x259F | 0x2800..=0x28FF | 0xE0B0..=0xE0B7
    )
}

/// Rasterizes a procedural glyph into an 8-bit alpha mask of size `cell_w * cell_h`.
/// Returns `None` if `ch` is not handled procedurally.
pub fn rasterize(ch: char, cell_w: u32, cell_h: u32) -> Option<Vec<u8>> {
    if !is_procedural(ch) || cell_w == 0 || cell_h == 0 {
        return None;
    }
    let w = cell_w as usize;
    let h = cell_h as usize;
    let mut buf = vec![0u8; w * h];

    let cp = ch as u32;
    match cp {
        0x2580..=0x259F => draw_block(cp, w, h, &mut buf),
        0x2500..=0x257F => draw_box(cp, w, h, &mut buf),
        0x2800..=0x28FF => draw_braille((cp - 0x2800) as u8, w, h, &mut buf),
        0xE0B0..=0xE0B7 => draw_powerline(cp, w, h, &mut buf),
        _ => return None,
    }
    Some(buf)
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(buf: &mut [u8], w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize, val: u8) {
    let x0 = x0.min(w);
    let x1 = x1.min(w);
    let y0 = y0.min(h);
    let y1 = y1.min(h);
    for y in y0..y1 {
        let row = &mut buf[y * w..(y + 1) * w];
        for px in &mut row[x0..x1] {
            *px = (*px).max(val);
        }
    }
}

fn set_px_max(buf: &mut [u8], w: usize, h: usize, x: i32, y: i32, val: u8) {
    if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
        let idx = y as usize * w + x as usize;
        buf[idx] = buf[idx].max(val);
    }
}

/// Draws anti-aliased line segment using distance-to-segment SDF.
#[allow(clippy::too_many_arguments)]
fn draw_aa_segment(
    buf: &mut [u8],
    w: usize,
    h: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thickness: f32,
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = dx * dx + dy * dy;
    let half = thickness * 0.5;
    for y in 0..h {
        let py = y as f32 + 0.5;
        for x in 0..w {
            let px = x as f32 + 0.5;
            let t = if len_sq > 1e-6 {
                (((px - x0) * dx + (py - y0) * dy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let cx = x0 + dx * t;
            let cy = y0 + dy * t;
            let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                let a = (cov * 255.0).round() as u8;
                let idx = y * w + x;
                buf[idx] = buf[idx].max(a);
            }
        }
    }
}

/// Draws Block Elements (U+2580..=U+259F).
fn draw_block(cp: u32, w: usize, h: usize, buf: &mut [u8]) {
    let frac = |total: usize, num: usize, den: usize| -> usize { (total * num + den / 2) / den };
    let mid_x = w / 2;
    let mid_y = h / 2;

    match cp {
        // Upper half block ▀
        0x2580 => fill_rect(buf, w, h, 0, 0, w, mid_y, 255),
        // Lower 1/8 .. 7/8 blocks ▁▂▃▄▅▆▇
        0x2581..=0x2587 => {
            let k = (cp - 0x2580) as usize;
            let bh = frac(h, k, 8).max(1);
            fill_rect(buf, w, h, 0, h - bh, w, h, 255);
        }
        // Full block █
        0x2588 => fill_rect(buf, w, h, 0, 0, w, h, 255),
        // Left 7/8 .. 1/8 blocks ▉▊▋▌▍▎▏
        0x2589..=0x258F => {
            let k = (0x2590 - cp) as usize;
            let bw = frac(w, k, 8).max(1);
            fill_rect(buf, w, h, 0, 0, bw, h, 255);
        }
        // Right half block ▐
        0x2590 => fill_rect(buf, w, h, mid_x, 0, w, h, 255),
        // Light, medium, dark shades ░▒▓
        0x2591 => fill_rect(buf, w, h, 0, 0, w, h, 64),
        0x2592 => fill_rect(buf, w, h, 0, 0, w, h, 128),
        0x2593 => fill_rect(buf, w, h, 0, 0, w, h, 192),
        // Upper 1/8 block ▔
        0x2594 => {
            let bh = frac(h, 1, 8).max(1);
            fill_rect(buf, w, h, 0, 0, w, bh, 255);
        }
        // Right 1/8 block ▕
        0x2595 => {
            let bw = frac(w, 1, 8).max(1);
            fill_rect(buf, w, h, w - bw, 0, w, h, 255);
        }
        // Quadrant blocks ▖..▟
        0x2596..=0x259F => {
            // Bit layout: 1=UL, 2=UR, 4=LL, 8=LR
            let mask: u8 = match cp {
                0x2596 => 0b0100, // LL
                0x2597 => 0b1000, // LR
                0x2598 => 0b0001, // UL
                0x2599 => 0b1101, // UL + LL + LR
                0x259A => 0b1001, // UL + LR
                0x259B => 0b0111, // UL + UR + LL
                0x259C => 0b1011, // UL + UR + LR
                0x259D => 0b0010, // UR
                0x259E => 0b0110, // UR + LL
                0x259F => 0b1110, // UR + LL + LR
                _ => 0,
            };
            if mask & 1 != 0 {
                fill_rect(buf, w, h, 0, 0, mid_x, mid_y, 255);
            }
            if mask & 2 != 0 {
                fill_rect(buf, w, h, mid_x, 0, w, mid_y, 255);
            }
            if mask & 4 != 0 {
                fill_rect(buf, w, h, 0, mid_y, mid_x, h, 255);
            }
            if mask & 8 != 0 {
                fill_rect(buf, w, h, mid_x, mid_y, w, h, 255);
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arm {
    None,
    Light,
    Heavy,
    Double,
}

/// Draws Box Drawing characters (U+2500..=U+257F).
fn draw_box(cp: u32, w: usize, h: usize, buf: &mut [u8]) {
    let light = ((w.min(h) as f32) / 9.0).round().max(1.0) as usize;
    let heavy = (light * 2).min(w.max(1)).min(h.max(1));
    let cx = w / 2;
    let cy = h / 2;

    // Special dashed lines, rounded corners, and diagonals.
    match cp {
        // Horizontal dashes ┄ ┅ ┈ ┉ ╌ ╍
        0x2504 | 0x2505 | 0x2508 | 0x2509 | 0x254C | 0x254D => {
            let (count, thick) = match cp {
                0x2504 => (3, light),
                0x2505 => (3, heavy),
                0x2508 => (4, light),
                0x2509 => (4, heavy),
                0x254C => (2, light),
                _ => (2, heavy),
            };
            let y0 = cy.saturating_sub(thick / 2);
            for i in 0..count {
                let x0 = (w * i) / count;
                let x1 = ((w * (i + 1)) / count).saturating_sub(1).max(x0 + 1);
                fill_rect(buf, w, h, x0, y0, x1, y0 + thick, 255);
            }
            return;
        }
        // Vertical dashes ┆ ┇ ┊ ┋ ╎ ╏
        0x2506 | 0x2507 | 0x250A | 0x250B | 0x254E | 0x254F => {
            let (count, thick) = match cp {
                0x2506 => (3, light),
                0x2507 => (3, heavy),
                0x250A => (4, light),
                0x250B => (4, heavy),
                0x254E => (2, light),
                _ => (2, heavy),
            };
            let x0 = cx.saturating_sub(thick / 2);
            for i in 0..count {
                let y0 = (h * i) / count;
                let y1 = ((h * (i + 1)) / count).saturating_sub(1).max(y0 + 1);
                fill_rect(buf, w, h, x0, y0, x0 + thick, y1, 255);
            }
            return;
        }
        // Rounded corners ╭ ╮ ╯ ╰
        0x256D..=0x2570 => {
            draw_rounded_corner(cp, w, h, light as f32, buf);
            return;
        }
        // Diagonals ╱ ╲ ╳
        0x2571 => {
            draw_aa_segment(buf, w, h, w as f32, 0.0, 0.0, h as f32, light as f32);
            return;
        }
        0x2572 => {
            draw_aa_segment(buf, w, h, 0.0, 0.0, w as f32, h as f32, light as f32);
            return;
        }
        0x2573 => {
            draw_aa_segment(buf, w, h, w as f32, 0.0, 0.0, h as f32, light as f32);
            draw_aa_segment(buf, w, h, 0.0, 0.0, w as f32, h as f32, light as f32);
            return;
        }
        _ => {}
    }

    let (up, right, down, left) = box_arms(cp);
    draw_arms(buf, w, h, light, heavy, up, right, down, left);
}

fn draw_rounded_corner(cp: u32, w: usize, h: usize, thickness: f32, buf: &mut [u8]) {
    let cx = (w / 2) as f32 + 0.5;
    let cy = (h / 2) as f32 + 0.5;
    let r = (w as f32 * 0.5).min(h as f32 * 0.5).max(1.5);
    let half = thickness * 0.5;

    // Arc center sits inside the corner quadrant; straight extensions join edges cleanly.
    let (acx, acy, h_right, v_down) = match cp {
        0x256D => (cx + r, cy + r, true, true),   // ╭ down + right
        0x256E => (cx - r, cy + r, false, true),  // ╮ down + left
        0x256F => (cx - r, cy - r, false, false), // ╯ up + left
        _ => (cx + r, cy - r, true, false),       // ╰ up + right
    };

    for y in 0..h {
        let py = y as f32 + 0.5;
        for x in 0..w {
            let px = x as f32 + 0.5;
            let in_arc_x = if h_right { px <= acx } else { px >= acx };
            let in_arc_y = if v_down { py <= acy } else { py >= acy };

            let dist = if in_arc_x && in_arc_y {
                let d_center = ((px - acx).powi(2) + (py - acy).powi(2)).sqrt();
                (d_center - r).abs()
            } else if !in_arc_x && ((h_right && px >= acx) || (!h_right && px <= acx)) {
                (py - cy).abs()
            } else if !in_arc_y && ((v_down && py >= acy) || (!v_down && py <= acy)) {
                (px - cx).abs()
            } else {
                f32::INFINITY
            };

            let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
            if cov > 0.0 {
                buf[y * w + x] = buf[y * w + x].max((cov * 255.0).round() as u8);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_arms(
    buf: &mut [u8],
    w: usize,
    h: usize,
    light: usize,
    heavy: usize,
    up: Arm,
    right: Arm,
    down: Arm,
    left: Arm,
) {
    let cx = w / 2;
    let cy = h / 2;
    let gap = (light + 1).max(2);
    let dx0 = cx.saturating_sub(gap);
    let dx1 = (cx + gap).min(w.saturating_sub(light));
    let dy0 = cy.saturating_sub(gap);
    let dy1 = (cy + gap).min(h.saturating_sub(light));

    let v_extent_top = |arm: Arm| -> usize {
        if up == Arm::Double || down == Arm::Double {
            match arm {
                Arm::Double => dy1 + light,
                _ => cy + light,
            }
        } else {
            let thick = match (left, right) {
                (Arm::Heavy, _) | (_, Arm::Heavy) => heavy,
                (Arm::Double, _) | (_, Arm::Double) => dy1 + light - dy0,
                _ => light,
            };
            cy.saturating_sub(thick / 2) + thick
        }
    };

    let thick_of = |arm: Arm| -> usize {
        match arm {
            Arm::Heavy => heavy,
            Arm::Light | Arm::Double => light,
            Arm::None => 0,
        }
    };

    // Vertical center bounds for horizontal arms to meet cleanly at corners/junctions.
    let h_left_end = if up == Arm::Double || down == Arm::Double {
        dx1 + light
    } else {
        let vt = thick_of(up).max(thick_of(down)).max(light);
        cx.saturating_sub(vt / 2) + vt
    };
    let h_right_start = if up == Arm::Double || down == Arm::Double {
        dx0
    } else {
        let vt = thick_of(up).max(thick_of(down)).max(light);
        cx.saturating_sub(vt / 2)
    };
    let v_up_end = v_extent_top(up);
    let v_down_start = if left == Arm::Double || right == Arm::Double {
        dy0
    } else {
        let ht = thick_of(left).max(thick_of(right)).max(light);
        cy.saturating_sub(ht / 2)
    };

    // Horizontal arms
    match left {
        Arm::Light | Arm::Heavy => {
            let t = thick_of(left);
            let y0 = cy.saturating_sub(t / 2);
            let x1 = if right != Arm::None { cx } else { h_left_end };
            fill_rect(buf, w, h, 0, y0, x1.min(w), y0 + t, 255);
        }
        Arm::Double => {
            let x_top = if up == Arm::Double {
                dx0 + light
            } else if down == Arm::Double {
                dx1 + light
            } else {
                h_left_end
            };
            let x_bot = if down == Arm::Double {
                dx0 + light
            } else if up == Arm::Double {
                dx1 + light
            } else {
                h_left_end
            };
            let x_top = if right == Arm::Double { cx } else { x_top };
            let x_bot = if right == Arm::Double { cx } else { x_bot };
            fill_rect(buf, w, h, 0, dy0, x_top.min(w), dy0 + light, 255);
            fill_rect(buf, w, h, 0, dy1, x_bot.min(w), dy1 + light, 255);
        }
        Arm::None => {}
    }

    match right {
        Arm::Light | Arm::Heavy => {
            let t = thick_of(right);
            let y0 = cy.saturating_sub(t / 2);
            let x0 = if left != Arm::None { cx } else { h_right_start };
            fill_rect(buf, w, h, x0, y0, w, y0 + t, 255);
        }
        Arm::Double => {
            let x_top = if up == Arm::Double {
                dx1
            } else if down == Arm::Double {
                dx0
            } else {
                h_right_start
            };
            let x_bot = if down == Arm::Double {
                dx1
            } else if up == Arm::Double {
                dx0
            } else {
                h_right_start
            };
            let x_top = if left == Arm::Double { cx } else { x_top };
            let x_bot = if left == Arm::Double { cx } else { x_bot };
            fill_rect(buf, w, h, x_top, dy0, w, dy0 + light, 255);
            fill_rect(buf, w, h, x_bot, dy1, w, dy1 + light, 255);
        }
        Arm::None => {}
    }

    // Vertical arms
    match up {
        Arm::Light | Arm::Heavy => {
            let t = thick_of(up);
            let x0 = cx.saturating_sub(t / 2);
            let y1 = if down != Arm::None { cy } else { v_up_end };
            fill_rect(buf, w, h, x0, 0, x0 + t, y1.min(h), 255);
        }
        Arm::Double => {
            let y_left = if left == Arm::Double { dy0 + light } else { dy1 + light };
            let y_right = if right == Arm::Double { dy0 + light } else { dy1 + light };
            let y_left = if down == Arm::Double { cy } else { y_left };
            let y_right = if down == Arm::Double { cy } else { y_right };
            fill_rect(buf, w, h, dx0, 0, dx0 + light, y_left.min(h), 255);
            fill_rect(buf, w, h, dx1, 0, dx1 + light, y_right.min(h), 255);
        }
        Arm::None => {}
    }

    match down {
        Arm::Light | Arm::Heavy => {
            let t = thick_of(down);
            let x0 = cx.saturating_sub(t / 2);
            let y0 = if up != Arm::None { cy } else { v_down_start };
            fill_rect(buf, w, h, x0, y0, x0 + t, h, 255);
        }
        Arm::Double => {
            let y_left = if left == Arm::Double { dy1 } else { dy0 };
            let y_right = if right == Arm::Double { dy1 } else { dy0 };
            let y_left = if up == Arm::Double { cy } else { y_left };
            let y_right = if up == Arm::Double { cy } else { y_right };
            fill_rect(buf, w, h, dx0, y_left, dx0 + light, h, 255);
            fill_rect(buf, w, h, dx1, y_right, dx1 + light, h, 255);
        }
        Arm::None => {}
    }
}

/// Maps standard Box Drawing codepoints U+2500..=U+257F to `(up, right, down, left)` arms.
fn box_arms(cp: u32) -> (Arm, Arm, Arm, Arm) {
    use Arm::{Double as D, Heavy as H, Light as L, None as N};
    match cp {
        0x2500 => (N, L, N, L), // ─
        0x2501 => (N, H, N, H), // ━
        0x2502 => (L, N, L, N), // │
        0x2503 => (H, N, H, N), // ┃
        0x250C => (N, L, L, N), // ┌
        0x250D => (N, H, L, N), // ┍
        0x250E => (N, L, H, N), // ┎
        0x250F => (N, H, H, N), // ┏
        0x2510 => (N, N, L, L), // ┐
        0x2511 => (N, N, L, H), // ┑
        0x2512 => (N, N, H, L), // ┒
        0x2513 => (N, N, H, H), // ┓
        0x2514 => (L, L, N, N), // └
        0x2515 => (L, H, N, N), // ┕
        0x2516 => (H, L, N, N), // ┖
        0x2517 => (H, H, N, N), // ┗
        0x2518 => (L, N, N, L), // ┘
        0x2519 => (L, N, N, H), // ┙
        0x251A => (H, N, N, L), // ┚
        0x251B => (H, N, N, H), // ┛
        0x251C => (L, L, L, N), // ├
        0x251D => (L, H, L, N), // ┝
        0x251E => (H, L, L, N), // ┞
        0x251F => (L, L, H, N), // ┟
        0x2520 => (H, L, H, N), // ┠
        0x2521 => (H, H, L, N), // ┡
        0x2522 => (L, H, H, N), // ┢
        0x2523 => (H, H, H, N), // ┣
        0x2524 => (L, N, L, L), // ┤
        0x2525 => (L, N, L, H), // ┥
        0x2526 => (H, N, L, L), // ┦
        0x2527 => (L, N, H, L), // ┧
        0x2528 => (H, N, H, L), // ┨
        0x2529 => (H, N, L, H), // ┩
        0x252A => (L, N, H, H), // ┪
        0x252B => (H, N, H, H), // ┫
        0x252C => (N, L, L, L), // ┬
        0x252D => (N, L, L, H), // ┭
        0x252E => (N, H, L, L), // ┮
        0x252F => (N, H, L, H), // ┯
        0x2530 => (N, L, H, L), // ┰
        0x2531 => (N, L, H, H), // ┱
        0x2532 => (N, H, H, L), // ┲
        0x2533 => (N, H, H, H), // ┳
        0x2534 => (L, L, N, L), // ┴
        0x2535 => (L, L, N, H), // ┵
        0x2536 => (L, H, N, L), // ┶
        0x2537 => (L, H, N, H), // ┷
        0x2538 => (H, L, N, L), // ┸
        0x2539 => (H, L, N, H), // ┹
        0x253A => (H, H, N, L), // ┺
        0x253B => (H, H, N, H), // ┻
        0x253C => (L, L, L, L), // ┼
        0x253D => (L, L, L, H), // ┽
        0x253E => (L, H, L, L), // ┾
        0x253F => (L, H, L, H), // ┿
        0x2540 => (H, L, L, L), // ╀
        0x2541 => (L, L, H, L), // ╁
        0x2542 => (H, L, H, L), // ╂
        0x2543 => (H, L, L, H), // ╃
        0x2544 => (H, H, L, L), // ╄
        0x2545 => (L, L, H, H), // ╅
        0x2546 => (L, H, H, L), // ╆
        0x2547 => (H, H, L, H), // ╇
        0x2548 => (L, H, H, H), // ╈
        0x2549 => (H, L, H, H), // ╉
        0x254A => (H, H, H, L), // ╊
        0x254B => (H, H, H, H), // ╋
        0x2550 => (N, D, N, D), // ═
        0x2551 => (D, N, D, N), // ║
        0x2552 => (N, D, L, N), // ╒
        0x2553 => (N, L, D, N), // ╓
        0x2554 => (N, D, D, N), // ╔
        0x2555 => (N, N, L, D), // ╕
        0x2556 => (N, N, D, L), // ╖
        0x2557 => (N, N, D, D), // ╗
        0x2558 => (L, D, N, N), // ╘
        0x2559 => (D, L, N, N), // ╙
        0x255A => (D, D, N, N), // ╚
        0x255B => (L, N, N, D), // ╛
        0x255C => (D, N, N, L), // ╜
        0x255D => (D, N, N, D), // ╝
        0x255E => (L, D, L, N), // ╞
        0x255F => (D, L, D, N), // ╟
        0x2560 => (D, D, D, N), // ╠
        0x2561 => (L, N, L, D), // ╡
        0x2562 => (D, N, D, L), // ╢
        0x2563 => (D, N, D, D), // ╣
        0x2564 => (N, D, L, D), // ╤
        0x2565 => (N, L, D, L), // ╥
        0x2566 => (N, D, D, D), // ╦
        0x2567 => (L, D, N, D), // ╧
        0x2568 => (D, L, N, L), // ╨
        0x2569 => (D, D, N, D), // ╩
        0x256A => (L, D, L, D), // ╪
        0x256B => (D, L, D, L), // ╫
        0x256C => (D, D, D, D), // ╬
        0x2574 => (N, N, N, L), // ╴
        0x2575 => (L, N, N, N), // ╵
        0x2576 => (N, L, N, N), // ╶
        0x2577 => (N, N, L, N), // ╷
        0x2578 => (N, N, N, H), // ╸
        0x2579 => (H, N, N, N), // ╹
        0x257A => (N, H, N, N), // ╺
        0x257B => (N, N, H, N), // ╻
        0x257C => (N, H, N, L), // ╼
        0x257D => (L, N, H, N), // ╽
        0x257E => (N, L, N, H), // ╾
        0x257F => (H, N, L, N), // ╿
        _ => (N, N, N, N),
    }
}

/// Draws Unicode Braille Patterns (U+2800..=U+28FF) used by btop/htop graphs.
fn draw_braille(bits: u8, w: usize, h: usize, buf: &mut [u8]) {
    if bits == 0 {
        return;
    }
    let dot_w = (w / 4).max(1);
    let dot_h = (h / 8).max(1);
    let cols = [w / 4, (w * 3) / 4];
    let rows = [h / 8, (h * 3) / 8, (h * 5) / 8, (h * 7) / 8];
    let positions = [
        (0, 0), // dot 1
        (0, 1), // dot 2
        (0, 2), // dot 3
        (1, 0), // dot 4
        (1, 1), // dot 5
        (1, 2), // dot 6
        (0, 3), // dot 7
        (1, 3), // dot 8
    ];
    for (bit, &(ci, ri)) in positions.iter().enumerate() {
        if bits & (1 << bit) != 0 {
            let x0 = cols[ci].saturating_sub(dot_w / 2);
            let y0 = rows[ri].saturating_sub(dot_h / 2);
            fill_rect(buf, w, h, x0, y0, x0 + dot_w, y0 + dot_h, 255);
        }
    }
}

/// Draws Powerline symbols (U+E0B0..=U+E0B7): solid & thin arrows and rounded caps.
fn draw_powerline(cp: u32, w: usize, h: usize, buf: &mut [u8]) {
    let wf = w as f32;
    let hf = h as f32;
    let half_h = hf * 0.5;
    let stroke = (wf.min(hf) / 9.0).max(1.2);

    match cp {
        // Right-pointing solid triangle 
        0xE0B0 => {
            for y in 0..h {
                let dy = ((y as f32 + 0.5) - half_h).abs();
                let edge_x = wf * (1.0 - dy / half_h).max(0.0);
                for x in 0..w {
                    let cov = (edge_x - x as f32).clamp(0.0, 1.0);
                    set_px_max(buf, w, h, x as i32, y as i32, (cov * 255.0).round() as u8);
                }
            }
        }
        // Right-pointing thin chevron 
        0xE0B1 => {
            draw_aa_segment(buf, w, h, 0.5, 0.0, wf - 0.5, half_h, stroke);
            draw_aa_segment(buf, w, h, wf - 0.5, half_h, 0.5, hf, stroke);
        }
        // Left-pointing solid triangle 
        0xE0B2 => {
            for y in 0..h {
                let dy = ((y as f32 + 0.5) - half_h).abs();
                let edge_x = wf * (dy / half_h).min(1.0);
                for x in 0..w {
                    let cov = (x as f32 + 1.0 - edge_x).clamp(0.0, 1.0);
                    set_px_max(buf, w, h, x as i32, y as i32, (cov * 255.0).round() as u8);
                }
            }
        }
        // Left-pointing thin chevron 
        0xE0B3 => {
            draw_aa_segment(buf, w, h, wf - 0.5, 0.0, 0.5, half_h, stroke);
            draw_aa_segment(buf, w, h, 0.5, half_h, wf - 0.5, hf, stroke);
        }
        // Right semicircle 
        0xE0B4 => {
            for y in 0..h {
                let ny = ((y as f32 + 0.5) - half_h) / half_h;
                let edge_x = wf * (1.0 - ny * ny).max(0.0).sqrt();
                for x in 0..w {
                    let cov = (edge_x - x as f32).clamp(0.0, 1.0);
                    set_px_max(buf, w, h, x as i32, y as i32, (cov * 255.0).round() as u8);
                }
            }
        }
        // Left semicircle 
        0xE0B6 => {
            for y in 0..h {
                let ny = ((y as f32 + 0.5) - half_h) / half_h;
                let edge_x = wf * (1.0 - (1.0 - ny * ny).max(0.0).sqrt());
                for x in 0..w {
                    let cov = (x as f32 + 1.0 - edge_x).clamp(0.0, 1.0);
                    set_px_max(buf, w, h, x as i32, y as i32, (cov * 255.0).round() as u8);
                }
            }
        }
        // Right thin arc  / Left thin arc 
        0xE0B5 | 0xE0B7 => {
            let right_arc = cp == 0xE0B5;
            for y in 0..h {
                let ny = ((y as f32 + 0.5) - half_h) / half_h;
                let curve = (1.0 - ny * ny).max(0.0).sqrt();
                let target_x = if right_arc { wf * curve } else { wf * (1.0 - curve) };
                for x in 0..w {
                    let dist = ((x as f32 + 0.5) - target_x).abs();
                    let cov = (stroke * 0.5 + 0.5 - dist).clamp(0.0, 1.0);
                    set_px_max(buf, w, h, x as i32, y as i32, (cov * 255.0).round() as u8);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_and_vertical_lines_touch_cell_edges_without_gaps() {
        let (w, h) = (10u32, 20u32);
        let horiz = rasterize('─', w, h).unwrap();
        let mid_y = (h / 2) as usize;
        // Every column along center row must be fully lit for seamless joins.
        for x in 0..w as usize {
            assert_eq!(horiz[mid_y * w as usize + x], 255, "gap at x={x}");
        }

        let vert = rasterize('│', w, h).unwrap();
        let mid_x = (w / 2) as usize;
        for y in 0..h as usize {
            assert_eq!(vert[y * w as usize + mid_x], 255, "gap at y={y}");
        }
    }

    #[test]
    fn block_elements_and_powerline_cover_expected_regions() {
        let (w, h) = (12u32, 24u32);
        let full = rasterize('█', w, h).unwrap();
        assert!(full.iter().all(|&p| p == 255));

        let upper = rasterize('▀', w, h).unwrap();
        assert_eq!(upper[0], 255);
        assert_eq!(upper[(h as usize - 1) * w as usize], 0);

        let shade = rasterize('▒', w, h).unwrap();
        assert!(shade.iter().all(|&p| p == 128));

        let pl = rasterize('\u{E0B0}', w, h).unwrap();
        // Left edge middle is solid, top-right corner is empty.
        assert_eq!(pl[(h as usize / 2) * w as usize], 255);
        assert_eq!(pl[w as usize - 1], 0);
    }
}
