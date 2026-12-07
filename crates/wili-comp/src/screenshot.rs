use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
};

use image::{
    codecs::png::{CompressionType, FilterType, PngEncoder},
    ExtendedColorType, ImageEncoder,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        drm::DrmDeviceFd,
        renderer::{
            damage::OutputDamageTracker,
            element::RenderElement,
            gles::{GlesRenderbuffer, GlesRenderer, GlesTexture},
            multigpu::{gbm::GbmGlesBackend, MultiRenderer},
            pixman::PixmanRenderer,
            Bind, Color32F, ExportMem, Offscreen, Renderer, Texture,
        },
    },
    output::Output,
    reexports::pixman,
    utils::{Buffer as BufferCoord, Rectangle, Scale, Size, Transform},
};

pub type CaptureResult = (PathBuf, Result<(), String>);

#[derive(Debug)]
struct OutputCapture {
    output_name: String,
    path: PathBuf,
    result: Option<Result<(), String>>,
}

#[derive(Debug)]
struct PendingScreenshot {
    client_id: u64,
    targets: Vec<OutputCapture>,
}

/// Tracks in-flight IPC screenshot requests across one or more outputs.
#[derive(Debug, Default)]
pub struct ScreenshotQueue {
    pending: Vec<PendingScreenshot>,
}

impl ScreenshotQueue {
    pub fn enqueue(
        &mut self,
        client_id: u64,
        base_path: PathBuf,
        output_names: &[String],
    ) -> Result<(), String> {
        if output_names.is_empty() {
            return Err("no outputs available".to_string());
        }

        let targets = build_output_paths(&base_path, output_names)
            .into_iter()
            .map(|(output_name, path)| OutputCapture {
                output_name,
                path,
                result: None,
            })
            .collect();

        self.pending.push(PendingScreenshot { client_id, targets });
        Ok(())
    }

    pub fn has_any_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn has_pending_for_output(&self, output_name: &str) -> bool {
        self.pending.iter().any(|req| {
            req.targets
                .iter()
                .any(|t| t.output_name == output_name && t.result.is_none())
        })
    }

    pub fn has_pending_for_client(&self, client_id: u64) -> bool {
        self.pending.iter().any(|req| req.client_id == client_id)
    }

    /// Collect all target file paths waiting for the next rendered frame of `output_name`.
    pub fn paths_for_output(&self, output_name: &str) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for req in &self.pending {
            for target in &req.targets {
                if target.output_name == output_name
                    && target.result.is_none()
                    && !paths.contains(&target.path)
                {
                    paths.push(target.path.clone());
                }
            }
        }
        paths
    }

    /// Record capture results for `output_name` and return `(client_id, response)` pairs
    /// for all requests that are now complete.
    pub fn record_output_results(
        &mut self,
        output_name: &str,
        results: &[CaptureResult],
    ) -> Vec<(u64, String)> {
        for req in &mut self.pending {
            for target in &mut req.targets {
                if target.output_name == output_name && target.result.is_none() {
                    if let Some((_, res)) = results.iter().find(|(path, _)| path == &target.path) {
                        target.result = Some(res.clone());
                    }
                }
            }
        }
        self.drain_completed()
    }

    /// Fail pending captures for an output that was disconnected before rendering.
    pub fn remove_output(&mut self, output_name: &str) -> Vec<(u64, String)> {
        for req in &mut self.pending {
            for target in &mut req.targets {
                if target.output_name == output_name && target.result.is_none() {
                    target.result = Some(Err(format!("output {output_name} disconnected")));
                }
            }
        }
        self.drain_completed()
    }

    /// Drop any pending requests owned by a disconnected IPC client.
    pub fn cancel_client(&mut self, client_id: u64) {
        self.pending.retain(|req| req.client_id != client_id);
    }

    fn drain_completed(&mut self) -> Vec<(u64, String)> {
        let mut completed = Vec::new();
        let mut remaining = Vec::with_capacity(self.pending.len());

        for req in self.pending.drain(..) {
            if req.targets.iter().all(|t| t.result.is_some()) {
                let first_error = req.targets.iter().find_map(|t| match &t.result {
                    Some(Err(err)) => Some(err.clone()),
                    _ => None,
                });
                let response = match first_error {
                    Some(err) => format!("err {err}"),
                    None => {
                        let paths = req
                            .targets
                            .iter()
                            .map(|t| t.path.to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join(" ");
                        format!("ok {paths}")
                    }
                };
                completed.push((req.client_id, response));
            } else {
                remaining.push(req);
            }
        }

        self.pending = remaining;
        completed
    }
}

/// Build per-output PNG paths: `<path>` for a single output, or `<stem>-<output>.png` for multiple.
pub fn build_output_paths(base_path: &Path, output_names: &[String]) -> Vec<(String, PathBuf)> {
    if output_names.len() == 1 {
        return vec![(output_names[0].clone(), base_path.to_path_buf())];
    }

    let raw = base_path.to_string_lossy();
    let stem = if raw.len() >= 4 && raw[raw.len() - 4..].eq_ignore_ascii_case(".png") {
        &raw[..raw.len() - 4]
    } else {
        raw.as_ref()
    };

    output_names
        .iter()
        .map(|name| {
            let safe_name = name.replace('/', "_");
            (name.clone(), PathBuf::from(format!("{stem}-{safe_name}.png")))
        })
        .collect()
}

/// Renderer capability for capturing an output's render elements into an RGBA8 buffer.
pub trait ScreenshotRenderer: Renderer + Sized {
    fn capture_output_rgba<E: RenderElement<Self>>(
        &mut self,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String>;
}

impl ScreenshotRenderer for GlesRenderer {
    fn capture_output_rgba<E: RenderElement<Self>>(
        &mut self,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        capture_offscreen_rgba::<Self, GlesRenderbuffer, E>(self, output, elements, clear_color)
            .or_else(|_| capture_offscreen_rgba::<Self, GlesTexture, E>(self, output, elements, clear_color))
    }
}

impl ScreenshotRenderer
    for MultiRenderer<
        '_,
        '_,
        GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
        GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
    >
{
    fn capture_output_rgba<E: RenderElement<Self>>(
        &mut self,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        capture_offscreen_rgba::<Self, GlesRenderbuffer, E>(self, output, elements, clear_color)
            .or_else(|_| capture_offscreen_rgba::<Self, GlesTexture, E>(self, output, elements, clear_color))
    }
}

impl ScreenshotRenderer for PixmanRenderer {
    fn capture_output_rgba<E: RenderElement<Self>>(
        &mut self,
        output: &Output,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        capture_offscreen_rgba::<Self, pixman::Image<'static, 'static>, E>(
            self,
            output,
            elements,
            clear_color,
        )
    }
}

/// Render `elements` into a fresh upright offscreen `Abgr8888` ([R, G, B, A]) buffer and read back pixels.
fn capture_offscreen_rgba<R, T, E>(
    renderer: &mut R,
    output: &Output,
    elements: &[E],
    clear_color: Color32F,
) -> Result<(u32, u32, Vec<u8>), String>
where
    R: Renderer + Offscreen<T> + Bind<T> + ExportMem,
    R::TextureId: Texture,
    E: RenderElement<R>,
{
    let mode = output
        .current_mode()
        .ok_or_else(|| format!("output {} has no active mode", output.name()))?;
    let physical_size = output.current_transform().transform_size(mode.size);
    if physical_size.w <= 0 || physical_size.h <= 0 {
        return Err(format!(
            "output {} has invalid size {}x{}",
            output.name(),
            physical_size.w,
            physical_size.h
        ));
    }

    let scale = Scale::from(output.current_scale().fractional_scale());
    let buffer_size: Size<i32, BufferCoord> = (physical_size.w, physical_size.h).into();

    // Fourcc::Abgr8888 corresponds to [R, G, B, A] byte order on little-endian targets
    // in both GLES (GL_RGBA/GL_UNSIGNED_BYTE) and Pixman (PIXMAN_a8b8g8r8).
    let mut target = renderer
        .create_buffer(Fourcc::Abgr8888, buffer_size)
        .map_err(|err| format!("failed to allocate offscreen screenshot buffer: {err}"))?;

    let mapping = {
        let mut framebuffer = renderer
            .bind(&mut target)
            .map_err(|err| format!("failed to bind offscreen screenshot buffer: {err}"))?;

        // Rendering with Transform::Normal into an offscreen buffer yields top-to-bottom rows
        // for both GLES (via Smithay's internal flip180 + glReadPixels) and Pixman.
        let mut tracker = OutputDamageTracker::new(physical_size, scale, Transform::Normal);
        let render_result = tracker
            .render_output(renderer, &mut framebuffer, 0, elements, clear_color)
            .map_err(|err| format!("failed to render offscreen screenshot: {err}"))?;

        let _ = renderer.wait(&render_result.sync);

        renderer
            .copy_framebuffer(
                &framebuffer,
                Rectangle::from_size(buffer_size),
                Fourcc::Abgr8888,
            )
            .map_err(|err| format!("failed to read back screenshot framebuffer: {err}"))?
    };

    let pixels = {
        let slice = renderer
            .map_texture(&mapping)
            .map_err(|err| format!("failed to map screenshot pixels: {err}"))?;
        slice.to_vec()
    };
    drop(mapping);
    let _ = renderer.cleanup_texture_cache();

    let width = physical_size.w as u32;
    let height = physical_size.h as u32;
    let expected_len = (width as usize) * (height as usize) * 4;
    if pixels.len() < expected_len {
        return Err(format!(
            "screenshot buffer truncated: got {} bytes, expected {}",
            pixels.len(),
            expected_len
        ));
    }

    Ok((width, height, pixels[..expected_len].to_vec()))
}

/// Capture an output once and save the resulting PNG to each requested path.
pub fn capture_output_to_paths<R, E>(
    renderer: &mut R,
    output: &Output,
    elements: &[E],
    clear_color: Color32F,
    paths: &[PathBuf],
) -> Vec<CaptureResult>
where
    R: ScreenshotRenderer,
    E: RenderElement<R>,
{
    match renderer.capture_output_rgba(output, elements, clear_color) {
        Ok((width, height, rgba)) => paths
            .iter()
            .map(|path| (path.clone(), save_rgba_png(path, width, height, &rgba)))
            .collect(),
        Err(err) => paths
            .iter()
            .map(|path| (path.clone(), Err(err.clone())))
            .collect(),
    }
}

/// Encode tightly packed RGBA8 pixel data to a PNG file.
pub fn save_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let file = File::create(path).map_err(|err| format!("failed to create {}: {err}", path.display()))?;
    let writer = BufWriter::new(file);
    let encoder = PngEncoder::new_with_quality(writer, CompressionType::Fast, FilterType::Sub);
    encoder
        .write_image(rgba, width, height, ExtendedColorType::Rgba8)
        .map_err(|err| format!("failed to write PNG {}: {err}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_paths_single_output_keeps_exact_path() {
        let outputs = vec!["Virtual-1".to_string()];
        let result = build_output_paths(Path::new("/tmp/a.png"), &outputs);
        assert_eq!(result, vec![("Virtual-1".to_string(), PathBuf::from("/tmp/a.png"))]);
    }

    #[test]
    fn build_paths_multiple_outputs_inserts_output_name() {
        let outputs = vec!["DP-1".to_string(), "HDMI-A-1".to_string()];
        let result = build_output_paths(Path::new("/tmp/a.png"), &outputs);
        assert_eq!(
            result,
            vec![
                ("DP-1".to_string(), PathBuf::from("/tmp/a-DP-1.png")),
                ("HDMI-A-1".to_string(), PathBuf::from("/tmp/a-HDMI-A-1.png")),
            ]
        );
    }

    #[test]
    fn build_paths_multiple_outputs_without_extension() {
        let outputs = vec!["DP-1".to_string(), "eDP-1".to_string()];
        let result = build_output_paths(Path::new("/tmp/shot"), &outputs);
        assert_eq!(
            result,
            vec![
                ("DP-1".to_string(), PathBuf::from("/tmp/shot-DP-1.png")),
                ("eDP-1".to_string(), PathBuf::from("/tmp/shot-eDP-1.png")),
            ]
        );
    }

    #[test]
    fn queue_completes_only_after_all_outputs_capture() {
        let mut queue = ScreenshotQueue::default();
        let outputs = vec!["DP-1".to_string(), "HDMI-A-1".to_string()];
        queue
            .enqueue(7, PathBuf::from("/tmp/shot.png"), &outputs)
            .expect("enqueue succeeds");

        assert!(queue.has_pending_for_output("DP-1"));
        assert!(queue.has_pending_for_output("HDMI-A-1"));

        let done = queue.record_output_results("DP-1", &[(PathBuf::from("/tmp/shot-DP-1.png"), Ok(()))]);
        assert!(done.is_empty());
        assert!(!queue.has_pending_for_output("DP-1"));
        assert!(queue.has_pending_for_output("HDMI-A-1"));

        let done = queue.record_output_results(
            "HDMI-A-1",
            &[(PathBuf::from("/tmp/shot-HDMI-A-1.png"), Ok(()))],
        );
        assert_eq!(
            done,
            vec![(7, "ok /tmp/shot-DP-1.png /tmp/shot-HDMI-A-1.png".to_string())]
        );
        assert!(!queue.has_any_pending());
    }

    #[test]
    fn queue_propagates_error_and_disconnect() {
        let mut queue = ScreenshotQueue::default();
        let outputs = vec!["DP-1".to_string()];
        queue
            .enqueue(3, PathBuf::from("/tmp/a.png"), &outputs)
            .expect("enqueue succeeds");

        let done = queue.remove_output("DP-1");
        assert_eq!(done, vec![(3, "err output DP-1 disconnected".to_string())]);
    }

    #[test]
    fn save_rgba_png_preserves_channels_and_orientation() {
        let mut path = std::env::temp_dir();
        path.push(format!("wili-comp-test-shot-{}.png", std::process::id()));

        // 2x2 RGBA image:
        // top-left: red, top-right: green, bottom-left: blue, bottom-right: white.
        let rgba: [u8; 16] = [
            255, 0, 0, 255, 0, 255, 0, 255, // row 0 (top)
            0, 0, 255, 255, 255, 255, 255, 255, // row 1 (bottom)
        ];

        save_rgba_png(&path, 2, 2, &rgba).expect("save PNG");
        let bytes = std::fs::read(&path).expect("read PNG");
        let _ = std::fs::remove_file(&path);

        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .expect("decode PNG")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert_eq!(decoded.get_pixel(0, 1).0, [0, 0, 255, 255]);
        assert_eq!(decoded.get_pixel(1, 1).0, [255, 255, 255, 255]);
    }

    #[test]
    fn pixman_offscreen_capture_preserves_colors_and_orientation() {
        use smithay::{
            backend::renderer::element::{
                solid::{SolidColorBuffer, SolidColorRenderElement},
                Kind,
            },
            output::{Mode, PhysicalProperties, Subpixel},
            utils::Point,
        };

        let mut renderer = PixmanRenderer::new().expect("create PixmanRenderer");
        let output = Output::new(
            "test-pixman".to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Test".into(),
                model: "Test".into(),
            },
        );
        let mode = Mode {
            size: (16, 16).into(),
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), Some(Transform::Normal), None, Some((0, 0).into()));
        output.set_preferred(mode);

        let red_buf = SolidColorBuffer::new((4, 4), [1.0, 0.0, 0.0, 1.0]);
        let blue_buf = SolidColorBuffer::new((4, 4), [0.0, 0.0, 1.0, 1.0]);
        let elements = vec![
            SolidColorRenderElement::from_buffer(
                &red_buf,
                Point::from((0, 0)),
                Scale::from(1.0),
                1.0,
                Kind::Unspecified,
            ),
            SolidColorRenderElement::from_buffer(
                &blue_buf,
                Point::from((12, 12)),
                Scale::from(1.0),
                1.0,
                Kind::Unspecified,
            ),
        ];

        // Clear color is green [0, 255, 0, 255].
        let clear = Color32F::new(0.0, 1.0, 0.0, 1.0);
        let mut path = std::env::temp_dir();
        path.push(format!("wili-comp-pixman-shot-{}.png", std::process::id()));

        let results = capture_output_to_paths(&mut renderer, &output, &elements, clear, std::slice::from_ref(&path));
        assert_eq!(results.len(), 1);
        assert!(results[0].1.is_ok(), "capture failed: {:?}", results[0].1);

        let bytes = std::fs::read(&path).expect("read PNG");
        let _ = std::fs::remove_file(&path);
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .expect("decode PNG")
            .to_rgba8();

        assert_eq!(decoded.dimensions(), (16, 16));
        // Top-left red square: verifies R/B channel order and top-to-bottom orientation.
        assert_eq!(decoded.get_pixel(1, 1).0, [255, 0, 0, 255]);
        // Bottom-right blue square: verifies B channel and bottom orientation.
        assert_eq!(decoded.get_pixel(14, 14).0, [0, 0, 255, 255]);
        // Uncovered top-right corner: verifies clear color (green).
        assert_eq!(decoded.get_pixel(14, 1).0, [0, 255, 0, 255]);
    }
}
