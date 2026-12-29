//! A pen that is not connected over Bluetooth: once it presses the screen the whole shell answers
//! (`pen_wave`), and a card says that the system looks for the pen and how to make it heard. Once it
//! is, it is connected by itself. There is no search without a pen in use.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use favor_shell::pen_card::{PenCardLayer, Stage};
use favor_sys::pen_link::{self, Look, Pen};
use smithay::reexports::calloop::channel;

use super::*;

/// The question goes away by itself.
const ASKS: Duration = Duration::from_secs(20);
/// The pen has so long to come nearer before its button is spoken of.
const COMES: Duration = Duration::from_secs(10);
/// Then time to read, to find the button and to hold it.
const SEARCHES: Duration = Duration::from_secs(60);
/// Without a card.
const GLANCES: Duration = Duration::from_secs(8);
/// The card is put together behind the wave.
const CARD_AFTER: Duration = Duration::from_millis(650);
/// Every pen, also one never heard.
const ANY: &str = "*";
const REJOICES: Duration = Duration::from_millis(4200);
const LOOK_AGAIN: Duration = Duration::from_secs(90);
/// It is connected, or Bluetooth is off: that may change at any time, and to ask costs little.
const ASK_AGAIN: Duration = Duration::from_secs(10);
/// Then it is a pen without Bluetooth.
const LOOKS: u32 = 3;

pub(super) struct PenCard {
    /// Not heard yet: `None`.
    pen: Option<Pen>,
    stage: Stage,
    since: Instant,
    made: Option<(PenCardLayer, LayerBacking)>,
}

/// When to look for a pen.
#[derive(Debug, Default)]
pub(super) struct PenLooks {
    not_before: Option<Instant>,
    vain: u32,
    busy: bool,
    /// Asked and declined.
    settled: bool,
    /// There is no pen of this device yet, as told when it came to the glass.
    wanted: bool,
    /// It pressed the glass before that was known.
    pressed: bool,
    /// The search was asked for in the settings.
    asked: bool,
    /// Ends the search that runs.
    stop: Arc<AtomicBool>,
}

impl PenLooks {
    fn due(&self, now: Instant) -> bool {
        !self.busy && !self.settled && self.vain < LOOKS && self.not_before.is_none_or(|t| now >= t)
    }
}

enum News {
    Wanted(bool),
    /// And the switch of the search it comes from.
    Looked(Look, Arc<AtomicBool>),
    Connected(Result<Option<u8>, String>),
}

/// "Not now" is remembered for this pen; Settings → Bluetooth connects it all the same.
fn declined_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(base.join("favoros/pens-declined"))
}

fn was_declined(mac: &str) -> bool {
    declined_file().and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|t| t.lines().any(|l| l == mac || l == ANY))
}

fn any_declined() -> bool {
    declined_file().is_some_and(|f| f.exists())
}

fn decline(mac: &str) {
    let Some(file) = declined_file().filter(|_| !was_declined(mac)) else { return };
    let mut all = std::fs::read_to_string(&file).unwrap_or_default();
    all.push_str(mac);
    all.push('\n');
    let _ = file.parent().map(std::fs::create_dir_all);
    if let Err(err) = std::fs::write(&file, all) {
        warn!("Pen: {err}");
    }
}

impl BuiltinShell {
    pub(super) fn pen_card_layer(&self) -> Option<&PenCardLayer> {
        self.pen_card.as_ref()?.made.as_ref().map(|m| &m.0)
    }

    /// The wave from the pen on `output`, `size` large.
    pub(crate) fn pen_wave_on(&self, output: &Output, size: Size<i32, Logical>) -> Option<(&Id, crate::pen_wave::Sample)> {
        if !self.theme_animations {
            return None;
        }
        let (w, h) = (f64::from(size.w), f64::from(size.h));
        let card = self.pen_card_layer().map_or(Point::from((w / 2.0, h * 0.75)), |l| {
            let r = l.window_rect();
            Point::from((f64::from(r.x + r.w / 2.0), f64::from(r.y + r.h * 0.4)))
        });
        Some((&self.pen_wave.id, self.pen_wave.sample(&output.name(), size, card, Instant::now())?))
    }

    pub(super) fn pen_card_moves(&self) -> bool {
        self.pen_card.as_ref().is_some_and(|c| c.made.as_ref().is_none_or(|(l, _)| l.is_leaving() || l.has_active_animations()))
    }

    pub(super) fn pen_card_needs_redraw(&self) -> bool {
        self.pen_card.as_ref().is_some_and(|c| c.made.as_ref().is_none_or(|(l, _)| l.needs_redraw()))
    }

    pub(super) fn prepare_pen_card<R: FavorRenderer>(&mut self, (w, h, scale): (u32, u32, f32), settings: &favor_config::Settings, renderer: &mut R) {
        let Some(card) = self.pen_card.as_mut() else { return };
        if card.made.as_ref().is_some_and(|(l, b)| l.is_gone() || !b.matches_gles_context(renderer.as_gles_renderer_mut())) {
            self.pen_card = None;
            return;
        }
        if card.made.is_none() {
            let name = card.pen.as_ref().map_or("", |p| p.name.as_str());
            let made = 'made: {
                if let Some(gles) = renderer.as_gles_renderer_mut() {
                    let ctx_id = gles.context_id();
                    let egl_ctx = gles.egl_context();
                    let r = PenCardLayer::new_gl(egl_ctx.display(), egl_ctx, (w, h, scale), settings, name, card.stage);
                    // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                    let _ = unsafe { egl_ctx.make_current() };
                    if let Ok(l) = r {
                        let rect = rectf_to_logical(l.window_rect());
                        break 'made Some((l, LayerBacking::new_gles(ctx_id, rect)));
                    }
                }
                PenCardLayer::new_software((w, h, scale), settings, name, card.stage).ok().map(|l| {
                    let backing = LayerBacking::new_software(l.physical_size(), rectf_to_logical(l.window_rect()));
                    (l, backing)
                })
            };
            let Some(made) = made else {
                warn!("Pen: the card could not be made");
                self.pen_looks.stop.store(true, Ordering::Relaxed);
                self.pen_card = None;
                return;
            };
            made.0.show();
            card.made = Some(made);
        }
        let Some((layer, backing)) = card.made.as_mut() else { return };
        let resized = layer.resize_output(w, h, scale);
        backing.set_logical_rect(rectf_to_logical(layer.window_rect()));
        render_layer_backing(layer, backing, renderer, resized, "PenCard");
    }

    pub fn render_pen_card_elements<R>(&self, output: &Output, primary_name: Option<&str>, renderer: &mut R) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let Some((_, backing)) = self.pen_card.as_ref().and_then(|c| c.made.as_ref()) else { return Vec::new() };
        if !self.is_panel_output(output, primary_name) {
            return Vec::new();
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        backing.render_element(renderer, scale, Point::from((0, 0))).into_iter().collect()
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// A pen came to the glass of this device: is there one to connect?
    pub(crate) fn pen_came(&mut self) {
        if !favor_config::board::has_bluetooth_pen() || !self.pen_may_ask() {
            return;
        }
        let looks = &mut self.builtin_shell.pen_looks;
        (looks.busy, looks.wanted, looks.pressed) = (true, false, false);
        self.pen_work(|| News::Wanted(pen_link::is_wanted()));
    }

    /// Its point is on the glass, at `loc`.
    pub(crate) fn pen_pressed_glass(&mut self, loc: Point<f64, Logical>) {
        let looks = &self.builtin_shell.pen_looks;
        if !looks.busy && !looks.wanted {
            return;
        }
        if let Some((name, at)) = self.touch_output().and_then(|o| Some((o.name(), loc - self.space.output_geometry(o)?.loc.to_f64()))) {
            self.builtin_shell.pen_wave.place(name, at);
        }
        if self.builtin_shell.pen_looks.wanted {
            self.pen_answers();
        } else {
            self.builtin_shell.pen_looks.pressed = true;
        }
    }

    /// Anywhere: over full-screen windows and on the lock screen too. Only a lock screen of another
    /// program keeps the whole screen to itself.
    fn pen_may_ask(&self) -> bool {
        self.builtin_shell.is_enabled() && !self.session_lock.is_locked() && self.builtin_shell.pen_card.is_none() && self.builtin_shell.pen_looks.due(Instant::now())
    }

    /// The wave runs and the search begins.
    fn pen_answers(&mut self) {
        self.builtin_shell.pen_looks.wanted = false;
        if !self.pen_may_ask() {
            return;
        }
        if was_declined(ANY) {
            self.builtin_shell.pen_looks.settled = true;
            return;
        }
        // Who has declined a pen is not greeted at every start: only another one is asked about.
        if any_declined() {
            self.pen_search(GLANCES, GLANCES);
            return;
        }
        self.builtin_shell.pen_looks.asked = false;
        self.pen_greets();
    }

    /// "Connect the pen" in the settings: the same from the start, whatever was said before.
    pub(crate) fn start_pen_card(&mut self) -> Result<(), &'static str> {
        if !favor_config::board::has_bluetooth_pen() {
            return Err("this device has no pen of its own");
        }
        if !self.builtin_shell.is_enabled() || self.is_session_locked() {
            return Err("not now");
        }
        if self.builtin_shell.pen_card.is_some() {
            return Ok(());
        }
        if let Some(file) = declined_file() {
            let _ = std::fs::remove_file(file);
        }
        let looks = &mut self.builtin_shell.pen_looks;
        looks.stop.store(true, Ordering::Relaxed);
        (looks.settled, looks.vain, looks.asked, looks.wanted, looks.pressed) = (false, 0, true, false, false);
        if let Some((name, size)) = self.touch_output().and_then(|o| Some((o.name(), self.space.output_geometry(o)?.size.to_f64()))) {
            self.builtin_shell.pen_wave.place(name, (size.w / 2.0, size.h / 2.0).into());
        }
        self.pen_greets();
        Ok(())
    }

    fn pen_greets(&mut self) {
        self.builtin_shell.pen_wave.run(Instant::now());
        self.feel(crate::feel::Feel::Go);
        self.pen_search(COMES + CARD_AFTER, COMES + SEARCHES);
        let stop = self.builtin_shell.pen_looks.stop.clone();
        let _ = self.handle.insert_source(Timer::from_duration(CARD_AFTER), move |_, _, state| {
            // It may be found, or the search over, by now.
            let looks = &state.builtin_shell.pen_looks;
            if looks.busy && Arc::ptr_eq(&stop, &looks.stop) && state.builtin_shell.pen_card.is_none() {
                state.show_pen_card(None, Stage::Coming);
            }
            TimeoutAction::Drop
        });
        self.mark_dirty();
    }

    /// `close`: how long only a pen right at this device counts.
    fn pen_search(&mut self, close: Duration, lasts: Duration) {
        let stop = Arc::new(AtomicBool::new(false));
        let looks = &mut self.builtin_shell.pen_looks;
        (looks.busy, looks.stop) = (true, stop.clone());
        info!("Pen: looking for it over Bluetooth");
        let asked = looks.asked;
        self.pen_work(move || {
            if asked {
                pen_link::turn_on();
            }
            News::Looked(pen_link::look(close, lasts, &stop), stop)
        });
    }

    fn pen_work(&mut self, work: impl FnOnce() -> News + Send + 'static) {
        let (tx, rx) = channel::channel::<News>();
        let heard = self.handle.insert_source(rx, |event, _, state| {
            if let channel::Event::Msg(news) = event {
                state.pen_news(news);
            }
        });
        if heard.is_err() {
            return;
        }
        if let Err(err) = std::thread::Builder::new().name("favor-pen".into()).spawn(move || drop(tx.send(work()))) {
            warn!("Pen: {err}");
        }
    }

    fn pen_news(&mut self, news: News) {
        match news {
            News::Wanted(wanted) => {
                let looks = &mut self.builtin_shell.pen_looks;
                (looks.busy, looks.wanted) = (false, wanted);
                if !wanted {
                    looks.not_before = Some(Instant::now() + ASK_AGAIN);
                } else if std::mem::take(&mut looks.pressed) {
                    self.pen_answers();
                }
            }
            News::Looked(look, stop) => {
                let looks = &mut self.builtin_shell.pen_looks;
                // Another search has begun since.
                if !Arc::ptr_eq(&stop, &looks.stop) {
                    return;
                }
                looks.busy = false;
                // Where the card can be sent away for good, the pen is answered whenever it comes.
                let quiet = any_declined();
                looks.not_before = Some(Instant::now() + if quiet { LOOK_AGAIN } else { ASK_AGAIN });
                // The card was sent away meanwhile.
                if looks.stop.load(Ordering::Relaxed) {
                    return;
                }
                match look {
                    Look::Found(pen) if was_declined(&pen.mac) => looks.settled = true,
                    Look::Found(pen) => self.pen_found(pen),
                    Look::Nothing => {
                        info!("Pen: not heard over Bluetooth");
                        looks.vain += u32::from(quiet);
                        self.pen_card_says(Stage::Missing);
                    }
                }
            }
            News::Connected(Ok(charge)) => {
                info!(?charge, "Pen connected");
                // Once it is unpaired it may be offered again.
                let looks = &mut self.builtin_shell.pen_looks;
                (looks.vain, looks.not_before) = (0, Some(Instant::now() + ASK_AGAIN));
                self.pen_card_says(Stage::Done(charge));
            }
            News::Connected(Err(err)) => {
                warn!("Pen: {err}");
                self.pen_card_says(Stage::Failed);
            }
        }
    }

    #[doc(hidden)]
    pub fn pen_card_for_tests(&mut self, name: &str, stage: Stage) {
        if self.builtin_shell.pen_card.is_none() {
            self.show_pen_card(Some(Pen { mac: String::new(), name: name.into(), sure: true }), stage);
        }
        self.pen_card_says(stage);
    }

    /// Connects it at once when the person has just been told how to; asks when several
    /// pens are heard: it may be the one of somebody else.
    fn pen_found(&mut self, pen: Pen) {
        info!(alone = pen.sure, "Pen found");
        let told = self.builtin_shell.pen_card.is_some() || !any_declined();
        let stage = if pen.sure && told { Stage::Pairing } else { Stage::Found };
        match self.builtin_shell.pen_card.as_mut() {
            Some(card) => {
                if let Some((l, _)) = card.made.as_ref() {
                    l.set_name(&pen.name);
                }
                card.pen = Some(pen.clone());
                self.pen_card_says(stage);
            }
            None => self.show_pen_card(Some(pen.clone()), stage),
        }
        if stage == Stage::Pairing {
            self.pen_work(move || News::Connected(pen_link::connect(&pen)));
        }
    }

    fn show_pen_card(&mut self, pen: Option<Pen>, stage: Stage) {
        self.builtin_shell.pen_wave.gather(Instant::now());
        self.builtin_shell.pen_card = Some(PenCard { pen, stage, since: Instant::now(), made: None });
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        let _ = self.handle.insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, state| {
            let Some(card) = state.builtin_shell.pen_card.as_ref() else { return TimeoutAction::Drop };
            let stays = match card.stage {
                Stage::Coming => {
                    let left = COMES.saturating_sub(card.since.elapsed());
                    if left.is_zero() {
                        state.pen_card_says(Stage::Searching);
                    }
                    return TimeoutAction::ToDuration(left.clamp(Duration::from_millis(50), Duration::from_millis(500)));
                }
                Stage::Searching | Stage::Pairing => return TimeoutAction::ToDuration(Duration::from_millis(500)),
                Stage::Done(_) => REJOICES,
                Stage::Found | Stage::Failed | Stage::Missing => ASKS,
            };
            if card.since.elapsed() >= stays {
                state.leave_pen_card();
            }
            TimeoutAction::ToDuration(Duration::from_millis(500))
        });
    }

    fn pen_card_says(&mut self, stage: Stage) {
        let Some(card) = self.builtin_shell.pen_card.as_mut() else { return };
        (card.stage, card.since) = (stage, Instant::now());
        if let Some((l, _)) = card.made.as_ref() {
            l.say(stage);
        }
        self.mark_dirty();
    }

    fn leave_pen_card(&mut self) {
        let Some(card) = self.builtin_shell.pen_card.as_ref() else { return };
        match card.made.as_ref() {
            Some((l, _)) if !l.is_leaving() => l.leave(),
            Some(_) => {}
            // Never drawn (the screen was off).
            None => self.builtin_shell.pen_card = None,
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    pub(super) fn drain_pen_card(&mut self) {
        let actions = self.builtin_shell.pen_card_layer().map(|l| l.take_actions()).unwrap_or_default();
        for what in actions {
            let Some(card) = self.builtin_shell.pen_card.as_ref().filter(|c| c.stage != Stage::Pairing) else { return };
            let (pen, stage) = (card.pen.clone(), card.stage);
            if what == "connect" {
                match pen.filter(|_| stage == Stage::Found) {
                    Some(pen) => {
                        self.pen_card_says(Stage::Pairing);
                        self.pen_work(move || News::Connected(pen_link::connect(&pen)));
                    }
                    // Once more from the start: it has left its pairing mode by now.
                    None if self.builtin_shell.pen_looks.busy => {}
                    None => {
                        self.pen_card_says(Stage::Coming);
                        self.pen_search(COMES, COMES + SEARCHES);
                    }
                }
            } else {
                self.builtin_shell.pen_looks.stop.store(true, Ordering::Relaxed);
                // Who opened it in the settings has only closed it.
                if !self.builtin_shell.pen_looks.asked {
                    decline(pen.as_ref().map_or(ANY, |p| p.mac.as_str()));
                    self.builtin_shell.pen_looks.settled = true;
                }
                self.leave_pen_card();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_looks_rarely_and_not_for_ever() {
        let now = Instant::now();
        let mut looks = PenLooks::default();
        assert!(looks.due(now));
        looks.not_before = Some(now + LOOK_AGAIN);
        assert!(!looks.due(now + Duration::from_secs(30)) && looks.due(now + LOOK_AGAIN));
        looks.vain = LOOKS;
        assert!(!looks.due(now + LOOK_AGAIN), "a pen without Bluetooth");
        looks.vain = 0;
        looks.settled = true;
        assert!(!looks.due(now + LOOK_AGAIN));
    }
}
