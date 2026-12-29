#![allow(clippy::too_many_arguments)]

use smithay::{
    backend::renderer::{
        element::{
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            surface::WaylandSurfaceRenderElement,
            AsRenderElements, Kind,
        },
        Color32F, ImportAll, ImportMem, Renderer, Texture,
    },
    input::pointer::CursorImageStatus,
    render_elements,
    utils::{Logical, Physical, Point, Rectangle, Scale},
};
use tracing::warn;

pub static CLEAR_COLOR: Color32F = Color32F::new(0x0B as f32 / 255.0, 0x12 as f32 / 255.0, 0x30 as f32 / 255.0, 1.0);
pub static CLEAR_COLOR_FULLSCREEN: Color32F = Color32F::new(0.0, 0.0, 0.0, 1.0);

pub struct PointerElement {
    buffer: Option<MemoryRenderBuffer>,
    status: CursorImageStatus,
    /// The arrow of the other mouse during remote help: picture, its tip, place among the monitors.
    pub other: Option<(MemoryRenderBuffer, Point<i32, Logical>, Point<f64, Logical>)>,
}

impl Default for PointerElement {
    fn default() -> Self {
        Self {
            buffer: Default::default(),
            status: CursorImageStatus::default_named(),
            other: None,
        }
    }
}

impl PointerElement {
    pub fn set_status(&mut self, status: CursorImageStatus) {
        self.status = status;
    }

    pub fn set_buffer(&mut self, buffer: MemoryRenderBuffer) {
        self.buffer = Some(buffer);
    }

    /// The arrow of the other mouse on the monitor at `area`.
    pub fn other_arrow<R>(&self, renderer: &mut R, area: Rectangle<i32, Logical>, scale: Scale<f64>) -> Option<PointerRenderElement<R>>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Clone + Send + 'static,
    {
        let (buffer, tip, at) = self.other.as_ref().filter(|o| area.to_f64().contains(o.2))?;
        let at = (*at - area.loc.to_f64() - tip.to_f64()).to_physical(scale).to_i32_round::<i32>();
        // The plane for the cursor is for the other one.
        MemoryRenderBufferRenderElement::from_buffer(renderer, at.to_f64(), buffer, None, None, None, Kind::Unspecified)
            .inspect_err(|err| warn!("Failed to upload cursor buffer: {err}"))
            .ok()
            .map(PointerRenderElement::from)
    }
}

/// Returns `true` when cursor-adjacent launch feedback should be rendered alongside the pointer.
pub fn launch_fx_allowed(status: &CursorImageStatus, locked: bool) -> bool {
    !locked && !matches!(status, CursorImageStatus::Hidden)
}

render_elements! {
    pub PointerRenderElement<R> where R: ImportAll + ImportMem;
    Surface=WaylandSurfaceRenderElement<R>,
    Memory=MemoryRenderBufferRenderElement<R>,
}

impl<R: Renderer> std::fmt::Debug for PointerRenderElement<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Surface(arg0) => f.debug_tuple("Surface").field(arg0).finish(),
            Self::Memory(arg0) => f.debug_tuple("Memory").field(arg0).finish(),
            Self::_GenericCatcher(arg0) => f.debug_tuple("_GenericCatcher").field(arg0).finish(),
        }
    }
}

impl<T: Texture + Clone + Send + 'static, R> AsRenderElements<R> for PointerElement
where
    R: Renderer<TextureId = T> + ImportAll + ImportMem,
{
    type RenderElement = PointerRenderElement<R>;
    fn render_elements<E>(
        &self,
        renderer: &mut R,
        location: Point<i32, Physical>,
        scale: Scale<f64>,
        alpha: f32,
    ) -> Vec<E>
    where
        E: From<PointerRenderElement<R>>,
    {
        match &self.status {
            CursorImageStatus::Hidden => vec![],
            // Render the default cursor for named shapes.
            CursorImageStatus::Named(_) => {
                if let Some(buffer) = self.buffer.as_ref() {
                    match MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        location.to_f64(),
                        buffer,
                        None,
                        None,
                        None,
                        Kind::Cursor,
                    ) {
                        Ok(element) => vec![PointerRenderElement::<R>::from(element).into()],
                        Err(err) => {
                            warn!("Failed to upload cursor buffer: {err}");
                            vec![]
                        }
                    }
                } else {
                    vec![]
                }
            }
            CursorImageStatus::Surface(surface) => {
                let elements: Vec<PointerRenderElement<R>> =
                    smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                        renderer,
                        surface,
                        location,
                        scale,
                        alpha,
                        Kind::Cursor,
                    );
                elements.into_iter().map(E::from).collect()
            }
        }
    }
}
