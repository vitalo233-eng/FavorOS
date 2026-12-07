use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Id, Kind,
            },
            ImportMem, Renderer,
        },
    },
    utils::{Logical, Point, Rectangle, Size, Transform},
};

const TOP_RGB: (f32, f32, f32) = (0x0B as f32, 0x12 as f32, 0x30 as f32);
const BOTTOM_RGB: (f32, f32, f32) = (0x11 as f32, 0x1C as f32, 0x44 as f32);

/// 8x8 Bayer ordered dithering threshold matrix (0..63).
const BAYER_8X8: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// Vertical background gradient (#0B1230 -> #111C44) with ordered dithering for software
/// fallback (Pixman) and a stable element ID for the GPU gradient shader.
#[derive(Debug)]
pub struct BackgroundGradient {
    shader_id: Id,
    cached_size: Option<Size<i32, Logical>>,
    cached_buffer: Option<MemoryRenderBuffer>,
}

impl Default for BackgroundGradient {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundGradient {
    pub fn new() -> Self {
        Self {
            shader_id: Id::new(),
            cached_size: None,
            cached_buffer: None,
        }
    }

    pub fn shader_id(&self) -> Id {
        self.shader_id.clone()
    }

    /// Generate or reuse an 8x8 Bayer-dithered RGBA gradient buffer at `output_logical_size`
    /// for Pixman software rendering (eliminates 8-bit gradient banding).
    pub fn render_element_pixman<R>(
        &mut self,
        renderer: &mut R,
        output_logical_size: Size<i32, Logical>,
    ) -> Result<MemoryRenderBufferRenderElement<R>, R::Error>
    where
        R: Renderer + ImportMem,
        R::TextureId: Send + Clone + 'static,
    {
        if self.cached_size != Some(output_logical_size) || self.cached_buffer.is_none() {
            let w = output_logical_size.w.max(1) as usize;
            let h = output_logical_size.h.max(1) as usize;
            let pixels = generate_dithered_gradient_rgba(w, h);
            let size = Size::from((w as i32, h as i32));
            let buffer = MemoryRenderBuffer::from_slice(
                &pixels,
                Fourcc::Abgr8888,
                size,
                1,
                Transform::Normal,
                Some(vec![Rectangle::from_size(size)]),
            );
            self.cached_size = Some(output_logical_size);
            self.cached_buffer = Some(buffer);
        }

        let buffer = self
            .cached_buffer
            .as_ref()
            .expect("cached_buffer was just populated");

        MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            Point::from((0.0, 0.0)),
            buffer,
            Some(1.0),
            None,
            Some(output_logical_size),
            Kind::Unspecified,
        )
    }
}

fn generate_dithered_gradient_rgba(w: usize, h: usize) -> Vec<u8> {
    let mut pixels = vec![0u8; w * h * 4];
    let denom = (h.saturating_sub(1)).max(1) as f32;

    for y in 0..h {
        let t = y as f32 / denom;
        let rf = TOP_RGB.0 + (BOTTOM_RGB.0 - TOP_RGB.0) * t;
        let gf = TOP_RGB.1 + (BOTTOM_RGB.1 - TOP_RGB.1) * t;
        let bf = TOP_RGB.2 + (BOTTOM_RGB.2 - TOP_RGB.2) * t;
        let bayer_row = &BAYER_8X8[y & 7];
        let row_off = y * w * 4;

        for x in 0..w {
            // Ordered threshold in [-0.5, +0.5) to break 8-bit quantization steps cleanly.
            let dither = (bayer_row[x & 7] as f32 + 0.5) / 64.0 - 0.5;
            let idx = row_off + x * 4;
            pixels[idx] = (rf + dither).round().clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = (gf + dither).round().clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = (bf + dither).round().clamp(0.0, 255.0) as u8;
            pixels[idx + 3] = 0xFF;
        }
    }

    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dithered_gradient_spans_top_to_bottom_colors_smoothly() {
        let rgba = generate_dithered_gradient_rgba(16, 128);
        assert_eq!(rgba.len(), 16 * 128 * 4);
        // Top row should be within 1 step of #0B1230.
        assert!((rgba[0] as i32 - 0x0B).abs() <= 1);
        assert!((rgba[1] as i32 - 0x12).abs() <= 1);
        assert!((rgba[2] as i32 - 0x30).abs() <= 1);
        assert_eq!(rgba[3], 0xFF);

        // Bottom row should be within 1 step of #111C44.
        let last = (127 * 16) * 4;
        assert!((rgba[last] as i32 - 0x11).abs() <= 1);
        assert!((rgba[last + 1] as i32 - 0x1C).abs() <= 1);
        assert!((rgba[last + 2] as i32 - 0x44).abs() <= 1);
    }
}
