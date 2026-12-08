//! FavorOS PDF viewer. poppler-utils do the PDF work (see `poppler.rs`); this app lays pages out,
//! renders the visible ones on worker threads at the current zoom, shows thumbnails and
//! highlights search matches.
//!
//! `favor-pdf [FILE]`

mod poppler;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

slint::include_modules!();

const GAP: f32 = 22.0;
/// Logical pixels per PDF point at 100 %.
const PX_PER_PT: f32 = 96.0 / 72.0;

enum Job {
    Page { doc: u64, page: usize, dpi: f32 },
    Thumb { doc: u64, page: usize },
    Words { doc: u64, page: usize },
}

#[derive(Default)]
struct State {
    doc: u64,
    path: Option<PathBuf>,
    info: poppler::DocInfo,
    zoom: f32,
    fit: bool,
    /// Rendered pages: page index → (dpi, image).
    images: HashMap<usize, (f32, slint::Image)>,
    pending: HashSet<(usize, u32)>,
    thumbs: HashMap<usize, slint::Image>,
    words: HashMap<usize, Vec<poppler::Word>>,
    words_pending: HashSet<usize>,
    query: String,
    /// (page index, box in points)
    hits: Vec<(usize, (f32, f32, f32, f32))>,
    hit_cur: usize,
    recent: Vec<PathBuf>,
    pk: (PathBuf, Vec<favor_ui::picker::Entry>),
}

/// Page rectangles (logical px) for `zoom`: centred column with gaps.
pub fn layout(pages: &[(f32, f32)], zoom: f32, view_w: f32) -> (Vec<(f32, f32, f32, f32)>, f32, f32) {
    let max_w = pages.iter().map(|p| p.0 * PX_PER_PT * zoom).fold(0.0, f32::max);
    let content_w = (max_w + 2.0 * GAP).max(view_w);
    let mut y = GAP;
    let rects = pages
        .iter()
        .map(|(w, h)| {
            let (pw, ph) = (w * PX_PER_PT * zoom, h * PX_PER_PT * zoom);
            let r = ((content_w - pw) / 2.0, y, pw, ph);
            y += ph + GAP;
            r
        })
        .collect();
    (rects, content_w, y)
}

/// Zoom that fits the widest page into `view_w`.
pub fn fit_zoom(pages: &[(f32, f32)], view_w: f32) -> f32 {
    let max_pt = pages.iter().map(|p| p.0).fold(0.0, f32::max).max(1.0);
    ((view_w - 2.0 * GAP - 16.0) / (max_pt * PX_PER_PT)).clamp(0.1, 6.0)
}

const ZOOMS: [f32; 14] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 2.0, 2.5, 3.0, 4.0];

fn recent_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/favor/pdf-recent"))
}

fn load_recent() -> Vec<PathBuf> {
    recent_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| t.lines().map(PathBuf::from).filter(|p| p.exists()).collect())
        .unwrap_or_default()
}

fn remember(p: &Path) {
    let mut r = load_recent();
    r.retain(|x| x != p);
    r.insert(0, p.to_path_buf());
    r.truncate(6);
    if let Some(f) = recent_path() {
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(f, r.iter().map(|p| format!("{}\n", p.display())).collect::<String>());
    }
}

struct App {
    ui: slint::Weak<PdfWindow>,
    st: Rc<RefCell<State>>,
    jobs: Arc<Mutex<mpsc::Sender<Job>>>,
}

impl App {
    fn ui(&self) -> Option<PdfWindow> {
        self.ui.upgrade()
    }

    fn scale(&self) -> f32 {
        self.ui().map(|u| u.window().scale_factor()).unwrap_or(1.0)
    }

    fn send(&self, j: Job) {
        if let Ok(tx) = self.jobs.lock() {
            let _ = tx.send(j);
        }
    }

    /// Rebuilds the page model (positions, images, highlights).
    fn refresh(&self) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        let (rects, cw, ch) = layout(&st.info.pages, st.zoom, ui.get_view_w());
        let z = st.zoom * PX_PER_PT;
        let pages: Vec<PdfPage> = rects
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let hits: Vec<Hit> = st
                    .hits
                    .iter()
                    .enumerate()
                    .filter(|(_, (p, _))| *p == i)
                    .map(|(k, (_, b))| Hit { x: b.0 * z, y: b.1 * z, w: (b.2 - b.0) * z, h: (b.3 - b.1) * z, current: k == st.hit_cur })
                    .collect();
                let img = st.images.get(&i);
                PdfPage {
                    image: img.map(|(_, im)| im.clone()).unwrap_or_default(),
                    rendered: img.is_some(),
                    x: r.0,
                    y: r.1,
                    w: r.2,
                    h: r.3,
                    hits: ModelRc::new(VecModel::from(hits)),
                }
            })
            .collect();
        ui.set_pages(ModelRc::new(VecModel::from(pages)));
        ui.set_content_w(cw);
        ui.set_content_h(ch);
        ui.set_zoom_text(format!("{:.0}%", st.zoom * 100.0).into());
    }

    fn refresh_thumbs(&self) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        let thumbs: Vec<Thumb> = st
            .info
            .pages
            .iter()
            .enumerate()
            .map(|(i, (w, h))| {
                let im = st.thumbs.get(&i);
                Thumb { image: im.cloned().unwrap_or_default(), rendered: im.is_some(), ratio: h / w.max(1.0) }
            })
            .collect();
        ui.set_thumbs(ModelRc::new(VecModel::from(thumbs)));
    }

    /// Requests renders for the pages in view (plus one on each side) and updates the page
    /// indicator.
    fn on_scroll(&self) {
        let Some(ui) = self.ui() else { return };
        let (top, h) = (-ui.get_scroll_y(), ui.get_view_h());
        let scale = self.scale();
        let jobs = {
            let mut st = self.st.borrow_mut();
            if st.info.pages.is_empty() {
                return;
            }
            let (rects, _, _) = layout(&st.info.pages, st.zoom, ui.get_view_w());
            let mid = top + h / 2.0;
            let cur = rects.iter().position(|r| r.1 + r.3 + GAP / 2.0 >= mid).unwrap_or(rects.len() - 1);
            ui.set_current_page(cur as i32 + 1);
            let dpi = 72.0 * st.zoom * PX_PER_PT * scale;
            let mut jobs = Vec::new();
            for (i, r) in rects.iter().enumerate() {
                let visible = r.1 + r.3 >= top - h * 0.5 && r.1 <= top + h * 1.5;
                if !visible {
                    continue;
                }
                let have = st.images.get(&i).map(|(d, _)| (*d - dpi).abs() < 1.0).unwrap_or(false);
                let key = (i, dpi.round() as u32);
                if !have && !st.pending.contains(&key) {
                    st.pending.insert(key);
                    jobs.push(Job::Page { doc: st.doc, page: i, dpi });
                }
            }
            // Free far-away pages (memory for long documents).
            let keep: Vec<usize> = rects
                .iter()
                .enumerate()
                .filter(|(_, r)| r.1 + r.3 >= top - h * 3.0 && r.1 <= top + h * 4.0)
                .map(|(i, _)| i)
                .collect();
            st.images.retain(|i, _| keep.contains(i));
            jobs
        };
        let had_jobs = !jobs.is_empty();
        for j in jobs {
            self.send(j);
        }
        if !had_jobs {
            // Still refresh to drop freed images from the model.
        }
    }

    fn set_zoom(&self, zoom: f32, fit: bool) {
        let Some(ui) = self.ui() else { return };
        // Keep the page at the centre of the view in place.
        let (top, h) = (-ui.get_scroll_y(), ui.get_view_h());
        let old_total = ui.get_content_h().max(1.0);
        let anchor = (top + h / 2.0) / old_total;
        {
            let mut st = self.st.borrow_mut();
            st.zoom = zoom.clamp(0.1, 6.0);
            st.fit = fit;
        }
        self.refresh();
        let new_total = ui.get_content_h();
        ui.set_scroll_y(-(anchor * new_total - h / 2.0).clamp(0.0, (new_total - h).max(0.0)));
        self.on_scroll();
    }

    fn goto_page(&self, page: i32) {
        let Some(ui) = self.ui() else { return };
        let st = self.st.borrow();
        if st.info.pages.is_empty() {
            return;
        }
        let i = (page.max(1) as usize - 1).min(st.info.pages.len() - 1);
        let (rects, _, total) = layout(&st.info.pages, st.zoom, ui.get_view_w());
        drop(st);
        let y = (rects[i].1 - GAP / 2.0).clamp(0.0, (total - ui.get_view_h()).max(0.0));
        ui.set_scroll_y(-y);
        self.on_scroll();
    }

    fn open(&self, path: PathBuf) {
        let Some(ui) = self.ui() else { return };
        ui.set_loading(true);
        ui.set_error(SharedString::new());
        match poppler::info(&path) {
            Ok(info) => {
                let title = if info.title.is_empty() {
                    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                } else {
                    info.title.clone()
                };
                {
                    let mut st = self.st.borrow_mut();
                    st.doc += 1;
                    st.info = info;
                    st.path = Some(path.clone());
                    st.images.clear();
                    st.pending.clear();
                    st.thumbs.clear();
                    st.words.clear();
                    st.words_pending.clear();
                    st.hits.clear();
                    st.query.clear();
                    st.zoom = fit_zoom(&st.info.pages, ui.get_view_w()).min(1.5);
                    st.fit = true;
                }
                remember(&path);
                ui.set_query(SharedString::new());
                ui.set_hits_text(SharedString::new());
                ui.set_doc_title(title.into());
                ui.set_page_count(self.st.borrow().info.pages.len() as i32);
                ui.set_loaded(true);
                ui.set_scroll_y(0.0);
                self.refresh();
                self.refresh_thumbs();
                self.on_scroll();
            }
            Err(e) => {
                ui.set_loaded(false);
                ui.set_error(format!("{}: {e}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).into());
            }
        }
        ui.set_loading(false);
    }

    /// Recomputes matches from the word boxes loaded so far and requests the rest.
    fn update_search(&self) {
        let Some(ui) = self.ui() else { return };
        let jobs = {
            let mut st = self.st.borrow_mut();
            let q = st.query.clone();
            let mut hits = Vec::new();
            if q.trim().chars().count() >= 2 {
                for p in 0..st.info.pages.len() {
                    if let Some(w) = st.words.get(&p) {
                        hits.extend(poppler::find(w, &q).into_iter().map(|b| (p, b)));
                    }
                }
            }
            st.hits = hits;
            st.hit_cur = st.hit_cur.min(st.hits.len().saturating_sub(1));
            let total = st.info.pages.len();
            let done = st.words.len();
            ui.set_hits_text(if q.trim().chars().count() < 2 {
                SharedString::new()
            } else if st.hits.is_empty() && done < total {
                "…".into()
            } else if st.hits.is_empty() {
                ui_none(&ui)
            } else {
                format!("{} / {}", st.hit_cur + 1, st.hits.len()).into()
            });
            let mut jobs = Vec::new();
            if q.trim().chars().count() >= 2 {
                for p in 0..total {
                    if !st.words.contains_key(&p) && st.words_pending.insert(p) {
                        jobs.push(Job::Words { doc: st.doc, page: p });
                    }
                }
            }
            jobs
        };
        for j in jobs {
            self.send(j);
        }
        self.refresh();
    }

    fn show_hit(&self) {
        let (page, b, zoom) = {
            let st = self.st.borrow();
            let Some((p, b)) = st.hits.get(st.hit_cur).copied() else { return };
            (p, b, st.zoom)
        };
        let Some(ui) = self.ui() else { return };
        let (rects, _, total) = layout(&self.st.borrow().info.pages, zoom, ui.get_view_w());
        let y = rects[page].1 + b.1 * zoom * PX_PER_PT - ui.get_view_h() / 3.0;
        ui.set_scroll_y(-y.clamp(0.0, (total - ui.get_view_h()).max(0.0)));
        self.refresh();
        self.on_scroll();
    }
}

fn ui_none(ui: &PdfWindow) -> SharedString {
    ui.get_t_no_matches()
}

fn to_image(w: u32, h: u32, rgba: Vec<u8>) -> SharedPixelBuffer<Rgba8Pixel> {
    let mut px = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    px.make_mut_bytes().copy_from_slice(&rgba[..(w * h * 4) as usize]);
    px
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn pk_show(ui: &PdfWindow, st: &mut State, dir: &Path) {
    let entries = favor_ui::picker::list(dir, &["pdf"]);
    let model: Vec<PickerEntry> = entries
        .iter()
        .map(|e| PickerEntry {
            name: e.name.as_str().into(),
            is_dir: e.is_dir,
            detail: if e.is_dir { SharedString::new() } else { favor_ui::picker::human(e.size).into() },
        })
        .collect();
    ui.set_pk_entries(ModelRc::new(VecModel::from(model)));
    ui.set_pk_current(dir.to_string_lossy().as_ref().into());
    ui.set_pk_can_up(dir.parent().is_some());
    ui.set_pk_selected(-1);
    st.pk = (dir.to_path_buf(), entries);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = PdfWindow::new()?;
    favor_ui::init_app("favor-pdf", &settings.locale.language);
    let theme = ui.global::<Theme>();
    theme.set_dark(settings.appearance.dark);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);

    let st = Rc::new(RefCell::new(State { zoom: 1.0, fit: true, recent: load_recent(), ..Default::default() }));
    let (tx, rx) = mpsc::channel::<Job>();
    let rx = Arc::new(Mutex::new(rx));
    let path_now: Arc<Mutex<Option<(u64, PathBuf)>>> = Arc::default();
    let app = Rc::new(App { ui: ui.as_weak(), st: st.clone(), jobs: Arc::new(Mutex::new(tx)) });

    // Workers: poppler subprocesses, results delivered to the UI thread.
    for _ in 0..3 {
        let (rx, weak, path_now) = (rx.clone(), ui.as_weak(), path_now.clone());
        std::thread::spawn(move || loop {
            let job = match rx.lock().map(|r| r.recv()) {
                Ok(Ok(j)) => j,
                _ => return,
            };
            let Some((cur_doc, path)) = path_now.lock().ok().and_then(|p| p.clone()) else { continue };
            match job {
                Job::Page { doc, page, dpi } if doc == cur_doc => {
                    let res = poppler::render(&path, page + 1, dpi).map(|(w, h, px)| to_image(w, h, px));
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        ui.invoke_page_ready(doc as i32, page as i32, dpi, res.map(slint::Image::from_rgba8).unwrap_or_default());
                    });
                }
                Job::Thumb { doc, page } if doc == cur_doc => {
                    if let Ok(info_w) = poppler::render(&path, page + 1, 36.0).map(|(w, h, px)| to_image(w, h, px)) {
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            ui.invoke_thumb_ready(doc as i32, page as i32, slint::Image::from_rgba8(info_w));
                        });
                    }
                }
                Job::Words { doc, page } if doc == cur_doc => {
                    let words = poppler::words(&path, page + 1).unwrap_or_default();
                    let packed: Vec<(String, f32, f32, f32, f32)> = words.into_iter().map(|w| (w.text, w.x0, w.y0, w.x1, w.y1)).collect();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        WORDS.with(|q| q.borrow_mut().push((doc, page, packed)));
                        ui.invoke_words_ready();
                    });
                }
                _ => {}
            }
        });
    }

    {
        let (app, path_now) = (app.clone(), path_now.clone());
        let opener = move |p: PathBuf| {
            app.open(p.clone());
            let doc = app.st.borrow().doc;
            if let Ok(mut pn) = path_now.lock() {
                *pn = Some((doc, p));
            }
            // Jobs queued by `open` were sent before the path was published: resend.
            app.st.borrow_mut().pending.clear();
            app.on_scroll();
            let n = app.st.borrow().info.pages.len();
            for page in 0..n.min(400) {
                app.send(Job::Thumb { doc, page });
            }
            if let Some(ui) = app.ui() {
                let names: Vec<SharedString> = load_recent().iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into()).collect();
                ui.set_recent(ModelRc::new(VecModel::from(names)));
            }
        };
        OPENER.with(|o| *o.borrow_mut() = Some(Box::new(opener)));
    }
    let open = |p: PathBuf| OPENER.with(|o| if let Some(f) = o.borrow().as_ref() { f(p) });

    {
        let app = app.clone();
        ui.on_page_ready(move |doc, page, dpi, img| {
            let mut st = app.st.borrow_mut();
            if doc as u64 != st.doc {
                return;
            }
            st.pending.remove(&(page as usize, dpi.round() as u32));
            st.images.insert(page as usize, (dpi, img));
            drop(st);
            app.refresh();
        });
    }
    {
        let app = app.clone();
        ui.on_thumb_ready(move |doc, page, img| {
            if doc as u64 != app.st.borrow().doc {
                return;
            }
            app.st.borrow_mut().thumbs.insert(page as usize, img);
            // Batch: refresh thumbnails every few pages to keep the UI light.
            let n = app.st.borrow().thumbs.len();
            if n % 6 == 0 || n == app.st.borrow().info.pages.len().min(400) {
                app.refresh_thumbs();
            }
        });
    }
    {
        let app = app.clone();
        ui.on_words_ready(move || {
            let items: Vec<_> = WORDS.with(|q| std::mem::take(&mut *q.borrow_mut()));
            {
                let mut st = app.st.borrow_mut();
                for (doc, page, packed) in items {
                    if doc != st.doc {
                        continue;
                    }
                    st.words_pending.remove(&page);
                    st.words.insert(page, packed.into_iter().map(|(text, x0, y0, x1, y1)| poppler::Word { text, x0, y0, x1, y1 }).collect());
                }
            }
            let first = app.st.borrow().hits.is_empty();
            app.update_search();
            if first && !app.st.borrow().hits.is_empty() {
                app.show_hit();
            }
        });
    }
    {
        let app = app.clone();
        ui.on_scrolled(move || app.on_scroll());
    }
    {
        let app = app.clone();
        ui.on_resized(move || {
            let (fit, pages) = { let s = app.st.borrow(); (s.fit, s.info.pages.clone()) };
            if pages.is_empty() {
                return;
            }
            if let Some(ui) = app.ui() {
                if fit {
                    app.set_zoom(fit_zoom(&pages, ui.get_view_w()), true);
                } else {
                    app.refresh();
                    app.on_scroll();
                }
            }
        });
    }
    {
        let app = app.clone();
        ui.on_zoom_in(move || {
            let z = app.st.borrow().zoom;
            let next = ZOOMS.iter().copied().find(|v| *v > z + 0.01).unwrap_or(6.0);
            app.set_zoom(next, false);
        });
    }
    {
        let app = app.clone();
        ui.on_zoom_out(move || {
            let z = app.st.borrow().zoom;
            let next = ZOOMS.iter().rev().copied().find(|v| *v < z - 0.01).unwrap_or(0.2);
            app.set_zoom(next, false);
        });
    }
    {
        let app = app.clone();
        ui.on_fit_width(move || {
            let pages = app.st.borrow().info.pages.clone();
            if let Some(ui) = app.ui() {
                app.set_zoom(fit_zoom(&pages, ui.get_view_w()), true);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_goto_page(move |p| app.goto_page(p));
    }
    {
        let app = app.clone();
        ui.on_search(move |q| {
            {
                let mut st = app.st.borrow_mut();
                st.query = q.to_string();
                st.hit_cur = 0;
            }
            app.update_search();
            if !app.st.borrow().hits.is_empty() {
                app.show_hit();
            }
        });
    }
    {
        let app = app.clone();
        ui.on_search_next(move |fwd| {
            {
                let mut st = app.st.borrow_mut();
                let n = st.hits.len();
                if n == 0 {
                    return;
                }
                st.hit_cur = if fwd { (st.hit_cur + 1) % n } else { (st.hit_cur + n - 1) % n };
            }
            app.update_search();
            app.show_hit();
        });
    }
    {
        let st = st.clone();
        ui.on_print(move || {
            if let Some(p) = st.borrow().path.clone() {
                // The system print dialog (CUPS); falls back to the Printers page.
                let _ = std::process::Command::new("favor-print").arg(&p).spawn().or_else(|_| {
                    std::process::Command::new("favor-settings").args(["--page", "printers"]).spawn()
                });
            }
        });
    }
    {
        let st = st.clone();
        ui.on_open_recent(move |i| {
            let p = st.borrow().recent.get(i as usize).cloned().or_else(|| load_recent().get(i as usize).cloned());
            if let Some(p) = p {
                open(p);
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_open_file(move || {
            let Some(ui) = weak.upgrade() else { return };
            let ic = ui.global::<Icons>();
            let places: Vec<PickerPlace> = favor_ui::picker::places(&home())
                .into_iter()
                .map(|(k, p)| {
                    let icon = match k {
                        "documents" => ic.get_documents(),
                        "downloads" => ic.get_downloads(),
                        "desktop" => ic.get_desktop_folder(),
                        "pictures" => ic.get_pictures(),
                        "music" => ic.get_music(),
                        "videos" => ic.get_videos(),
                        _ => ic.get_home(),
                    };
                    let title = if k == "home" { "~".to_string() } else { p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() };
                    PickerPlace { title: title.into(), path: p.to_string_lossy().as_ref().into(), icon }
                })
                .collect();
            ui.set_pk_places(ModelRc::new(VecModel::from(places)));
            let mut s = st.borrow_mut();
            let start = s.path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| {
                let d = home().join("Documents");
                if d.is_dir() { d } else { home() }
            });
            pk_show(&ui, &mut s, &start);
            ui.set_picking(true);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_pk_go(move |p| {
            if let Some(ui) = weak.upgrade() {
                pk_show(&ui, &mut st.borrow_mut(), Path::new(p.as_str()));
            }
        });
    }
    {
        let (weak, st) = (ui.as_weak(), st.clone());
        ui.on_pk_up(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            if let Some(p) = s.pk.0.parent().map(Path::to_path_buf) {
                pk_show(&ui, &mut s, &p);
            }
        });
    }
    let pick = {
        let (weak, st) = (ui.as_weak(), st.clone());
        move |i: i32| {
            let Some(ui) = weak.upgrade() else { return };
            let e = st.borrow().pk.1.get(i.max(0) as usize).cloned();
            let Some(e) = e else { return };
            if e.is_dir {
                pk_show(&ui, &mut st.borrow_mut(), &e.path);
            } else {
                ui.set_picking(false);
                open(e.path);
            }
        }
    };
    {
        let pick = pick.clone();
        ui.on_pk_open(move |i| pick(i));
    }
    {
        let weak = ui.as_weak();
        ui.on_pk_accept(move || {
            if let Some(ui) = weak.upgrade() {
                let i = ui.get_pk_selected();
                if i >= 0 {
                    pick(i);
                }
            }
        });
    }

    let names: Vec<SharedString> = st.borrow().recent.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into()).collect();
    ui.set_recent(ModelRc::new(VecModel::from(names)));
    if let Some(f) = std::env::args().skip(1).find(|a| !a.starts_with("--")).map(PathBuf::from) {
        // Open after the first layout so the view size is known.
        slint::Timer::single_shot(Duration::from_millis(30), move || open(f));
    }
    ui.run()?;
    Ok(())
}

type Opener = Box<dyn Fn(PathBuf)>;
type WordBatch = (u64, usize, Vec<(String, f32, f32, f32, f32)>);

thread_local! {
    static OPENER: RefCell<Option<Opener>> = RefCell::new(None);
    static WORDS: RefCell<Vec<WordBatch>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_and_fit() {
        let pages = vec![(595.0, 842.0), (842.0, 595.0)];
        let z = fit_zoom(&pages, 1000.0);
        let (rects, cw, ch) = layout(&pages, z, 1000.0);
        assert!(rects[1].2 <= 1000.0 - 2.0 * GAP);
        assert!((cw - 1000.0).abs() < 0.01);
        assert!((rects[0].0 + rects[0].2 / 2.0 - cw / 2.0).abs() < 0.01, "pages are centred");
        assert!((ch - (rects[1].1 + rects[1].3 + GAP)).abs() < 0.01);
        assert!(rects[1].1 > rects[0].1 + rects[0].3);
    }
}
