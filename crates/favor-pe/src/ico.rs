//! Pure-Rust ICO / PE `RT_ICON` image decoder and PNG encoder.
//!
//! Converts Windows icon resources (embedded PNG frames or BMP DIB frames at 32/24/8/4/1 bpp
//! with AND transparency masks) into standard RGBA PNG bytes without external dependencies.

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

#[derive(Debug, Clone)]
pub(crate) enum IconFrame {
    Png {
        width: u32,
        height: u32,
        bpp: u16,
        bytes: Vec<u8>,
    },
    Rgba {
        width: u32,
        height: u32,
        bpp: u16,
        pixels: Vec<u8>,
    },
}

impl IconFrame {
    pub(crate) fn score(&self) -> (u32, u16, u8) {
        match self {
            // Prefer largest dimension (capped at 512), highest bit depth, then native PNG.
            IconFrame::Png { width, height, bpp, .. } => {
                ((*width).min(*height).min(512), *bpp, 1)
            }
            IconFrame::Rgba { width, height, bpp, .. } => {
                ((*width).min(*height).min(512), *bpp, 0)
            }
        }
    }

    pub(crate) fn into_png(self) -> Option<Vec<u8>> {
        match self {
            IconFrame::Png { bytes, .. } => Some(bytes),
            IconFrame::Rgba { width, height, pixels, .. } => {
                encode_rgba_png(width, height, &pixels)
            }
        }
    }
}

/// Decodes a standalone `.ico` file and returns the highest-quality frame as PNG bytes.
pub fn ico_bytes_to_png(ico: &[u8]) -> Option<Vec<u8>> {
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let icon_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || (icon_type != 1 && icon_type != 2) || count == 0 {
        return None;
    }

    let mut best: Option<IconFrame> = None;
    for i in 0..count.min(256) {
        let off = 6 + i * 16;
        if off + 16 > ico.len() {
            break;
        }
        let dir_w = if ico[off] == 0 { 256 } else { ico[off] as u32 };
        let dir_h = if ico[off + 1] == 0 { 256 } else { ico[off + 1] as u32 };
        let dir_bpp = u16::from_le_bytes([ico[off + 6], ico[off + 7]]);
        let img_size = u32::from_le_bytes([
            ico[off + 8],
            ico[off + 9],
            ico[off + 10],
            ico[off + 11],
        ]) as usize;
        let img_off = u32::from_le_bytes([
            ico[off + 12],
            ico[off + 13],
            ico[off + 14],
            ico[off + 15],
        ]) as usize;
        let Some(end) = img_off.checked_add(img_size) else {
            continue;
        };
        if end > ico.len() {
            continue;
        }
        if let Some(frame) = decode_icon_payload(&ico[img_off..end], Some((dir_w, dir_h, dir_bpp))) {
            let replace = best
                .as_ref()
                .map_or(true, |cur| frame.score() > cur.score());
            if replace {
                best = Some(frame);
            }
        }
    }
    best.and_then(IconFrame::into_png)
}

/// Decodes a single `RT_ICON` or `.ico` image payload (either embedded PNG or BMP DIB).
pub(crate) fn decode_icon_payload(
    raw: &[u8],
    dir_hint: Option<(u32, u32, u16)>,
) -> Option<IconFrame> {
    if raw.len() >= 24 && raw[..8] == PNG_MAGIC {
        // Parse IHDR chunk immediately following signature: [len:4]["IHDR":4][w:4][h:4][depth:1][ctype:1]
        if &raw[12..16] == b"IHDR" {
            let w = u32::from_be_bytes([raw[16], raw[17], raw[18], raw[19]]);
            let h = u32::from_be_bytes([raw[20], raw[21], raw[22], raw[23]]);
            if w > 0 && h > 0 && w <= 4096 && h <= 4096 {
                return Some(IconFrame::Png {
                    width: w,
                    height: h,
                    bpp: 32,
                    bytes: raw.to_vec(),
                });
            }
        }
        // Fallback when PNG header exists with custom chunk layout.
        if let Some((w, h, bpp)) = dir_hint {
            return Some(IconFrame::Png {
                width: w,
                height: h,
                bpp: bpp.max(32),
                bytes: raw.to_vec(),
            });
        }
        return None;
    }

    decode_dib_icon(raw)
}

fn decode_dib_icon(raw: &[u8]) -> Option<IconFrame> {
    if raw.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if header_size < 40 || header_size > raw.len() {
        return None;
    }
    let bi_width = i32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let bi_height = i32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    let bi_bit_count = u16::from_le_bytes([raw[14], raw[15]]);
    let bi_compression = u32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]);
    let bi_clr_used = u32::from_le_bytes([raw[32], raw[33], raw[34], raw[35]]) as usize;

    // Support BI_RGB (0) and BI_BITFIELDS (3) for 32bpp.
    if bi_compression != 0 && !(bi_compression == 3 && bi_bit_count == 32) {
        return None;
    }
    if bi_width <= 0 || bi_height == 0 {
        return None;
    }

    let width = bi_width as u32;
    let top_down = bi_height < 0;
    let total_h = bi_height.unsigned_abs();
    // ICO DIBs pack XOR + AND masks vertically, so biHeight == 2 * actual_height.
    let height = if total_h >= 2 && total_h % 2 == 0 {
        total_h / 2
    } else {
        total_h
    };
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }

    let palette_entries = match bi_bit_count {
        1 => {
            if bi_clr_used > 0 {
                bi_clr_used.min(2)
            } else {
                2
            }
        }
        4 => {
            if bi_clr_used > 0 {
                bi_clr_used.min(16)
            } else {
                16
            }
        }
        8 => {
            if bi_clr_used > 0 {
                bi_clr_used.min(256)
            } else {
                256
            }
        }
        24 | 32 => bi_clr_used.min(256),
        _ => return None,
    };

    let mask_extra = if bi_compression == 3 && header_size == 40 {
        12
    } else {
        0
    };
    let palette_off = header_size + mask_extra;
    let xor_off = palette_off.checked_add(palette_entries * 4)?;
    if xor_off > raw.len() {
        return None;
    }

    let xor_stride = ((width as usize * bi_bit_count as usize + 31) / 32) * 4;
    let xor_size = xor_stride.checked_mul(height as usize)?;
    let and_off = xor_off.checked_add(xor_size)?;
    if and_off > raw.len() {
        return None;
    }

    let and_stride = ((width as usize + 31) / 32) * 4;
    let has_and_mask = and_off
        .checked_add(and_stride.saturating_mul(height as usize))
        .is_some_and(|end| end <= raw.len());

    let palette = &raw[palette_off..xor_off];
    let xor_data = &raw[xor_off..and_off];
    let and_data = if has_and_mask {
        &raw[and_off..]
    } else {
        &[]
    };

    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    let mut any_nonzero_alpha = false;

    for y in 0..height as usize {
        let src_row = if top_down { y } else { (height as usize) - 1 - y };
        let row_bytes = &xor_data[src_row * xor_stride..(src_row + 1) * xor_stride];
        for x in 0..width as usize {
            let dst = (y * width as usize + x) * 4;
            match bi_bit_count {
                32 => {
                    let s = x * 4;
                    let b = row_bytes[s];
                    let g = row_bytes[s + 1];
                    let r = row_bytes[s + 2];
                    let a = row_bytes[s + 3];
                    if a != 0 {
                        any_nonzero_alpha = true;
                    }
                    rgba[dst] = r;
                    rgba[dst + 1] = g;
                    rgba[dst + 2] = b;
                    rgba[dst + 3] = a;
                }
                24 => {
                    let s = x * 3;
                    rgba[dst] = row_bytes[s + 2];
                    rgba[dst + 1] = row_bytes[s + 1];
                    rgba[dst + 2] = row_bytes[s];
                    rgba[dst + 3] = 0xFF;
                }
                8 => {
                    let idx = row_bytes[x] as usize;
                    write_palette_rgba(&mut rgba[dst..dst + 4], palette, idx);
                }
                4 => {
                    let byte = row_bytes[x / 2];
                    let idx = if x % 2 == 0 {
                        (byte >> 4) & 0x0F
                    } else {
                        byte & 0x0F
                    } as usize;
                    write_palette_rgba(&mut rgba[dst..dst + 4], palette, idx);
                }
                1 => {
                    let byte = row_bytes[x / 8];
                    let idx = ((byte >> (7 - (x % 8))) & 1) as usize;
                    write_palette_rgba(&mut rgba[dst..dst + 4], palette, idx);
                }
                _ => return None,
            }
        }
    }

    // Apply 1-bit AND mask for < 32bpp images, or 32bpp icons whose alpha channel is unused (all 0).
    let apply_and_mask = bi_bit_count < 32 || !any_nonzero_alpha;
    if apply_and_mask {
        for y in 0..height as usize {
            let src_row = if top_down { y } else { (height as usize) - 1 - y };
            for x in 0..width as usize {
                let dst = (y * width as usize + x) * 4;
                if has_and_mask {
                    let mask_byte = and_data[src_row * and_stride + (x / 8)];
                    let transparent = ((mask_byte >> (7 - (x % 8))) & 1) != 0;
                    rgba[dst + 3] = if transparent { 0 } else { 0xFF };
                } else if bi_bit_count == 32 && !any_nonzero_alpha {
                    rgba[dst + 3] = 0xFF;
                }
            }
        }
    }

    Some(IconFrame::Rgba {
        width,
        height,
        bpp: bi_bit_count,
        pixels: rgba,
    })
}

fn write_palette_rgba(dst: &mut [u8], palette: &[u8], idx: usize) {
    let off = idx * 4;
    if off + 3 <= palette.len() {
        dst[0] = palette[off + 2];
        dst[1] = palette[off + 1];
        dst[2] = palette[off];
        dst[3] = 0xFF;
    } else {
        dst.copy_from_slice(&[0, 0, 0, 0xFF]);
    }
}

/// Encodes top-down 8-bit RGBA pixels into a standards-compliant PNG using stored DEFLATE blocks.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let row_bytes = (width as usize).checked_mul(4)?;
    let expected = row_bytes.checked_mul(height as usize)?;
    if rgba.len() != expected {
        return None;
    }

    // Build filtered scanlines (filter type 0 = None for each row).
    let raw_len = (row_bytes + 1).checked_mul(height as usize)?;
    let mut scanlines = Vec::with_capacity(raw_len);
    for y in 0..height as usize {
        scanlines.push(0u8);
        scanlines.extend_from_slice(&rgba[y * row_bytes..(y + 1) * row_bytes]);
    }

    // Wrap scanlines in a valid zlib stream of uncompressed DEFLATE stored blocks.
    let num_blocks = scanlines.len().div_ceil(65535).max(1);
    let mut zlib = Vec::with_capacity(2 + scanlines.len() + num_blocks * 5 + 4);
    zlib.push(0x78); // CMF: deflate, 32K window
    zlib.push(0x01); // FLG: no dict, check bits valid (0x7801 % 31 == 0)

    let mut pos = 0usize;
    while pos < scanlines.len() {
        let take = (scanlines.len() - pos).min(65535);
        let is_final = pos + take == scanlines.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len16 = take as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&scanlines[pos..pos + take]);
        pos += take;
    }
    zlib.extend_from_slice(&adler32(&scanlines).to_be_bytes());

    let mut out = Vec::with_capacity(8 + 25 + zlib.len() + 12 + 12);
    out.extend_from_slice(&PNG_MAGIC);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    ihdr[10] = 0; // deflate
    ihdr[11] = 0; // adaptive filtering
    ihdr[12] = 0; // non-interlaced
    write_png_chunk(&mut out, *b"IHDR", &ihdr);
    write_png_chunk(&mut out, *b"IDAT", &zlib);
    write_png_chunk(&mut out, *b"IEND", &[]);
    Some(out)
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_two(&chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in data {
        s1 = (s1 + u32::from(b)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn crc32_two(a: &[u8], b: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in a.iter().chain(b.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_32bpp_dib(w: u32, h: u32, bgra: [u8; 4]) -> Vec<u8> {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&(w as i32).to_le_bytes());
        dib.extend_from_slice(&((h * 2) as i32).to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes()); // planes
        dib.extend_from_slice(&32u16.to_le_bytes()); // bpp
        dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        dib.extend_from_slice(&((w * h * 4) as u32).to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        for _ in 0..(w * h) {
            dib.extend_from_slice(&bgra);
        }
        let and_stride = ((w as usize + 31) / 32) * 4;
        dib.resize(dib.len() + and_stride * h as usize, 0);
        dib
    }

    fn make_24bpp_dib_with_mask(w: u32, h: u32, bgr: [u8; 3]) -> Vec<u8> {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&(w as i32).to_le_bytes());
        dib.extend_from_slice(&((h * 2) as i32).to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        let xor_stride = ((w as usize * 24 + 31) / 32) * 4;
        for _ in 0..h {
            let mut row = vec![0u8; xor_stride];
            for x in 0..w as usize {
                row[x * 3] = bgr[0];
                row[x * 3 + 1] = bgr[1];
                row[x * 3 + 2] = bgr[2];
            }
            dib.extend_from_slice(&row);
        }
        let and_stride = ((w as usize + 31) / 32) * 4;
        // Mark pixel (0, 0) (in bottom-up row h-1) transparent.
        for r in 0..h as usize {
            let mut row = vec![0u8; and_stride];
            if r == (h as usize - 1) {
                row[0] = 0x80;
            }
            dib.extend_from_slice(&row);
        }
        dib
    }

    #[test]
    fn decodes_32bpp_and_24bpp_dib_to_valid_png() {
        let dib32 = make_32bpp_dib(16, 16, [0x10, 0x80, 0xF0, 0xFF]);
        let frame32 = decode_icon_payload(&dib32, None).expect("32bpp DIB");
        let png32 = frame32.into_png().expect("PNG encode");
        assert_eq!(&png32[0..8], &PNG_MAGIC);
        assert_eq!(&png32[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes([png32[16], png32[17], png32[18], png32[19]]), 16);
        assert_eq!(u32::from_be_bytes([png32[20], png32[21], png32[22], png32[23]]), 16);

        let dib24 = make_24bpp_dib_with_mask(8, 8, [0xAA, 0xBB, 0xCC]);
        let frame24 = decode_icon_payload(&dib24, None).expect("24bpp DIB");
        if let IconFrame::Rgba { pixels, .. } = &frame24 {
            // Top-left pixel (0,0) was masked out -> alpha 0; pixel (1,0) -> alpha 255.
            assert_eq!(pixels[3], 0);
            assert_eq!(pixels[4..8], [0xCC, 0xBB, 0xAA, 0xFF]);
        } else {
            panic!("expected RGBA frame");
        }
        let png24 = frame24.into_png().expect("PNG encode");
        assert_eq!(&png24[0..8], &PNG_MAGIC);
    }

    #[test]
    fn ico_bytes_to_png_picks_highest_resolution_entry() {
        let small = make_32bpp_dib(16, 16, [0, 0, 255, 255]);
        let large_png = encode_rgba_png(64, 64, &vec![0x44u8; 64 * 64 * 4]).unwrap();

        let mut ico = Vec::new();
        ico.extend_from_slice(&0u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&2u16.to_le_bytes());
        let off0 = (6 + 32) as u32;
        let off1 = off0 + small.len() as u32;
        // Entry 0: 16x16 DIB
        ico.extend_from_slice(&[16, 16, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(small.len() as u32).to_le_bytes());
        ico.extend_from_slice(&off0.to_le_bytes());
        // Entry 1: 64x64 PNG
        ico.extend_from_slice(&[64, 64, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(large_png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&off1.to_le_bytes());
        ico.extend_from_slice(&small);
        ico.extend_from_slice(&large_png);

        let chosen = ico_bytes_to_png(&ico).expect("best PNG");
        assert_eq!(chosen, large_png);
    }
}
