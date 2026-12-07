use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Kind,
            },
            ImportMem, Renderer,
        },
    },
    utils::{Logical, Point, Rectangle, Size, Transform},
};

const GRADIENT_HEIGHT: i32 = 256;
const TOP_RGB: (f32, f32, f32) = (0x0B as f32, 0x12 as f32, 0x30 as f32);
const BOTTOM_RGB: (f32, f32, f32) = (0x11 as f32, 0x1C as f32, 0x44 as f32);

/// Vertical background gradient (#0B1230 -> #111C44) cached as a 1x256 texture strip.
#[derive(Debug, Clone)]
pub struct BackgroundGradient {
    buffer: MemoryRenderBuffer,
}

impl Default for BackgroundGradient {
    fn default() -> Self {
        Self::new()
    }
}

impl BackgroundGradient {
    pub fn new() -> Self {
        let mut pixels = Vec::with_capacity((GRADIENT_HEIGHT * 4) as usize);
        let denom = (GRADIENT_HEIGHT - 1) as f32;
        for y in 0..GRADIENT_HEIGHT {
            let t = y as f32 / denom;
            let r = (TOP_RGB.0 + (BOTTOM_RGB.0 - TOP_RGB.0) * t).round() as u8;
            let g = (TOP_RGB.1 + (BOTTOM_RGB.1 - TOP_RGB.1) * t).round() as u8;
            let b = (TOP_RGB.2 + (BOTTOM_RGB.2 - TOP_RGB.2) * t).round() as u8;
            pixels.extend_from_slice(&[r, g, b, 0xFF]);
        }

        let size = Size::from((1, GRADIENT_HEIGHT));
        let buffer = MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Abgr8888,
            size,
            1,
            Transform::Normal,
            Some(vec![Rectangle::from_size(size)]),
        );

        Self { buffer }
    }

    pub fn render_element<R>(
        &self,
        renderer: &mut R,
        output_logical_size: Size<i32, Logical>,
    ) -> Result<MemoryRenderBufferRenderElement<R>, R::Error>
    where
        R: Renderer + ImportMem,
        R::TextureId: Send + Clone + 'static,
    {
        MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            Point::from((0.0, 0.0)),
            &self.buffer,
            Some(1.0),
            Some(Rectangle::from_size((1.0, GRADIENT_HEIGHT as f64).into())),
            Some(output_logical_size),
            Kind::Unspecified,
        )
    }
}
