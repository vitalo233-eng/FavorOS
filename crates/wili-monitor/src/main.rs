//! WiLi Task Manager: processes (CPU %, memory, end task) and performance graphs
//! (CPU per core, memory, disk, network, GPU). Samples once per second while open.
//! `wili-monitor --screenshots <dir>` renders pages off-screen from live data.

mod stats;

use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};
use stats::{Sampler, Snapshot};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

slint::include_modules!();

const HISTORY: usize = 60;

#[derive(Default)]
struct State {
    sampler: Sampler,
    last: Snapshot,
    cpu: VecDeque<f32>,
    mem: VecDeque<f32>,
    disk: VecDeque<f32>,
    net: VecDeque<f32>,
    gpu: VecDeque<f32>,
    sort: i32,
    search: String,
    selected: Option<u32>,
}

fn push(q: &mut VecDeque<f32>, v: f32) {
    if q.len() == HISTORY {
        q.pop_front();
    }
    q.push_back(v);
}

/// History normalised to 0..1 of `max`.
pub fn normalised(values: &VecDeque<f32>, max: f32) -> Vec<f32> {
    values.iter().map(|v| (v / max.max(1e-6)).clamp(0.0, 1.0)).collect()
}

fn human(b: u64) -> String {
    let g = b as f64 / 1024f64.powi(3);
    if g >= 1.0 {
        format!("{g:.1} GB")
    } else {
        format!("{:.0} MB", b as f64 / 1024f64.powi(2))
    }
}

fn rate(b: u64) -> String {
    let k = b as f64 / 1024.0;
    if k >= 1024.0 {
        format!("{:.1} MB/s", k / 1024.0)
    } else {
        format!("{k:.0} KB/s")
    }
}

fn uptime(s: u64) -> String {
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn rgb(hex: u32) -> Color {
    Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn update(ui: &MonitorWindow, st: &mut State) {
    let s = st.sampler.sample();
    push(&mut st.cpu, s.cpu_total);
    push(&mut st.mem, if s.mem_total > 0 { s.mem_used as f32 / s.mem_total as f32 * 100.0 } else { 0.0 });
    push(&mut st.disk, (s.disk_read + s.disk_write) as f32);
    push(&mut st.net, (s.net_rx + s.net_tx) as f32);
    push(&mut st.gpu, s.gpu_busy.unwrap_or(0.0));
    st.last = s;
    render(ui, st);
}

fn render(ui: &MonitorWindow, st: &State) {
    let s = &st.last;
    // Processes
    let q = st.search.to_lowercase();
    let mut procs: Vec<&stats::Process> = s
        .processes
        .iter()
        .filter(|p| q.is_empty() || p.name.to_lowercase().contains(&q) || p.pid.to_string().starts_with(&q))
        .collect();
    match st.sort {
        0 => procs.sort_by_key(|p| p.name.to_lowercase()),
        1 => procs.sort_by_key(|p| p.pid),
        3 => procs.sort_by_key(|p| std::cmp::Reverse(p.rss)),
        _ => procs.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then_with(|| b.rss.cmp(&a.rss))),
    }
    let rows: Vec<ProcRow> = procs
        .iter()
        .map(|p| ProcRow {
            pid: p.pid as i32,
            name: p.name.as_str().into(),
            user: p.user.as_str().into(),
            cpu: p.cpu,
            cpu_text: format!("{:.1}%", p.cpu).into(),
            mem_text: human(p.rss).into(),
            threads: p.threads as i32,
            windows_app: p.windows_app,
            selected: Some(p.pid) == st.selected,
        })
        .collect();
    ui.set_process_count(rows.len() as i32);
    ui.set_processes(ModelRc::new(VecModel::from(rows)));
    ui.set_sort_column(st.sort);
    ui.set_selected_pid(st.selected.map(|p| p as i32).unwrap_or(-1));

    // Meters
    let disk_max = st.disk.iter().copied().fold(1.0f32, f32::max) * 1.2;
    let net_max = st.net.iter().copied().fold(1.0f32, f32::max) * 1.2;
    let mut meters = Vec::new();
    let mut meter = |title: SharedString, value: String, detail: String, hist: &VecDeque<f32>, max: f32, color: u32, pct: f32| {
        let values = ModelRc::new(VecModel::from(normalised(hist, max)));
        meters.push(Meter { title, value: value.into(), detail: detail.into(), values, color: rgb(color), percent: pct });
    };
    meter(ui.get_t_cpu(), format!("{:.0}%", s.cpu_total), format!("{} · {:.2} GHz", s.cpu_model, s.cpu_mhz / 1000.0), &st.cpu, 100.0, 0x38BDF8, s.cpu_total);
    let mem_pct = if s.mem_total > 0 { s.mem_used as f32 / s.mem_total as f32 * 100.0 } else { 0.0 };
    meter(ui.get_t_memory(), format!("{:.0}%", mem_pct), format!("{} / {}", human(s.mem_used), human(s.mem_total)), &st.mem, 100.0, 0xA78BFA, mem_pct);
    meter(ui.get_t_disk(), rate(s.disk_read + s.disk_write), format!("↓ {}  ↑ {}", rate(s.disk_read), rate(s.disk_write)), &st.disk, disk_max, 0x34D399, 0.0);
    meter(ui.get_t_network(), rate(s.net_rx + s.net_tx), format!("↓ {}  ↑ {}", rate(s.net_rx), rate(s.net_tx)), &st.net, net_max, 0xF59E0B, 0.0);
    if s.gpu_busy.is_some() || s.gpu_vram_total.is_some() {
        let detail = match (s.gpu_vram_used, s.gpu_vram_total) {
            (Some(u), Some(t)) => format!("{} · VRAM {} / {}", s.gpu_name, human(u), human(t)),
            _ => s.gpu_name.clone(),
        };
        meter(ui.get_t_gpu(), s.gpu_busy.map(|b| format!("{b:.0}%")).unwrap_or_else(|| "—".into()), detail, &st.gpu, 100.0, 0xF472B6, s.gpu_busy.unwrap_or(0.0));
    }
    ui.set_meters(ModelRc::new(VecModel::from(meters)));
    ui.set_cores(ModelRc::new(VecModel::from(s.cpu_cores.clone())));
    let mut facts = vec![
        (ui.get_t_uptime(), uptime(s.uptime)),
        (ui.get_t_processes(), s.processes.len().to_string()),
        (ui.get_t_threads(), s.processes.iter().map(|p| p.threads as u64).sum::<u64>().to_string()),
    ];
    if s.swap_total > 0 {
        facts.push((ui.get_t_swap(), format!("{} / {}", human(s.swap_used), human(s.swap_total))));
    }
    facts.push((ui.get_t_cache(), human(s.mem_cached)));
    let model: Vec<Fact> = facts.into_iter().map(|(k, v)| Fact { k, v: v.into() }).collect();
    ui.set_facts(ModelRc::new(VecModel::from(model)));
    ui.set_summary_cpu(format!("CPU {:.0}%", s.cpu_total).into());
    ui.set_summary_mem(format!("{} {} / {}", ui.get_t_memory(), human(s.mem_used), human(s.mem_total)).into());
}

fn wire(ui: &MonitorWindow, state: Rc<RefCell<State>>) {
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_sort(move |c| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.sort = c;
            render(&ui, &s);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_select(move |pid| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.selected = Some(pid as u32);
            render(&ui, &s);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_search_changed(move |t| {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.search = t.to_string();
            render(&ui, &s);
        });
    }
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        ui.on_end_task(move |force| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(pid) = st.borrow().selected else { return };
            match stats::end_process(pid, force) {
                Ok(()) => ui.set_error("".into()),
                Err(e) => ui.set_error(format!("{pid}: {e}").into()),
            }
        });
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    wili_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        return shots::render_all(std::path::Path::new(args.get(i + 1).map(String::as_str).unwrap_or(".")));
    }
    let root = wili_config::winos_root();
    let settings = wili_config::Settings::load(&root);
    let ui = MonitorWindow::new()?;
    wili_ui::init_app("wili-monitor", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    ui.set_accent_color(wili_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    let state = Rc::new(RefCell::new(State { sampler: Sampler::new(), sort: 2, ..Default::default() }));
    update(&ui, &mut state.borrow_mut());
    wire(&ui, state.clone());
    let timer = slint::Timer::default();
    {
        let (weak, st) = (ui.as_weak(), state.clone());
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
            if let Some(ui) = weak.upgrade() {
                update(&ui, &mut st.borrow_mut());
            }
        });
    }
    ui.run()?;
    Ok(())
}

mod shots {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    pub fn render_all(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
        std::fs::create_dir_all(dir)?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
        wili_ui::apply_language("ru");
        let ui = MonitorWindow::new()?;
        ui.global::<Theme>().set_animations(false);
        let state = Rc::new(RefCell::new(State { sampler: Sampler::new(), sort: 2, ..Default::default() }));
        // Collect a short history so the graphs have shape.
        for _ in 0..20 {
            update(&ui, &mut state.borrow_mut());
            let t = std::time::Instant::now();
            while t.elapsed() < std::time::Duration::from_millis(120) {
                std::hint::black_box((0..20000).sum::<u64>());
            }
        }
        wire(&ui, state.clone());
        let (w, h) = (1040u32, 700u32);
        window.set_size(slint::PhysicalSize::new(w, h));
        ui.show()?;
        for (name, page, meter) in [("processes", 0, 0), ("cpu", 1, 0), ("memory", 1, 1)] {
            ui.set_page(page);
            ui.set_meter(meter);
            slint::platform::update_timers_and_animations();
            let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buf, w as usize);
            });
            let mut img = image::RgbaImage::new(w, h);
            for (px, c) in img.pixels_mut().zip(buf.iter()) {
                *px = image::Rgba([c.red, c.green, c.blue, 255]);
            }
            img.save(dir.join(format!("monitor-{name}.png")))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_normalised() {
        let q: VecDeque<f32> = [0.0, 50.0, 150.0].into_iter().collect();
        assert_eq!(normalised(&q, 100.0), vec![0.0, 0.5, 1.0]);
    }
}
