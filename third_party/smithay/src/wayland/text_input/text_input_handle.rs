use std::mem;
use std::sync::{Arc, Mutex};

use tracing::debug;
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
    self, ChangeCause, ContentHint, ContentPurpose, ZwpTextInputV3,
};
use wayland_server::backend::{ClientId, ObjectId};
use wayland_server::{protocol::wl_surface::WlSurface, Dispatch, Resource};

use crate::input::SeatHandler;
use crate::utils::{Logical, Rectangle};
use crate::wayland::input_method::InputMethodHandle;

use super::TextInputManagerState;

#[derive(Default, Debug)]
pub(crate) struct TextInput {
    instances: Vec<Instance>,
    focus: Option<WlSurface>,
    active_text_input_id: Option<ObjectId>,
    // FavorOS: where the focused client's text cursor is, kept with or without an input method
    // (the layout indicator is shown above it).
    caret_enabled: bool,
    caret_enable_pending: Option<bool>,
    caret_pending: Option<Rectangle<i32, Logical>>,
    caret: Option<Rectangle<i32, Logical>>,
    // FavorOS: for the on-screen keyboard.
    caret_said: u32,
    field_kind: FieldKind,
    before_pending: Option<String>,
    before: Option<String>,
    field_instance: Option<ObjectId>,
}

/// FavorOS: what is typed into a text field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FieldKind {
    /// Sentences.
    #[default]
    Text,
    /// Names, addresses of sites and mail: no capitals of their own accord.
    Plain,
    /// Digits.
    Number,
    /// Nothing of it may be remembered.
    Password,
    /// Commands.
    Terminal,
}

/// FavorOS: the text field that has the keys, with or without an input method.
#[derive(Debug, Clone)]
pub struct TextField {
    /// The surface with keyboard focus.
    pub surface: WlSurface,
    /// Grows each time a client enables text input.
    pub enabled: u32,
    /// The text cursor in surface coordinates, when the client has told it.
    pub caret: Option<Rectangle<i32, Logical>>,
    /// What the client says is typed there.
    pub kind: FieldKind,
    /// The next letter begins a sentence, when the client tells what stands before the cursor.
    pub sentence: Option<bool>,
}

fn begins_sentence(before: &str) -> bool {
    let end = before.trim_end_matches([' ', '\u{a0}', '"', '«', '(', '“']);
    end.is_empty() || end.ends_with('\n') || (end.len() < before.len() && end.ends_with(['.', '!', '?', '…']))
}

impl TextInput {
    fn with_focused_client_all_text_inputs<F>(&mut self, mut f: F)
    where
        F: FnMut(&ZwpTextInputV3, &WlSurface, u32),
    {
        if let Some(surface) = self.focus.as_ref().filter(|surface| surface.is_alive()) {
            for text_input in self.instances.iter() {
                let instance_id = text_input.instance.id();
                if instance_id.same_client_as(&surface.id()) {
                    f(&text_input.instance, surface, text_input.serial);
                    break;
                }
            }
        };
    }

    fn with_active_text_input<F>(&mut self, mut f: F)
    where
        F: FnMut(&ZwpTextInputV3, &WlSurface, u32),
    {
        let active_id = match &self.active_text_input_id {
            Some(active_text_input_id) => active_text_input_id,
            None => return,
        };

        let surface = match self.focus.as_ref().filter(|surface| surface.is_alive()) {
            Some(surface) => surface,
            None => return,
        };

        let surface_id = surface.id();
        if let Some(text_input) = self
            .instances
            .iter()
            .filter(|instance| instance.instance.id().same_client_as(&surface_id))
            .find(|instance| &instance.instance.id() == active_id)
        {
            f(&text_input.instance, surface, text_input.serial);
        }
    }
}

/// Handle to text input instances
#[derive(Default, Debug, Clone)]
pub struct TextInputHandle {
    pub(crate) inner: Arc<Mutex<TextInput>>,
}

impl TextInputHandle {
    pub(super) fn add_instance(&self, instance: &ZwpTextInputV3) {
        let mut inner = self.inner.lock().unwrap();
        inner.instances.push(Instance {
            instance: instance.clone(),
            serial: 0,
            pending_state: Default::default(),
        });
    }

    fn increment_serial(&self, text_input: &ZwpTextInputV3) {
        if let Some(instance) = self
            .inner
            .lock()
            .unwrap()
            .instances
            .iter_mut()
            .find(|instance| instance.instance == *text_input)
        {
            instance.serial += 1
        }
    }

    /// Return the currently focused surface.
    pub fn focus(&self) -> Option<WlSurface> {
        self.inner.lock().unwrap().focus.clone()
    }

    /// Advance the focus for the client to `surface`.
    ///
    /// This doesn't send any 'enter' or 'leave' events.
    pub fn set_focus(&self, surface: Option<WlSurface>) {
        let mut inner = self.inner.lock().unwrap();
        if inner.focus != surface {
            inner.caret = None;
            inner.caret_pending = None;
            inner.caret_enable_pending = None;
            inner.caret_enabled = false;
        }
        inner.focus = surface;
    }

    /// The focused surface and the rectangle of its text cursor (surface coordinates), while the
    /// client has text input enabled and has told where the cursor is.
    pub fn caret(&self) -> Option<(WlSurface, Rectangle<i32, Logical>)> {
        let inner = self.inner.lock().unwrap();
        let surface = inner.focus.as_ref().filter(|s| s.is_alive())?.clone();
        inner.caret.map(|r| (surface, r))
    }

    /// The text field of the focused surface.
    pub fn field(&self) -> Option<TextField> {
        let inner = self.inner.lock().unwrap();
        let surface = inner.focus.as_ref().filter(|s| s.is_alive() && inner.caret_enabled)?.clone();
        Some(TextField { surface, enabled: inner.caret_said, caret: inner.caret, kind: inner.field_kind, sentence: inner.before.as_deref().map(begins_sentence) })
    }

    /// FavorOS: the end of what stands before the text cursor, when the client tells it.
    pub fn before(&self) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        inner.before.clone().filter(|_| inner.caret_enabled)
    }

    /// FavorOS: the client of `surface` tells about its text fields.
    pub fn is_told_by(&self, surface: &WlSurface) -> bool {
        self.inner.lock().unwrap().instances.iter().any(|i| i.instance.id().same_client_as(&surface.id()))
    }

    /// FavorOS: puts `text` into the text field that has the keys. False when there is none.
    pub fn commit_text(&self, text: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        if !inner.caret_enabled || !inner.focus.as_ref().is_some_and(|s| s.is_alive()) {
            return false;
        }
        let Some(field) = inner.instances.iter().find(|i| Some(i.instance.id()) == inner.field_instance) else {
            return false;
        };
        field.instance.commit_string(Some(text.to_string()));
        field.instance.done(field.serial);
        true
    }

    fn track_caret(&self, resource: &ZwpTextInputV3, request: &zwp_text_input_v3::Request) {
        let mut inner = self.inner.lock().unwrap();
        if !inner.focus.as_ref().is_some_and(|f| f.id().same_client_as(&resource.id())) {
            return;
        }
        match request {
            zwp_text_input_v3::Request::Enable => {
                inner.caret_enable_pending = Some(true);
                inner.field_kind = FieldKind::Text;
                inner.field_instance = Some(resource.id());
                inner.before_pending = None;
                inner.before = None;
            }
            zwp_text_input_v3::Request::SetContentType { hint, purpose } => {
                let secret = hint.into_result().is_ok_and(|h| h.intersects(ContentHint::HiddenText | ContentHint::SensitiveData));
                inner.field_kind = match purpose.into_result() {
                    Ok(ContentPurpose::Terminal) => FieldKind::Terminal,
                    Ok(ContentPurpose::Digits | ContentPurpose::Number | ContentPurpose::Phone) => FieldKind::Number,
                    Ok(ContentPurpose::Pin) => FieldKind::Number,
                    Ok(ContentPurpose::Password) => FieldKind::Password,
                    _ if secret => FieldKind::Password,
                    Ok(ContentPurpose::Url | ContentPurpose::Email | ContentPurpose::Name) => FieldKind::Plain,
                    _ => FieldKind::Text,
                };
            }
            zwp_text_input_v3::Request::SetSurroundingText { text, cursor, .. } => {
                let mut from = (*cursor).max(0) as usize;
                while !text.is_char_boundary(from) {
                    from = if from > text.len() { text.len() } else { from - 1 };
                }
                // The end of it says where a sentence begins and which word is being typed.
                let tail: Vec<char> = text[..from].chars().rev().take(64).collect();
                inner.before_pending = Some(tail.into_iter().rev().collect());
            }
            zwp_text_input_v3::Request::Disable => inner.caret_enable_pending = Some(false),
            zwp_text_input_v3::Request::SetCursorRectangle { x, y, width, height } => {
                inner.caret_pending = Some(Rectangle::new((*x, *y).into(), (*width, *height).into()));
            }
            zwp_text_input_v3::Request::Commit => {
                if let Some(enabled) = inner.caret_enable_pending.take() {
                    inner.caret_enabled = enabled;
                    inner.caret_said = inner.caret_said.wrapping_add(u32::from(enabled));
                    // `enable` starts from a clean state.
                    inner.caret = None;
                }
                if let Some(before) = inner.before_pending.take() {
                    inner.before = Some(before);
                }
                let rect = inner.caret_pending.take();
                if !inner.caret_enabled {
                    inner.caret = None;
                } else if let Some(rect) = rect {
                    // An empty rectangle at the origin is «not known».
                    inner.caret = (rect.size.w > 0 || rect.size.h > 0 || rect.loc.x != 0 || rect.loc.y != 0)
                        .then_some(rect);
                }
            }
            _ => {}
        }
    }

    /// Send `leave` on the text-input instance for the currently focused
    /// surface.
    pub fn leave(&self) {
        let mut inner = self.inner.lock().unwrap();
        // Leaving clears the active text input.
        inner.active_text_input_id = None;
        // NOTE: we implement it in a symmetrical way with `enter`.
        inner.with_focused_client_all_text_inputs(|text_input, focus, _| {
            text_input.leave(focus);
        });
    }

    /// Send `enter` on the text-input instance for the currently focused
    /// surface.
    pub fn enter(&self) {
        let mut inner = self.inner.lock().unwrap();
        // NOTE: protocol states that if we have multiple text inputs enabled, `enter` must
        // be send for each of them.
        inner.with_focused_client_all_text_inputs(|text_input, focus, _| {
            text_input.enter(focus);
        });
    }

    /// The `discard_state` is used when the input-method signaled that
    /// the state should be discarded and wrong serial sent.
    pub fn done(&self, discard_state: bool) {
        let mut inner = self.inner.lock().unwrap();
        inner.with_active_text_input(|text_input, _, serial| {
            if discard_state {
                debug!("discarding text-input state due to serial");
                // Discarding is done by sending non-matching serial.
                text_input.done(0);
            } else {
                text_input.done(serial);
            }
        });
    }

    /// Access the text-input instance for the currently focused surface.
    pub fn with_focused_text_input<F>(&self, mut f: F)
    where
        F: FnMut(&ZwpTextInputV3, &WlSurface),
    {
        let mut inner = self.inner.lock().unwrap();
        inner.with_focused_client_all_text_inputs(|ti, surface, _| {
            f(ti, surface);
        });
    }

    /// Access the active text-input instance for the currently focused surface.
    pub fn with_active_text_input<F>(&self, mut f: F)
    where
        F: FnMut(&ZwpTextInputV3, &WlSurface),
    {
        let mut inner = self.inner.lock().unwrap();
        inner.with_active_text_input(|ti, surface, _| {
            f(ti, surface);
        });
    }

    /// Call the callback with the serial of the active text_input or with the passed
    /// `default` one when empty.
    pub(crate) fn active_text_input_serial_or_default<F>(&self, default: u32, mut callback: F)
    where
        F: FnMut(u32),
    {
        let mut inner = self.inner.lock().unwrap();
        let mut should_default = true;
        inner.with_active_text_input(|_, _, serial| {
            should_default = false;
            callback(serial);
        });
        if should_default {
            callback(default)
        }
    }
}

/// User data of ZwpTextInputV3 object
#[derive(Debug)]
pub struct TextInputUserData {
    pub(super) handle: TextInputHandle,
    pub(crate) input_method_handle: InputMethodHandle,
}

impl<D> Dispatch<ZwpTextInputV3, TextInputUserData, D> for TextInputManagerState
where
    D: Dispatch<ZwpTextInputV3, TextInputUserData>,
    D: SeatHandler,
    D: 'static,
{
    fn request(
        state: &mut D,
        _client: &wayland_server::Client,
        resource: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        data: &TextInputUserData,
        _dhandle: &wayland_server::DisplayHandle,
        _data_init: &mut wayland_server::DataInit<'_, D>,
    ) {
        // Always increment serial to not desync with clients.
        if matches!(request, zwp_text_input_v3::Request::Commit) {
            data.handle.increment_serial(resource);
        }

        data.handle.track_caret(resource, &request);

        // Discard requsets without any active input method instance.
        if !data.input_method_handle.has_instance() {
            debug!("discarding text-input request without IME running");
            return;
        }

        let focus = match data.handle.focus() {
            Some(focus) if focus.id().same_client_as(&resource.id()) => focus,
            _ => {
                debug!("discarding text-input request for unfocused client");
                return;
            }
        };

        let mut guard = data.handle.inner.lock().unwrap();
        let pending_state = match guard.instances.iter_mut().find_map(|instance| {
            if instance.instance == *resource {
                Some(&mut instance.pending_state)
            } else {
                None
            }
        }) {
            Some(pending_state) => pending_state,
            None => {
                debug!("got request for untracked text-input");
                return;
            }
        };

        match request {
            zwp_text_input_v3::Request::Enable => {
                pending_state.enable = Some(true);
            }
            zwp_text_input_v3::Request::Disable => {
                pending_state.enable = Some(false);
            }
            zwp_text_input_v3::Request::SetSurroundingText { text, cursor, anchor } => {
                pending_state.surrounding_text = Some((text, cursor as u32, anchor as u32));
            }
            zwp_text_input_v3::Request::SetTextChangeCause { cause } => {
                pending_state.text_change_cause = Some(cause.into_result().unwrap());
            }
            zwp_text_input_v3::Request::SetContentType { hint, purpose } => {
                pending_state.content_type =
                    Some((hint.into_result().unwrap(), purpose.into_result().unwrap()));
            }
            zwp_text_input_v3::Request::SetCursorRectangle { x, y, width, height } => {
                pending_state.cursor_rectangle = Some(Rectangle::new((x, y).into(), (width, height).into()));
            }
            zwp_text_input_v3::Request::Commit => {
                let mut new_state = mem::take(pending_state);
                let _ = pending_state;
                let active_text_input_id = &mut guard.active_text_input_id;

                if active_text_input_id.is_some() && *active_text_input_id != Some(resource.id()) {
                    debug!("discarding text_input request since we already have an active one");
                    return;
                }

                match new_state.enable {
                    Some(true) => {
                        *active_text_input_id = Some(resource.id());
                        // Drop the guard before calling to other subsystem.
                        drop(guard);
                        data.input_method_handle.activate_input_method(state, &focus);
                    }
                    Some(false) => {
                        *active_text_input_id = None;
                        // Drop the guard before calling to other subsystem.
                        drop(guard);
                        data.input_method_handle.deactivate_input_method(state);
                        return;
                    }
                    None => {
                        if *active_text_input_id != Some(resource.id()) {
                            debug!("discarding text_input requests before enabling it");
                            return;
                        }

                        // Drop the guard before calling to other subsystems later on.
                        drop(guard);
                    }
                }

                if let Some((text, cursor, anchor)) = new_state.surrounding_text.take() {
                    data.input_method_handle.with_instance(move |input_method| {
                        input_method.object.surrounding_text(text, cursor, anchor)
                    });
                }

                if let Some(cause) = new_state.text_change_cause.take() {
                    data.input_method_handle.with_instance(move |input_method| {
                        input_method.object.text_change_cause(cause);
                    });
                }

                if let Some((hint, purpose)) = new_state.content_type.take() {
                    data.input_method_handle.with_instance(move |input_method| {
                        input_method.object.content_type(hint, purpose);
                    });
                }

                if let Some(rect) = new_state.cursor_rectangle.take() {
                    data.input_method_handle
                        .set_text_input_rectangle::<D>(state, rect);
                }

                data.input_method_handle.with_instance(|input_method| {
                    input_method.done();
                });
            }
            zwp_text_input_v3::Request::Destroy => {
                // Nothing to do
            }
            _ => unreachable!(),
        }
    }

    fn destroyed(state: &mut D, _client: ClientId, text_input: &ZwpTextInputV3, data: &TextInputUserData) {
        let destroyed_id = text_input.id();
        let deactivate_im = {
            let mut inner = data.handle.inner.lock().unwrap();
            inner.instances.retain(|inst| inst.instance.id() != destroyed_id);
            let destroyed_focused = inner
                .focus
                .as_ref()
                .map(|focus| focus.id().same_client_as(&destroyed_id))
                .unwrap_or(true);

            // Deactivate IM when we either lost focus entirely or destroyed text-input for the
            // currently focused client.
            destroyed_focused
                && !inner
                    .instances
                    .iter()
                    .any(|inst| inst.instance.id().same_client_as(&destroyed_id))
        };

        if deactivate_im {
            data.input_method_handle.deactivate_input_method(state);
        }
    }
}

#[derive(Debug)]
struct Instance {
    instance: ZwpTextInputV3,
    serial: u32,
    pending_state: TextInputState,
}

#[derive(Debug, Default)]
struct TextInputState {
    enable: Option<bool>,
    surrounding_text: Option<(String, u32, u32)>,
    content_type: Option<(ContentHint, ContentPurpose)>,
    cursor_rectangle: Option<Rectangle<i32, Logical>>,
    text_change_cause: Option<ChangeCause>,
}
