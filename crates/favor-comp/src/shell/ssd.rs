use std::cell::{RefCell, RefMut};

use smithay::backend::renderer::element::Id;

pub use crate::decorations::{FavorHeaderBar, HEADER_BAR_HEIGHT};

use super::WindowElement;

pub struct WindowState {
    pub is_ssd: bool,
    /// The window has our title bar when it is not in tablet mode.
    pub wants_ssd: bool,
    /// Tablet mode: no title bar.
    pub bare: bool,
    pub workspace: u32,
    pub header_bar: FavorHeaderBar,
    pub shadow_id: Id,
}

impl WindowElement {
    pub fn decoration_state(&self) -> RefMut<'_, WindowState> {
        self.user_data().insert_if_missing(|| {
            RefCell::new(WindowState {
                is_ssd: false,
                wants_ssd: false,
                bare: false,
                workspace: 1,
                header_bar: FavorHeaderBar::default(),
                shadow_id: Id::new(),
            })
        });

        self.user_data()
            .get::<RefCell<WindowState>>()
            .expect("WindowState was just inserted")
            .borrow_mut()
    }

    pub fn is_ssd(&self) -> bool {
        self.decoration_state().is_ssd
    }

    pub fn set_ssd(&self, ssd: bool) {
        let ssd = {
            let mut state = self.decoration_state();
            state.wants_ssd = ssd;
            state.is_ssd = ssd && !state.bare;
            state.is_ssd
        };
        if let Some(xs) = self.0.x11_surface().filter(|xs| !xs.is_override_redirect()) {
            let _ = xs.set_frame_extents(super::x11::frame_extents(ssd));
        }
    }

    pub fn wants_ssd(&self) -> bool {
        self.decoration_state().wants_ssd
    }

    /// Tablet mode takes the title bar away and gives it back.
    pub fn set_bare(&self, bare: bool) {
        self.decoration_state().bare = bare;
        self.set_ssd(self.wants_ssd());
    }

    pub fn set_workspace(&self, workspace: u32) {
        self.decoration_state().workspace = workspace;
    }

    pub fn shadow_id(&self) -> Id {
        self.decoration_state().shadow_id.clone()
    }
}
