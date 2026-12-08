use smithay::{
    reexports::wayland_server::Client,
    wayland::security_context::{
        SecurityContext, SecurityContextHandler, SecurityContextListenerSource, SecurityContextState,
    },
};
use tracing::warn;

use crate::{
    state::{Backend, FavorState},
    ClientState,
};

/// Wayland protocol globals managed by `favor-comp` for sandbox policy decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolGlobal {
    // Privileged protocols (hidden from sandboxed clients with wp_security_context)
    WlrDataControl,
    WlrScreencopy,
    ExtImageCopyCapture,
    ExtOutputCaptureSource,
    ExtForeignToplevelCaptureSource,
    WlrForeignToplevelManagement,
    ExtForeignToplevelList,
    ExtSessionLock,
    WlrLayerShell,
    SecurityContext,
    InputMethod,
    VirtualKeyboard,

    // Unprivileged protocols (visible to all clients including Flatpak/sandboxed apps)
    Compositor,
    Shm,
    DataDevice,
    PrimarySelection,
    XdgShell,
    XdgDecoration,
    XdgActivation,
    XdgForeign,
    XdgDialog,
    XdgToplevelIcon,
    Viewporter,
    FractionalScale,
    SinglePixelBuffer,
    Presentation,
    ContentType,
    CursorShape,
    PointerConstraints,
    RelativePointer,
    PointerGestures,
    IdleNotify,
    IdleInhibit,
    TabletManager,
    TextInput,
    LinuxDmabuf,
    Output,
    Seat,
}

impl ProtocolGlobal {
    /// Wire interface name for diagnostics and tests.
    pub const fn interface_name(self) -> &'static str {
        match self {
            Self::WlrDataControl => "zwlr_data_control_manager_v1",
            Self::WlrScreencopy => "zwlr_screencopy_manager_v1",
            Self::ExtImageCopyCapture => "ext_image_copy_capture_manager_v1",
            Self::ExtOutputCaptureSource => "ext_output_image_capture_source_manager_v1",
            Self::ExtForeignToplevelCaptureSource => "ext_foreign_toplevel_image_capture_source_manager_v1",
            Self::WlrForeignToplevelManagement => "zwlr_foreign_toplevel_manager_v1",
            Self::ExtForeignToplevelList => "ext_foreign_toplevel_list_v1",
            Self::ExtSessionLock => "ext_session_lock_manager_v1",
            Self::WlrLayerShell => "zwlr_layer_shell_v1",
            Self::SecurityContext => "wp_security_context_manager_v1",
            Self::InputMethod => "zwp_input_method_manager_v2",
            Self::VirtualKeyboard => "zwp_virtual_keyboard_manager_v1",
            Self::Compositor => "wl_compositor",
            Self::Shm => "wl_shm",
            Self::DataDevice => "wl_data_device_manager",
            Self::PrimarySelection => "zwp_primary_selection_device_manager_v1",
            Self::XdgShell => "xdg_wm_base",
            Self::XdgDecoration => "zxdg_decoration_manager_v1",
            Self::XdgActivation => "xdg_activation_v1",
            Self::XdgForeign => "zxdg_exporter_v2",
            Self::XdgDialog => "xdg_wm_dialog_v1",
            Self::XdgToplevelIcon => "xdg_toplevel_icon_manager_v1",
            Self::Viewporter => "wp_viewporter",
            Self::FractionalScale => "wp_fractional_scale_manager_v1",
            Self::SinglePixelBuffer => "wp_single_pixel_buffer_manager_v1",
            Self::Presentation => "wp_presentation",
            Self::ContentType => "wp_content_type_manager_v1",
            Self::CursorShape => "wp_cursor_shape_manager_v1",
            Self::PointerConstraints => "zwp_pointer_constraints_v1",
            Self::RelativePointer => "zwp_relative_pointer_manager_v1",
            Self::PointerGestures => "zwp_pointer_gestures_v1",
            Self::IdleNotify => "ext_idle_notifier_v1",
            Self::IdleInhibit => "zwp_idle_inhibit_manager_v1",
            Self::TabletManager => "zwp_tablet_manager_v2",
            Self::TextInput => "zwp_text_input_manager_v3",
            Self::LinuxDmabuf => "zwp_linux_dmabuf_v1",
            Self::Output => "wl_output",
            Self::Seat => "wl_seat",
        }
    }

    /// Complete policy table: `(protocol, allowed_in_sandbox)`.
    pub const SANDBOX_POLICY_TABLE: &'static [(Self, bool)] = &[
        (Self::WlrDataControl, false),
        (Self::WlrScreencopy, false),
        (Self::ExtImageCopyCapture, false),
        (Self::ExtOutputCaptureSource, false),
        (Self::ExtForeignToplevelCaptureSource, false),
        (Self::WlrForeignToplevelManagement, false),
        (Self::ExtForeignToplevelList, false),
        (Self::ExtSessionLock, false),
        (Self::WlrLayerShell, false),
        (Self::SecurityContext, false),
        (Self::InputMethod, false),
        (Self::VirtualKeyboard, false),
        (Self::Compositor, true),
        (Self::Shm, true),
        (Self::DataDevice, true),
        (Self::PrimarySelection, true),
        (Self::XdgShell, true),
        (Self::XdgDecoration, true),
        (Self::XdgActivation, true),
        (Self::XdgForeign, true),
        (Self::XdgDialog, true),
        (Self::XdgToplevelIcon, true),
        (Self::Viewporter, true),
        (Self::FractionalScale, true),
        (Self::SinglePixelBuffer, true),
        (Self::Presentation, true),
        (Self::ContentType, true),
        (Self::CursorShape, true),
        (Self::PointerConstraints, true),
        (Self::RelativePointer, true),
        (Self::PointerGestures, true),
        (Self::IdleNotify, true),
        (Self::IdleInhibit, true),
        (Self::TabletManager, true),
        (Self::TextInput, true),
        (Self::LinuxDmabuf, true),
        (Self::Output, true),
        (Self::Seat, true),
    ];
}

/// Returns whether a sandboxed client (connected via `wp_security_context_v1`) may see `protocol`.
pub const fn allowed_in_sandbox(protocol: ProtocolGlobal) -> bool {
    !matches!(
        protocol,
        ProtocolGlobal::WlrDataControl
            | ProtocolGlobal::WlrScreencopy
            | ProtocolGlobal::ExtImageCopyCapture
            | ProtocolGlobal::ExtOutputCaptureSource
            | ProtocolGlobal::ExtForeignToplevelCaptureSource
            | ProtocolGlobal::WlrForeignToplevelManagement
            | ProtocolGlobal::ExtForeignToplevelList
            | ProtocolGlobal::ExtSessionLock
            | ProtocolGlobal::WlrLayerShell
            | ProtocolGlobal::SecurityContext
            | ProtocolGlobal::InputMethod
            | ProtocolGlobal::VirtualKeyboard
    )
}

/// Returns whether `client` is attached to a `wp_security_context_v1` sandbox.
pub fn is_sandboxed_client(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|state| state.security_context.is_some())
}

/// `GlobalDispatch::can_view` predicate for a specific protocol global.
pub fn can_view(client: &Client, protocol: ProtocolGlobal) -> bool {
    if allowed_in_sandbox(protocol) {
        true
    } else {
        !is_sandboxed_client(client)
    }
}

/// Convenience `can_view` filter for privileged globals denied to sandboxed clients.
pub fn can_view_privileged(client: &Client) -> bool {
    !is_sandboxed_client(client)
}

/// Filter specifically matching a `ProtocolGlobal` entry for Smithay constructors taking `Fn(&Client) -> bool`.
pub fn filter_for(protocol: ProtocolGlobal) -> impl Fn(&Client) -> bool + Send + Sync + 'static {
    move |client: &Client| can_view(client, protocol)
}

/// Register the `wp_security_context_manager_v1` global (hidden from already-sandboxed clients).
pub fn init_security_context<BackendData: Backend + 'static>(
    dh: &smithay::reexports::wayland_server::DisplayHandle,
) {
    SecurityContextState::new::<FavorState<BackendData>, _>(
        dh,
        filter_for(ProtocolGlobal::SecurityContext),
    );
}

impl<BackendData: Backend + 'static> SecurityContextHandler for FavorState<BackendData> {
    fn context_created(
        &mut self,
        source: SecurityContextListenerSource,
        security_context: SecurityContext,
    ) {
        if let Err(err) = self.handle.insert_source(source, move |client_stream, _, data| {
            let client_state = ClientState {
                security_context: Some(security_context.clone()),
                ..ClientState::default()
            };
            if let Err(err) = data
                .display_handle
                .insert_client(client_stream, std::sync::Arc::new(client_state))
            {
                warn!("Error adding sandboxed wayland client: {err}");
            }
        }) {
            warn!("Failed to insert security context listener source: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privileged_protocols_are_denied_in_sandbox() {
        let denied = [
            ProtocolGlobal::WlrDataControl,
            ProtocolGlobal::WlrScreencopy,
            ProtocolGlobal::ExtImageCopyCapture,
            ProtocolGlobal::ExtOutputCaptureSource,
            ProtocolGlobal::ExtForeignToplevelCaptureSource,
            ProtocolGlobal::WlrForeignToplevelManagement,
            ProtocolGlobal::ExtForeignToplevelList,
            ProtocolGlobal::ExtSessionLock,
            ProtocolGlobal::WlrLayerShell,
            ProtocolGlobal::SecurityContext,
            ProtocolGlobal::InputMethod,
            ProtocolGlobal::VirtualKeyboard,
        ];
        for proto in denied {
            assert!(
                !allowed_in_sandbox(proto),
                "privileged protocol {} must be denied to sandboxed clients",
                proto.interface_name()
            );
        }
    }

    #[test]
    fn regular_desktop_protocols_are_allowed_in_sandbox() {
        let allowed = [
            ProtocolGlobal::Compositor,
            ProtocolGlobal::Shm,
            ProtocolGlobal::DataDevice,
            ProtocolGlobal::PrimarySelection,
            ProtocolGlobal::XdgShell,
            ProtocolGlobal::XdgDecoration,
            ProtocolGlobal::XdgActivation,
            ProtocolGlobal::XdgForeign,
            ProtocolGlobal::XdgDialog,
            ProtocolGlobal::XdgToplevelIcon,
            ProtocolGlobal::Viewporter,
            ProtocolGlobal::FractionalScale,
            ProtocolGlobal::SinglePixelBuffer,
            ProtocolGlobal::Presentation,
            ProtocolGlobal::ContentType,
            ProtocolGlobal::CursorShape,
            ProtocolGlobal::PointerConstraints,
            ProtocolGlobal::RelativePointer,
            ProtocolGlobal::PointerGestures,
            ProtocolGlobal::IdleNotify,
            ProtocolGlobal::IdleInhibit,
            ProtocolGlobal::TabletManager,
            ProtocolGlobal::TextInput,
            ProtocolGlobal::LinuxDmabuf,
            ProtocolGlobal::Output,
            ProtocolGlobal::Seat,
        ];
        for proto in allowed {
            assert!(
                allowed_in_sandbox(proto),
                "standard protocol {} must be allowed in sandbox",
                proto.interface_name()
            );
        }
    }

    #[test]
    fn policy_table_matches_allowed_in_sandbox_fn() {
        for &(proto, expected) in ProtocolGlobal::SANDBOX_POLICY_TABLE {
            assert_eq!(
                allowed_in_sandbox(proto),
                expected,
                "policy table mismatch for {}",
                proto.interface_name()
            );
        }
    }
}
