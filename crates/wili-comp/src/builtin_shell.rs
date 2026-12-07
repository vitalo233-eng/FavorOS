//! Built-in Slint desktop shell embedded in `wili-comp` (currently hosts the `TopBar` layer).

use std::time::Duration;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Element, Id, Kind, RenderElement, UnderlyingStorage,
            },
            gles::{ffi, GlesTexture},
            utils::{CommitCounter, DamageBag, DamageSet, DamageSnapshot, OpaqueRegions},
            ContextId, Renderer, Texture,
        },
    },
    output::Output,
    reexports::calloop::{
        timer::{TimeoutAction, Timer},
        RegistrationToken,
    },
    utils::{Buffer as BufferCoord, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};
use tracing::{info, warn};
use wili_shell::{
    platform::{duration_until_next_timer_update, take_any_redraw, update_timers_and_animations},
    topbar::{TopBarAction, TopBarLayer, TOP_BAR_HEIGHT},
};

use crate::{
    render::{OutputRenderElements, WiliRenderer},
    shell::WindowRenderElement,
    state::{Backend, WiliState},
};

/// Logical height of the built-in top panel in pixels.
pub const BUILTIN_TOP_BAR_HEIGHT: i32 = TOP_BAR_HEIGHT as i32;

/// Identifies a built-in Slint shell layer for pointer/keyboard focus routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellLayerId {
    TopBar,
}

/// GPU texture render element for a FemtoVG-rendered Slint layer.
///
/// Works with both `GlesRenderer` (winit) and `MultiRenderer` (udev/DRM) via `WiliRenderer`.
#[derive(Debug, Clone)]
pub struct ShellGlesTextureElement {
    id: Id,
    texture: GlesTexture,
    area: Rectangle<i32, Logical>,
    snapshot: DamageSnapshot<i32, BufferCoord>,
    transform: Transform,
}

impl ShellGlesTextureElement {
    pub fn new(
        id: Id,
        texture: GlesTexture,
        area: Rectangle<i32, Logical>,
        snapshot: DamageSnapshot<i32, BufferCoord>,
    ) -> Self {
        Self {
            id,
            texture,
            area,
            snapshot,
            // OpenGL FBO rows are bottom-up; Flipped180 flips vertically to top-down.
            transform: Transform::Flipped180,
        }
    }
}

impl Element for ShellGlesTextureElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.snapshot.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn transform(&self) -> Transform {
        self.transform
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area.to_physical_precise_round(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        let Some(buf_damage) = self.snapshot.damage_since(commit) else {
            return DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)]);
        };
        if buf_damage.is_empty() {
            return DamageSet::default();
        }
        DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // The top panel is translucent frosted glass; always blend over content underneath.
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        1.0
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: WiliRenderer> RenderElement<R> for ShellGlesTextureElement {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        let Some(gles_frame) = R::frame_as_gles_mut(frame) else {
            return Ok(());
        };
        gles_frame
            .render_texture_from_to(
                &self.texture,
                src,
                dst,
                damage,
                opaque_regions,
                self.transform,
                1.0,
                None,
                &[],
            )
            .map_err(R::map_gles_error)
    }

    #[inline]
    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

enum TopBarBacking {
    Gles {
        id: Id,
        context_id: ContextId<GlesTexture>,
        texture: Option<GlesTexture>,
        tex_gen: u64,
        damage: DamageBag<i32, BufferCoord>,
        logical_size: Size<i32, Logical>,
    },
    Software {
        buffer: MemoryRenderBuffer,
        phys_size: Size<i32, Logical>,
        logical_size: Size<i32, Logical>,
    },
}

/// Built-in Slint shell controller embedded in `WiliState`.
pub struct BuiltinShell {
    enabled: bool,
    top_bar: Option<TopBarLayer>,
    backing: Option<TopBarBacking>,
    output_name: Option<String>,
    clock_timer: Option<RegistrationToken>,
    slint_timer: Option<RegistrationToken>,
}

impl std::fmt::Debug for BuiltinShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinShell")
            .field("enabled", &self.enabled)
            .field("initialized", &self.top_bar.is_some())
            .field("output_name", &self.output_name)
            .finish()
    }
}

/// Per-frame compositor snapshot passed into `BuiltinShell::prepare_render`.
pub struct ShellRenderParams<'a> {
    pub output: &'a Output,
    pub output_geo: Rectangle<i32, Logical>,
    pub primary_name: Option<&'a str>,
    pub settings: &'a wili_config::Settings,
    pub active_ws: u32,
    pub ws_count: u32,
    pub active_app: &'a str,
    pub layout_short: &'a str,
}

impl BuiltinShell {
    pub fn new_enabled() -> Self {
        Self {
            enabled: true,
            top_bar: None,
            backing: None,
            output_name: None,
            clock_timer: None,
            slint_timer: None,
        }
    }

    pub fn disabled() -> Self {
        Self {
            enabled: false,
            top_bar: None,
            backing: None,
            output_name: None,
            clock_timer: None,
            slint_timer: None,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn top_bar(&self) -> Option<&TopBarLayer> {
        self.top_bar.as_ref()
    }

    pub fn top_bar_mut(&mut self) -> Option<&mut TopBarLayer> {
        self.top_bar.as_mut()
    }

    pub fn has_active_animations(&self) -> bool {
        self.top_bar
            .as_ref()
            .is_some_and(TopBarLayer::has_active_animations)
    }

    pub fn needs_redraw(&self) -> bool {
        self.top_bar.as_ref().is_some_and(TopBarLayer::needs_redraw)
    }

    /// Returns `true` if `output` hosts the built-in top bar.
    pub fn is_panel_output(&self, output: &Output, primary_name: Option<&str>) -> bool {
        if !self.enabled {
            return false;
        }
        match primary_name {
            Some(name) => output.name() == name,
            None => self
                .output_name
                .as_deref()
                .map(|n| n == output.name())
                .unwrap_or(true),
        }
    }

    /// Prepares (and if dirty, renders) the `TopBar` layer BEFORE binding the compositor output
    /// framebuffer so EGL context switches never disturb an active `WinitGraphicsBackend::bind()`.
    pub fn prepare_render<R: WiliRenderer>(
        &mut self,
        params: &ShellRenderParams<'_>,
        renderer: &mut R,
    ) -> bool {
        let ShellRenderParams {
            output,
            output_geo,
            primary_name,
            settings,
            active_ws,
            ws_count,
            active_app,
            layout_short,
        } = *params;
        if !self.is_panel_output(output, primary_name) {
            return false;
        }
        let logical_w = output_geo.size.w.max(1) as u32;
        let scale = output.current_scale().fractional_scale() as f32;
        self.output_name = Some(output.name());

        // Lazily initialize the TopBar layer on first render (GPU on GLES, Software on Pixman).
        let mut just_created = false;
        let need_recreate_gles = match (&self.backing, renderer.as_gles_renderer_mut()) {
            (Some(TopBarBacking::Gles { context_id, .. }), Some(gles)) => {
                *context_id != gles.context_id()
            }
            _ => false,
        };
        if self.top_bar.is_none() || need_recreate_gles {
            self.top_bar = None;
            self.backing = None;
            if let Some(gles) = renderer.as_gles_renderer_mut() {
                let ctx_id = gles.context_id();
                let gl_res = {
                    let egl_ctx = gles.egl_context();
                    let egl_display = egl_ctx.display();
                    let res = TopBarLayer::new_gl(egl_display, egl_ctx, logical_w, scale);
                    // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                    let _ = unsafe { egl_ctx.make_current() };
                    res
                };
                match gl_res {
                    Ok(mut bar) => {
                        info!(
                            output = %output.name(),
                            width = logical_w,
                            scale,
                            "Initialized built-in Slint TopBar (FemtoVG GPU)"
                        );
                        bar.apply_settings(settings);
                        bar.update_wm_state(active_ws, ws_count, active_app, layout_short);
                        self.top_bar = Some(bar);
                        self.backing = Some(TopBarBacking::Gles {
                            id: Id::new(),
                            context_id: ctx_id,
                            texture: None,
                            tex_gen: 0,
                            damage: DamageBag::new(4),
                            logical_size: Size::from((logical_w as i32, BUILTIN_TOP_BAR_HEIGHT)),
                        });
                        just_created = true;
                    }
                    Err(err) => {
                        warn!("Failed to initialize GPU Slint TopBar ({err}), falling back to software renderer");
                    }
                }
            }

            if self.top_bar.is_none() {
                match TopBarLayer::new_software(logical_w, scale) {
                    Ok(mut bar) => {
                        info!(
                            output = %output.name(),
                            width = logical_w,
                            scale,
                            "Initialized built-in Slint TopBar (Software renderer)"
                        );
                        bar.apply_settings(settings);
                        bar.update_wm_state(active_ws, ws_count, active_app, layout_short);
                        let (pw, ph) = bar.physical_size();
                        let buf = MemoryRenderBuffer::new(
                            Fourcc::Abgr8888,
                            (pw as i32, ph as i32),
                            1,
                            Transform::Normal,
                            None,
                        );
                        self.top_bar = Some(bar);
                        self.backing = Some(TopBarBacking::Software {
                            buffer: buf,
                            phys_size: Size::from((pw as i32, ph as i32)),
                            logical_size: Size::from((logical_w as i32, BUILTIN_TOP_BAR_HEIGHT)),
                        });
                        just_created = true;
                    }
                    Err(err) => {
                        warn!("Failed to initialize software Slint TopBar: {err}");
                        return false;
                    }
                }
            }
        }

        let Some(bar) = self.top_bar.as_mut() else {
            return false;
        };

        let resized = bar.resize(logical_w, scale);
        bar.update_wm_state(active_ws, ws_count, active_app, layout_short);
        update_timers_and_animations();

        let logical_size = Size::from((logical_w as i32, BUILTIN_TOP_BAR_HEIGHT));
        match self.backing.as_mut() {
            Some(TopBarBacking::Gles {
                texture,
                tex_gen,
                damage,
                logical_size: stored_size,
                ..
            }) => {
                *stored_size = logical_size;
                if let Some(gles) = renderer.as_gles_renderer_mut() {
                    if resized || texture.is_none() {
                        bar.force_redraw();
                    }
                    let render_res = bar.render_gl_if_needed();
                    if render_res.as_ref().is_ok_and(|g| g.is_some()) || resized {
                        // SAFETY: restore Smithay's GLES context on the main thread after Slint render.
                        let _ = unsafe { gles.egl_context().make_current() };
                    }
                    match render_res {
                        Ok(Some(new_gen)) => {
                            if let Some(gl) = bar.gl_layer() {
                                let (pw, ph) = gl.size();
                                if texture.is_none() || *tex_gen != new_gen {
                                    let (raw_tex, (tw, th)) = gl.take_texture_ownership();
                                    // SAFETY: `raw_tex` was allocated in a shared EGL context and
                                    // `take_texture_ownership()` transfers deletion ownership to `GlesTexture`.
                                    let gles_tex = unsafe {
                                        GlesTexture::from_raw(
                                            gles,
                                            Some(ffi::RGBA),
                                            false,
                                            raw_tex,
                                            (tw as i32, th as i32).into(),
                                        )
                                    };
                                    *texture = Some(gles_tex);
                                    *tex_gen = new_gen;
                                }
                                damage.add([Rectangle::from_size((pw as i32, ph as i32).into())]);
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            warn!("Slint GPU TopBar render error: {err}");
                        }
                    }
                }
            }
            Some(TopBarBacking::Software {
                buffer,
                phys_size,
                logical_size: stored_size,
            }) => {
                *stored_size = logical_size;
                if resized {
                    bar.force_redraw();
                }
                if let Some(frame) = bar.render_software_if_needed() {
                    let new_phys = Size::from((frame.width as i32, frame.height as i32));
                    let size_changed = *phys_size != new_phys;
                    if size_changed {
                        *phys_size = new_phys;
                    }
                    let mut ctx = buffer.render();
                    if size_changed {
                        ctx.resize(Size::from((frame.width as i32, frame.height as i32)));
                    }
                    let _ = ctx.draw(|dst| {
                        let copy_len = dst.len().min(frame.rgba.len());
                        dst[..copy_len].copy_from_slice(&frame.rgba[..copy_len]);
                        let rects: Vec<Rectangle<i32, BufferCoord>> =
                            if size_changed || frame.damage.is_empty() {
                                vec![Rectangle::from_size((frame.width as i32, frame.height as i32).into())]
                            } else {
                                frame
                                    .damage
                                    .into_iter()
                                    .map(|(x, y, w, h)| Rectangle::new((x, y).into(), (w, h).into()))
                                    .collect()
                            };
                        Ok::<_, ()>(rects)
                    });
                }
            }
            None => {}
        }

        just_created
    }

    /// Produces the render element for the top bar on `output`, if present and rendered.
    pub fn render_element_for_output<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: WiliRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) {
            return None;
        }
        match self.backing.as_ref()? {
            TopBarBacking::Gles {
                id,
                texture: Some(texture),
                damage,
                logical_size,
                ..
            } => {
                let area = Rectangle::new(Point::from((0, 0)), *logical_size);
                let elem = ShellGlesTextureElement::new(
                    id.clone(),
                    texture.clone(),
                    area,
                    damage.snapshot(),
                );
                Some(OutputRenderElements::ShellTexture(elem))
            }
            TopBarBacking::Software {
                buffer,
                phys_size,
                logical_size,
            } => {
                let src = Rectangle::from_size(phys_size.to_f64());
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::from((0.0, 0.0)),
                    buffer,
                    Some(1.0),
                    Some(src),
                    Some(*logical_size),
                    Kind::Unspecified,
                ) {
                    Ok(elem) => Some(OutputRenderElements::Memory(elem)),
                    Err(err) => {
                        warn!("Failed to build software TopBar render element: {err}");
                        None
                    }
                }
            }
            _ => None,
        }
    }
}

impl<BackendData: Backend + 'static> WiliState<BackendData> {
    /// Returns the name of the primary output hosting the built-in shell, if any.
    pub fn shell_primary_output_name(&self) -> Option<String> {
        self.display_state
            .primary_name()
            .map(str::to_string)
            .or_else(|| self.space.outputs().next().map(Output::name))
    }

    /// Enables a software-rendered built-in `TopBar` in headless integration tests.
    pub fn enable_headless_shell(&mut self, logical_w: u32, scale: f32) -> Result<(), String> {
        let mut bar = TopBarLayer::new_software(logical_w, scale)?;
        bar.apply_settings(&self.wm.settings);
        let (pw, ph) = bar.physical_size();
        let buf = MemoryRenderBuffer::new(
            Fourcc::Abgr8888,
            (pw as i32, ph as i32),
            1,
            Transform::Normal,
            None,
        );
        self.builtin_shell.enabled = true;
        self.builtin_shell.top_bar = Some(bar);
        self.builtin_shell.backing = Some(TopBarBacking::Software {
            buffer: buf,
            phys_size: Size::from((pw as i32, ph as i32)),
            logical_size: Size::from((logical_w as i32, BUILTIN_TOP_BAR_HEIGHT)),
        });
        self.wm.top_panel_height = BUILTIN_TOP_BAR_HEIGHT;
        self.sync_shell_wm_state();
        self.schedule_shell_clock_timer();
        Ok(())
    }

    /// Returns `(ShellLayerId, top_left_global)` if `pos` hits a built-in shell layer on `output`.
    pub fn shell_layer_under(
        &self,
        output: &Output,
        output_geo: Rectangle<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<(ShellLayerId, Point<f64, Logical>)> {
        if !self.builtin_shell.is_enabled() {
            return None;
        }
        let primary = self.shell_primary_output_name();
        if !self.builtin_shell.is_panel_output(output, primary.as_deref()) {
            return None;
        }
        let local_x = pos.x - output_geo.loc.x as f64;
        let local_y = pos.y - output_geo.loc.y as f64;
        if local_x >= 0.0
            && local_x < output_geo.size.w as f64
            && local_y >= 0.0
            && local_y < BUILTIN_TOP_BAR_HEIGHT as f64
        {
            Some((ShellLayerId::TopBar, output_geo.loc.to_f64()))
        } else {
            None
        }
    }

    /// Computes active application display title for the top panel.
    pub fn shell_active_app_label(&self) -> String {
        self.wm
            .active_window()
            .map(|w| {
                let (app_id, title) = w.window.app_id_and_title();
                if !title.is_empty() {
                    title
                } else {
                    app_id
                }
            })
            .unwrap_or_default()
    }

    /// Synchronizes workspace, active window title, and keyboard layout into `ShellState`.
    pub fn sync_shell_wm_state(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let active_ws = self.wm.workspaces.active();
        let ws_count = self.wm.workspaces.count();
        let active_app = self.shell_active_app_label();
        let (_, layout_short) = self.current_layout_info();
        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            if bar.update_wm_state(active_ws, ws_count, &active_app, &layout_short) {
                self.mark_dirty();
            }
        }
    }

    /// Applies updated `wili_config::Settings` (theme, accent, language, panel options, clock).
    pub fn on_shell_settings_changed(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let settings = self.wm.settings.clone();
        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            bar.apply_settings(&settings);
        }
        self.schedule_shell_clock_timer();
        self.sync_shell_slint_timer();
        self.mark_dirty();
    }

    /// Schedules a single one-shot calloop timer for the next clock minute (or second).
    pub fn schedule_shell_clock_timer(&mut self) {
        if let Some(old) = self.builtin_shell.clock_timer.take() {
            self.handle.remove(old);
        }
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let delay = TopBarLayer::next_clock_tick_delay(self.wm.settings.panel.show_seconds);
        let timer = Timer::from_duration(delay);
        match self.handle.insert_source(timer, |_, _, state| {
            state.builtin_shell.clock_timer = None;
            state.on_shell_clock_tick();
            TimeoutAction::Drop
        }) {
            Ok(token) => self.builtin_shell.clock_timer = Some(token),
            Err(err) => warn!("Failed to arm shell clock timer: {err}"),
        }
    }

    fn on_shell_clock_tick(&mut self) {
        let settings = self.wm.settings.clone();
        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            if bar.update_clock(&settings) {
                self.mark_dirty();
            }
        }
        self.schedule_shell_clock_timer();
    }

    /// Arms or disarms the one-shot calloop timer matching Slint's `duration_until_next_timer_update`.
    pub fn sync_shell_slint_timer(&mut self) {
        if let Some(old) = self.builtin_shell.slint_timer.take() {
            self.handle.remove(old);
        }
        if !self.builtin_shell.is_enabled() {
            return;
        }
        if let Some(dur) = duration_until_next_timer_update() {
            let delay = dur.max(Duration::from_millis(1));
            let timer = Timer::from_duration(delay);
            match self.handle.insert_source(timer, |_, _, state| {
                state.builtin_shell.slint_timer = None;
                state.on_shell_slint_timer();
                TimeoutAction::Drop
            }) {
                Ok(token) => self.builtin_shell.slint_timer = Some(token),
                Err(err) => warn!("Failed to arm Slint timer wakeup: {err}"),
            }
        }
    }

    fn on_shell_slint_timer(&mut self) {
        update_timers_and_animations();
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Advances Slint timers/animations during the compositor frame tick.
    pub fn shell_tick_animations(&mut self) -> bool {
        if !self.builtin_shell.is_enabled() {
            return false;
        }
        update_timers_and_animations();
        self.drain_shell_actions();
        let active = self.builtin_shell.has_active_animations()
            || self.builtin_shell.needs_redraw()
            || take_any_redraw();
        self.sync_shell_slint_timer();
        active
    }

    /// Executes callbacks emitted by Slint shell layers (workspace switching, overview, etc.).
    pub fn drain_shell_actions(&mut self) {
        let actions = match self.builtin_shell.top_bar() {
            Some(bar) => bar.take_actions(),
            None => return,
        };
        for action in actions {
            match action {
                TopBarAction::Overview => {
                    self.show_window_preview = !self.show_window_preview;
                    self.sync_wallpaper_lock_target();
                    crate::ipc::broadcast_event(self, "overview");
                    self.mark_dirty();
                }
                TopBarAction::SwitchWorkspace(ws) => {
                    if let Err(err) = self.wm_switch_workspace(ws) {
                        warn!(workspace = ws, %err, "Failed to switch workspace from TopBar");
                    }
                }
                TopBarAction::ToggleCalendar => {
                    crate::ipc::broadcast_event(self, "toggle-calendar");
                }
                TopBarAction::ToggleControl => {
                    crate::ipc::broadcast_event(self, "toggle-control");
                }
            }
        }
    }

    /// Prepares and renders dirty Slint shell layers for `output` using `renderer`.
    pub fn prepare_shell_render<R: WiliRenderer>(&mut self, output: &Output, renderer: &mut R) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let Some(output_geo) = self.space.output_geometry(output) else {
            return;
        };
        let primary = self.shell_primary_output_name();
        let active_ws = self.wm.workspaces.active();
        let ws_count = self.wm.workspaces.count();
        let active_app = self.shell_active_app_label();
        let (_, layout_short) = self.current_layout_info();
        let params = ShellRenderParams {
            output,
            output_geo,
            primary_name: primary.as_deref(),
            settings: &self.wm.settings,
            active_ws,
            ws_count,
            active_app: &active_app,
            layout_short: &layout_short,
        };
        let just_created = self.builtin_shell.prepare_render(&params, renderer);
        if just_created {
            self.schedule_shell_clock_timer();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers pointer motion to a built-in shell layer.
    pub fn shell_pointer_motion(&mut self, layer: ShellLayerId, local: Point<f64, Logical>) {
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers pointer leave to a built-in shell layer.
    pub fn shell_pointer_leave(&mut self, layer: ShellLayerId) {
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_pointer_leave();
                }
            }
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers pointer button press/release to a built-in shell layer.
    pub fn shell_pointer_button(&mut self, layer: ShellLayerId, button: u32, pressed: bool) {
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_pointer_button(button, pressed);
                }
            }
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers pointer scroll delta to a built-in shell layer.
    pub fn shell_pointer_scroll(&mut self, layer: ShellLayerId, delta_x: f32, delta_y: f32) {
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_pointer_scroll(delta_x, delta_y);
                }
            }
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers XKB key press/release to a focused built-in shell layer.
    pub fn shell_key(&mut self, layer: ShellLayerId, keysym: u32, utf8: Option<&str>, pressed: bool) {
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_key(keysym, utf8, pressed);
                }
            }
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }
}
