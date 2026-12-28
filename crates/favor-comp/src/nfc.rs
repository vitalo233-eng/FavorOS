//! NFC on the desktop: the service hears when a person is at the unlocked screen, and a tag no
//! window waits for opens the window that shows it. Nothing on a tag is followed by itself.

use std::sync::mpsc;
use std::time::Duration;

use favor_nfcore::{News, Say, State};
use smithay::reexports::calloop::channel;
use tracing::warn;

use crate::state::{Backend, FavorState};

#[derive(Debug)]
enum Told {
    State(Option<State>),
    Tag,
}

#[derive(Debug, Default)]
pub struct Nfc {
    watched: bool,
    say: Option<mpsc::Sender<bool>>,
}

/// Holds the connection; words of the desktop go out from a thread of their own.
fn follow(tell: &channel::Sender<Told>, words: mpsc::Receiver<bool>) {
    let speaker = std::sync::Arc::new(std::sync::Mutex::new((None::<favor_nfcore::Speaker>, false)));
    let out = speaker.clone();
    let _ = std::thread::Builder::new().name("favor-nfc-say".into()).spawn(move || {
        for yes in words {
            let Ok(mut s) = out.lock() else { return };
            s.1 = yes;
            if let Some(to) = s.0.as_mut() {
                let _ = to.say(&Say::Watched { yes });
            }
        }
    });
    let mut pause = Duration::from_secs(2);
    loop {
        if let Ok((mut f, mut to)) = favor_nfcore::follow(true) {
            pause = Duration::from_secs(2);
            if let Ok(mut s) = speaker.lock() {
                let _ = to.say(&Say::Watched { yes: s.1 });
                s.0 = Some(to);
            }
            while let Some(news) = f.next() {
                let told = match news {
                    News::State(s) => Told::State(Some(s)),
                    News::Tag(_) => Told::Tag,
                    _ => continue,
                };
                if tell.send(told).is_err() {
                    return;
                }
            }
            if let Ok(mut s) = speaker.lock() {
                s.0 = None;
            }
            if tell.send(Told::State(None)).is_err() {
                return;
            }
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_secs(60));
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub(crate) fn follow_nfc(&mut self) {
        let (tell, hear) = channel::channel();
        let source = self.handle.insert_source(hear, |evt, _, state| {
            if let channel::Event::Msg(told) = evt {
                state.nfc_news(&told);
            }
        });
        if let Err(err) = source {
            return warn!("NFC: {err}");
        }
        let (say, words) = mpsc::channel();
        self.nfc.say = Some(say);
        if let Err(err) = std::thread::Builder::new().name("favor-nfc".into()).spawn(move || follow(&tell, words)) {
            warn!("NFC: {err}");
        }
        self.nfc_watched();
    }

    /// The screen was lit, put out, locked or unlocked.
    pub(crate) fn nfc_watched(&mut self) {
        let yes = !self.idle.is_screen_off() && !self.is_session_locked();
        if self.nfc.watched != yes {
            self.nfc.watched = yes;
            if let Some(say) = &self.nfc.say {
                let _ = say.send(yes);
            }
        }
    }

    fn nfc_news(&mut self, told: &Told) {
        match told {
            Told::State(s) => {
                let on = s.filter(|s| s.present).map(|s| s.on);
                if self.builtin_shell.show_radio(|st| st.nfc = on) {
                    self.mark_dirty();
                }
            }
            // The service says it only to a desktop with a person at it; it may have been locked since.
            Told::Tag if self.nfc.watched => self.spawn_shell_command(&["favor-nfc".to_string()]),
            Told::Tag => {}
        }
    }

    pub(crate) fn toggle_nfc(&mut self) {
        let Some(on) = self.builtin_shell.system_status().nfc else { return };
        let thread = std::thread::Builder::new().name("favor-nfc-set".into()).spawn(move || {
            if let Err(err) = favor_nfcore::set(!on) {
                warn!("NFC: {err:?}");
            }
        });
        if let Err(err) = thread {
            warn!("NFC: {err}");
        }
    }
}
