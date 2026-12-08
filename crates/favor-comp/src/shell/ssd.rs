use std::cell::{RefCell, RefMut};

use smithay::backend::renderer::element::Id;

pub use crate::decorations::{FavorHeaderBar, HEADER_BAR_HEIGHT};

use super::WindowElement;

pub struct WindowState {
    pub is_ssd: bool,
    pub workspace: u32,
    pub header_bar: FavorHeaderBar,
    pub shadow_id: Id,
}

impl WindowElement {
    pub fn decoration_state(&self) -> RefMut<'_, WindowState> {
        self.user_data().insert_if_missing(|| {
            RefCell::new(WindowState {
                is_ssd: false,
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
        self.decoration_state().is_ssd = ssd;
    }

    pub fn set_workspace(&self, workspace: u32) {
        self.decoration_state().workspace = workspace;
    }

    pub fn shadow_id(&self) -> Id {
        self.decoration_state().shadow_id.clone()
    }
}
