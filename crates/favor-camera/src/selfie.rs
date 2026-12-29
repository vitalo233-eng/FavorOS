//! The small picture of the front camera over a screen recording. The desktop holds it above
//! everything, moves it and gives it its shape.

use std::cell::RefCell;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use favor_camera::camera::{self, Side};
use favor_camera::gl::Shared;
use favor_camera::session::{News, Order, Picture, Session, Settings};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};

use crate::desk::Desk;
use crate::window::{SelfieWindow, Theme};

struct App {
    ui: slint::Weak<SelfieWindow>,
    session: Option<Session>,
    news: Receiver<News>,
    desk: Option<Desk>,
    set: Settings,
    shown: Option<u32>,
    /// Textures shown before, with the frames drawn since.
    old: Vec<(u32, u32)>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with(f: impl FnOnce(&mut App)) {
    APP.with(|a| {
        if let Ok(mut a) = a.try_borrow_mut() {
            if let Some(a) = a.as_mut() {
                f(a);
            }
        }
    });
}

impl App {
    fn send(&self, o: Order) {
        if let Some(s) = &self.session {
            s.send(o);
        }
    }

    /// The camera that looks at the person; the only one of a computer looks there too.
    fn open(&self) {
        std::thread::spawn(|| {
            let mut all = camera::all();
            all.sort_by_key(|c| match c.side {
                Side::Front => 0,
                Side::Outside => 1,
                Side::Back => 2,
            });
            let _ = slint::invoke_from_event_loop(move || {
                with(|a| match all.into_iter().next() {
                    Some(cam) => {
                        a.send(Order::Size(480, 480));
                        a.send(Order::Set(Box::new(a.set.clone())));
                        a.send(Order::Open(Box::new(cam)));
                    }
                    None => again(),
                })
            });
        });
    }

    fn hear(&mut self, n: News) {
        let Some(ui) = self.ui.upgrade() else { return };
        match n {
            News::Picture(p) => {
                ui.set_picture(match p {
                    Picture::Texture { id, w, h } => {
                        if let Some(o) = self.shown.replace(id.get()) {
                            self.old.push((o, 0));
                        }
                        // SAFETY: a texture of a context that shares with the window's; it is not
                        // drawn to until it is given back.
                        unsafe { slint::BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(id, (w, h).into()).build() }
                    }
                    Picture::Pixels { rgba, w, h } => Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h)),
                });
                ui.set_live(true);
            }
            News::Lost(why) => {
                eprintln!("camera: {why}");
                ui.set_live(false);
                again();
            }
            _ => {}
        }
    }

    /// Two frames later nothing draws from a texture any more.
    fn drawn(&mut self) {
        self.old.iter_mut().for_each(|o| o.1 += 1);
        let (done, old) = std::mem::take(&mut self.old).into_iter().partition(|o| o.1 >= 2);
        self.old = old;
        let done: Vec<(u32, u32)> = done;
        done.into_iter().for_each(|(id, _)| self.send(Order::Back(id)));
    }
}

/// Another program has it, or it is not connected.
fn again() {
    Timer::single_shot(Duration::from_secs(2), || with(|a| a.open()));
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = SelfieWindow::new()?;
    favor_ui::init_app("favor-selfie", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(true);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    let (tell, news) = channel();
    let set = Settings { aspect: 1.0, faces: false, codes: false, ..Default::default() };
    APP.set(Some(App { ui: ui.as_weak(), session: None, news, desk: None, set, shown: None, old: Vec::new() }));
    let start = move |shared: Option<Shared>| {
        let tell = tell.clone();
        with(|a| {
            a.session = Some(Session::start(shared, move |n| {
                if tell.send(n).is_ok() {
                    let _ = slint::invoke_from_event_loop(|| {
                        with(|a| {
                            while let Ok(n) = a.news.try_recv() {
                                a.hear(n);
                            }
                        })
                    });
                }
            }));
            a.open();
        });
    };
    let by_card = start.clone();
    let told = ui.window().set_rendering_notifier(move |state, _| match state {
        slint::RenderingState::RenderingSetup => by_card(Shared::current()),
        slint::RenderingState::AfterRendering => with(|a| a.drawn()),
        slint::RenderingState::RenderingTeardown => with(|a| a.session = None),
        _ => {}
    });
    if told.is_err() {
        start(None);
    }
    let turn = Timer::default();
    let weak = ui.as_weak();
    turn.start(TimerMode::Repeated, Duration::from_millis(250), move || {
        let Some(ui) = weak.upgrade() else { return };
        with(|a| {
            if a.desk.is_none() {
                a.desk = crate::window::desk(&ui);
            }
            let screen = a.desk.as_mut().map_or(0, |d| d.turn());
            if a.set.screen != screen {
                a.set.screen = screen;
                a.send(Order::Set(Box::new(a.set.clone())));
            }
        });
    });
    ui.run()?;
    APP.set(None);
    Ok(())
}
