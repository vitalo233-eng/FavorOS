//! Off-screen screenshot renderer for acceptance verification (`favor-files --screenshots <dir>`).
//! Renders dark & light screenshots of:
//! - 18a views: Icons, Grouped, List (tree + extra columns), Columns (Miller), Gallery, Search, Path input, Tags
//! - 18b operations: Quick Look, Properties panel, Conflict dialog, Operations progress popover,
//!   Batch Rename dialog, Context menu, and Drag & Drop with highlighted target + unmounted disk.

use crate::*;
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter};

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn build_demo_tree(root: &Path) {
    let _ = std::fs::remove_dir_all(root);
    let home = root.join("drive_c/Users/Alex");
    for d in [
        "Desktop",
        "Documents/Проекты/FavorOS Shell",
        "Documents/Отчёты 2026",
        "Documents/Фотографии",
        "Downloads",
        "Pictures",
        "Music",
        "Videos",
        "Templates",
    ] {
        let _ = std::fs::create_dir_all(home.join(d));
    }

    let _ = std::fs::write(home.join("Templates/Отчёт.md"), "# Новый отчёт\n\nДата:\n");
    let _ = std::fs::write(home.join("Templates/Заметка.txt"), "Заметка\n");

    let _ = std::fs::write(
        home.join("Documents/План FavorOS.md"),
        "# План FavorOS 2.0\n\n- Новый Проводник (Finder + Nautilus)\n- Виды: Значки, Список, Колонки, Галерея\n- Операции с отменой, быстрый просмотр, свойства\n- Пакетное переименование, архивы, диски\n",
    );
    let _ = std::fs::write(
        home.join("Documents/main.rs"),
        "// FavorOS Files entry point\nfn main() {\n    let app = FilesWindow::new();\n    println!(\"FavorOS ready\");\n}\n",
    );
    let _ = std::fs::write(
        home.join("Documents/notes.txt"),
        "Список задач на неделю:\n1. Проверить быстрый просмотр\n2. Протестировать пакетное переименование\n3. Собрать образ FavorOS\n",
    );
    let _ = std::fs::write(
        home.join("Documents/Проекты/FavorOS Shell/roadmap.md"),
        "# Roadmap FavorOS Shell\n- Wayland compositor\n- Dock & Overview\n- FavorOS Files\n",
    );
    let _ = std::fs::write(
        home.join("Documents/Отчёты 2026/Квартал_1.pdf"),
        b"%PDF-1.4 demo",
    );
    let _ = std::fs::write(
        home.join("Documents/Отчёты 2026/План_бюджета.xlsx"),
        vec![0u8; 42_000],
    );

    let sized_files: [(&str, u64); 7] = [
        ("Documents/Бюджет 2026.xlsx", 92_400),
        ("Documents/Договор.pdf", 1_480_000),
        ("Documents/Презентация.pptx", 3_250_000),
        ("Documents/фото_отпуск.zip", 48_000_000),
        ("Documents/Setup.exe", 7_300_000),
        ("Documents/ambient.flac", 31_400_000),
        ("Documents/clip.mp4", 120_000_000),
    ];
    for (rel, sz) in sized_files {
        if let Ok(f) = std::fs::File::create(home.join(rel)) {
            let _ = f.set_len(sz);
        }
    }

    // Two colorful real images for thumbnails, Gallery, Quick Look, and Conflict preview.
    let mut sunset = image::RgbImage::new(640, 420);
    for (x, y, px) in sunset.enumerate_pixels_mut() {
        let fx = x as f32 / 640.0;
        let fy = y as f32 / 420.0;
        let r = (35.0 + 200.0 * (1.0 - fy) + 20.0 * fx) as u8;
        let g = (55.0 + 110.0 * (1.0 - fy) + 45.0 * (1.0 - fx)) as u8;
        let b = (110.0 + 120.0 * fy) as u8;
        *px = image::Rgb([r, g, b]);
    }
    let _ = sunset.save(home.join("Documents/Закат на море.png"));

    let mut aurora = image::RgbImage::new(480, 320);
    for (x, y, px) in aurora.enumerate_pixels_mut() {
        let fx = x as f32 / 480.0;
        let fy = y as f32 / 320.0;
        let wave = ((fx * 8.0).sin() * 0.5 + 0.5) * (1.0 - fy);
        let r = (18.0 + 40.0 * wave) as u8;
        let g = (38.0 + 195.0 * wave) as u8;
        let b = (72.0 + 150.0 * (1.0 - fy * 0.5)) as u8;
        *px = image::Rgb([r, g, b]);
    }
    let _ = aurora.save(home.join("Documents/Фотографии/Северное сияние.png"));

    let _ = std::fs::write(home.join("Documents/Черновик.txt"), "old draft");
}

fn render_frame(
    window: &MinimalSoftwareWindow,
    w: u32,
    h: u32,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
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
    img.save(path)?;
    Ok(())
}

pub fn render_all(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone())))
        .map_err(|e| format!("{e}"))?;
    favor_ui::apply_language("ru");

    let ui = FilesWindow::new()?;
    ui.global::<Theme>().on_longest_word(|name| favor_ui::longest_word(&name));
    // `FAVOR_TOUCH=1`: as in tablet mode.
    if std::env::var_os("FAVOR_TOUCH").is_some() {
        ui.global::<Theme>().set_touch(true);
        ui.global::<Theme>().set_finger(1.0);
    }
    ui.global::<Theme>().set_animations(false);
    let root = std::env::temp_dir().join("favor-files-shots-demo");
    build_demo_tree(&root);
    let cfg = root.join("config");
    let net_data = root.join("net-data");
    let net_run = root.join("net-run");
    let xbel_file = root.join("recently-used.xbel");
    let tcache = root.join("thumbs");
    let mimeapps = root.join("mimeapps.list");
    let docs = root.join("drive_c/Users/Alex/Documents");
    let projects = docs.join("Проекты");

    let state = setup(
        &ui,
        LaunchConfig {
            root: root.clone(),
            user: "Alex".into(),
            lang: "ru".into(),
            config_dir: cfg,
            net_data_dir: net_data.clone(),
            net_runtime_dir: net_run,
            xbel_path: xbel_file.clone(),
            thumb_cache_dir: tcache,
            mimeapps_path: mimeapps,
            desktop_dirs: Vec::new(),
            start: Some(docs.clone()),
            sync_io: true,
        },
    );

    {
        let mut st = state.borrow_mut();
        st.store.add_bookmark("Проекты".into(), projects.clone());
        st.store.toggle_tag(&docs.join("План FavorOS.md"), "blue");
        st.store.toggle_tag(&docs.join("План FavorOS.md"), "green");
        st.store.toggle_tag(&docs.join("Договор.pdf"), "red");
        st.store.toggle_tag(&docs.join("Закат на море.png"), "purple");
        st.store.toggle_tag(&docs.join("Бюджет 2026.xlsx"), "orange");
        st.store.toggle_tag(&docs.join("main.rs"), "blue");

        let _ = fsops::to_trash(&st.sys, &docs.join("Черновик.txt"));
        let _ = xbel::record_recent(&xbel_file, &docs.join("План FavorOS.md"), "text/markdown");
        let _ = xbel::record_recent(&xbel_file, &docs.join("Закат на море.png"), "image/png");
        let _ = xbel::record_recent(&xbel_file, &docs.join("Договор.pdf"), "application/pdf");

        st.extra_demo_disks.push(disks::DiskItem {
            id: "/dev/sdb1".into(),
            label: "USB Flash".into(),
            device: Some(PathBuf::from("/dev/sdb1")),
            parent_device: Some(PathBuf::from("/dev/sdb")),
            mount_point: Some(root.join("drive_c/Users/Alex/Downloads")),
            fs_type: "exfat".into(),
            total: 32_000_000_000,
            free: 11_400_000_000,
            removable: true,
            is_system: false,
        });
        st.extra_demo_disks.push(disks::DiskItem {
            id: "/dev/sdc1".into(),
            label: "Backup SSD".into(),
            device: Some(PathBuf::from("/dev/sdc1")),
            parent_device: Some(PathBuf::from("/dev/sdc")),
            mount_point: None,
            fs_type: "ext4".into(),
            total: 512_000_000_000,
            free: 0,
            removable: true,
            is_system: false,
        });

        // Demo network mounts & recent servers (screenshot mode only).
        st.extra_demo_net_mounted.push(sys_net::Mounted {
            address: "sftp://alex@dev.favoros.local/srv/builds".into(),
            mount_point: root.join("net-run/favor-net/sftp-alex@dev.favoros.local"),
            title: "alex@dev.favoros.local".into(),
        });
        st.extra_demo_net_mounted.push(sys_net::Mounted {
            address: "smb://nas.local/Media".into(),
            mount_point: root.join("net-run/favor-net/smb-nas.local-Media"),
            title: "Media on nas.local".into(),
        });
        st.net_recent = vec![
            "sftp://alex@dev.favoros.local/srv/builds".into(),
            "smb://nas.local/Media".into(),
            "davs://alex@cloud.example.com/remote.php/dav/files/alex".into(),
            "ftp://ftp.mirror.example.org/pub/releases".into(),
        ];
        st.net_passwords.apply(
            "sftp://alex@dev.favoros.local/srv/builds",
            "alex",
            "",
            false,
            Some("demo"),
            None,
            netplaces::RememberMode::Session,
        );
        st.net_passwords.apply(
            "davs://alex@cloud.example.com/remote.php/dav/files/alex",
            "alex",
            "",
            false,
            Some("demo"),
            None,
            netplaces::RememberMode::Session,
        );
    }

    open_new_tab(&ui, &state, projects.clone());
    ui.invoke_select_tab(0);

    let (w, h) = favor_ui::shot_size(1220, 760);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    // As the window says it itself: without the side bar in a narrow one.
    ui.invoke_viewport_changed(0.0, h as f32 - 140.0, if w < 720 { w as f32 } else { w as f32 - 230.0 });
    refresh_active_tab(&ui, &state, false);

    let capture_both = |slug: &str| -> Result<(), Box<dyn std::error::Error>> {
        for (dark, suffix) in [(true, "dark"), (false, "light")] {
            ui.set_dark(dark);
            render_frame(&window, w, h, &dir.join(format!("{slug}-{suffix}.png")))?;
        }
        Ok(())
    };

    // Helper: find row index by substring in name
    let find_row = |needle: &str| -> Option<i32> {
        state
            .borrow()
            .tab()
            .display_rows
            .iter()
            .position(|r| r.entry.as_ref().is_some_and(|e| e.name.contains(needle)))
            .map(|i| i as i32)
    };

    // 1. Icons view
    ui.invoke_set_view_mode(0);
    if let Some(ri) = find_row("Закат") {
        ui.invoke_select(ri, false, false);
    }
    capture_both("01-icons")?;

    // 2. Quick Look (Finder Spacebar preview on sunset image)
    ui.invoke_open_quicklook();
    capture_both("09-quicklook")?;
    ui.invoke_close_quicklook();

    // 3. Properties Inspector Panel (Ctrl+I on sunset image)
    ui.invoke_show_properties();
    capture_both("10-properties")?;
    let mut long = ui.get_props_panel();
    let short = std::mem::replace(&mut long.name, "Закат на море, вид с набережной после дождя, исходник без обработки и подписи (копия 2).png".into());
    ui.set_props_panel(long.clone());
    ui.set_props_width(640.0);
    capture_both("10b-properties-long")?;
    long.name = short;
    ui.set_props_panel(long);
    ui.set_props_width(500.0);
    ui.invoke_close_properties();

    // 4. Conflict Resolution Dialog (with two real thumbnails + Newer badge + Apply to all)
    let sunset_thumb = state
        .borrow()
        .thumbs
        .get(&docs.join("Закат на море.png"))
        .cloned()
        .unwrap_or_default();
    let aurora_thumb = thumbs::load_or_generate(
        &state.borrow().thumb_cache_dir,
        &docs.join("Фотографии/Северное сияние.png"),
        Kind::Image,
    )
    .and_then(payload_to_image)
    .unwrap_or_default();
    ui.set_conflict(ConflictUi {
        open: true,
        name: "Закат на море.png".into(),
        src_size: "1,8 МБ".into(),
        dst_size: "1,2 МБ".into(),
        src_modified: "07.12.2026 17:15".into(),
        dst_modified: "05.12.2026 09:40".into(),
        src_newer: true,
        dst_newer: false,
        src_thumb: sunset_thumb,
        dst_thumb: aurora_thumb,
        kind: "image".into(),
        apply_all: true,
    });
    capture_both("11-conflict")?;
    ui.set_conflict(ConflictUi::default());

    // 5. Nautilus Operations Circular Progress Button + Popover
    ui.set_jobs_count(2);
    ui.set_jobs_active(true);
    ui.set_jobs_progress(0.64);
    ui.set_jobs(ModelRc::new(VecModel::from(vec![
        JobUi {
            kind: 0,
            indeterminate: false,
            id: 1,
            title: "Копирование…".into(),
            detail: "clip.mp4 (4 из 7 файлов)".into(),
            progress: 0.64,
            speed: "148,2 МБ/с".into(),
            eta: "осталось 9 с".into(),
            size_progress: "1,3 ГБ / 2,0 ГБ".into(),
            paused: false,
            done: false,
            failed: false,
            error: SharedString::new(),
        },
        JobUi {
            kind: 2,
            indeterminate: false,
            id: 2,
            title: "Извлечение…".into(),
            detail: "фото_отпуск.zip".into(),
            progress: 1.0,
            speed: SharedString::new(),
            eta: SharedString::new(),
            size_progress: "48,0 МБ / 48,0 МБ".into(),
            paused: false,
            done: true,
            failed: false,
            error: SharedString::new(),
        },
    ])));
    ui.set_ops_anchor_x(1176.0);
    ui.set_ops_anchor_y(88.0);
    ui.set_ops_open(true);
    capture_both("12-progress")?;
    ui.set_ops_open(false);
    ui.set_jobs_count(0);
    ui.set_jobs_active(false);
    ui.set_jobs(ModelRc::new(VecModel::from(Vec::<JobUi>::new())));

    // 6. Batch Rename Dialog (select 4 files -> Format mode with live Old -> New preview)
    ui.invoke_clear_selection();
    for needle in ["План FavorOS", "Договор", "Бюджет", "Закат"] {
        if let Some(ri) = find_row(needle) {
            ui.invoke_select(ri, true, false);
        }
    }
    ui.invoke_open_batch_rename();
    ui.set_batch_mode(2);
    ui.set_batch_base_name("Проект_2026".into());
    ui.set_batch_format_style(0);
    ui.invoke_batch_spec_changed();
    capture_both("13-batch-rename")?;
    ui.set_batch_open(false);

    // 7. Full Context Menu on a single file (with Open With, Quick Look, Tags, Compress, etc.)
    if let Some(ri) = find_row("фото_отпуск.zip") {
        ui.invoke_select(ri, false, false);
    }
    ui.invoke_open_context_menu(560.0, 210.0, true);
    capture_both("14-context-menu")?;
    ui.invoke_close_all_popups();

    // 8. Drag & Drop visualization (dragging 2 files over "Проекты" folder + Bookmark drop zone)
    if let Some(ri) = find_row("План FavorOS") {
        ui.invoke_select(ri, false, false);
    }
    if let Some(ri) = find_row("Договор") {
        ui.invoke_select(ri, true, false);
    }
    ui.set_drag_bookmark_active(true);
    ui.set_drag(DragUi {
        from_outside: false,
        active: true,
        count: 2,
        label: "Объектов: 2".into(),
        action_label: "Переместить".into(),
        action_kind: "move".into(),
        cursor_x: 345.0,
        cursor_y: 175.0,
        hover_target: projects.to_string_lossy().as_ref().into(),
        hover_label: "Проекты".into(),
    });
    capture_both("15-drag-drop")?;
    ui.set_drag(DragUi::default());
    ui.set_drag_bookmark_active(false);

    // 9. Network Places: "Other Locations" page (Connected + Recent Servers + Connect bar)
    ui.invoke_go_place(netplaces::LOC_OTHER_LOCATIONS.into());
    ui.set_net_connect_address("smb://nas.local/Backups".into());
    ui.set_net_connect_hint(SharedString::new());
    ui.set_net_help_open(false);
    capture_both("16-other-locations")?;

    // 10. "Other Locations" with "?" Supported Formats popover open
    ui.set_net_help_open(true);
    capture_both("17-other-locations-help")?;
    ui.set_net_help_open(false);

    // 11. Network Server Login Dialog (glass card, SMB with domain, anonymous toggle, 3 remember modes)
    ui.set_net_auth(NetAuthUi {
        open: true,
        address: "smb://nas.local/Backups".into(),
        title: "Backups on nas.local".into(),
        scheme: "smb".into(),
        badge: "SMB".into(),
        show_domain: true,
        can_anonymous: true,
        anonymous: false,
        username: "alex".into(),
        password: "••••••••••••".into(),
        domain: "HOMEGROUP".into(),
        remember_mode: 1,
        has_saved_pass: false,
        busy: false,
        error: SharedString::new(),
    });
    capture_both("18-net-connect-dialog")?;
    ui.set_net_auth(NetAuthUi::default());

    // 11. Menus always fit: near the bottom the menu opens upwards; in a window lower than the
    // menu it gets the window's height and scrolls, with edge hints.
    ui.invoke_go_place(projects.to_string_lossy().to_string().into());
    refresh_active_tab(&ui, &state, false);
    if let Some(ri) = find_row("фото_отпуск.zip") {
        ui.invoke_select(ri, false, false);
    }
    ui.invoke_open_context_menu(560.0, 700.0, true);
    capture_both("19-context-menu-upwards")?;
    ui.invoke_close_all_popups();
    let (lw, lh) = (900u32, 250u32);
    window.set_size(slint::PhysicalSize::new(lw, lh));
    ui.invoke_open_context_menu(500.0, 120.0, true);
    for (dark, suffix) in [(true, "dark"), (false, "light")] {
        ui.set_dark(dark);
        render_frame(&window, lw, lh, &dir.join(format!("20-context-menu-short-window-{suffix}.png")))?;
    }
    ui.invoke_close_all_popups();
    window.set_size(slint::PhysicalSize::new(w, h));

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{WindowEvent, WindowEventDispatchResult};

    /// The key of the gesture of tablet mode (and of a mouse with a "back" button).
    #[test]
    fn back_closes_what_is_open_and_then_goes_to_the_folder_before() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let ui = FilesWindow::new().unwrap();
        ui.show().unwrap();
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        let went = Rc::new(std::cell::Cell::new(0));
        ui.on_back({
            let went = went.clone();
            move || went.set(went.get() + 1)
        });
        let back = || {
            let e = WindowEvent::KeyPressed { text: "\u{F748}".into() };
            window.dispatch_event_with_result(e).unwrap() == WindowEventDispatchResult::Accepted
        };
        assert!(!back(), "nowhere to go: the window decides nothing");
        ui.set_can_back(true);
        ui.set_confirming(true);
        assert!(back());
        assert!(!ui.get_confirming() && went.get() == 0);
        assert!(back());
        assert_eq!(went.get(), 1);
    }
    /// The card of properties grows by its edge, and a long name is seen whole.
    #[test]
    fn the_properties_card_is_dragged_wider_and_shows_a_long_name() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let ui = FilesWindow::new().unwrap();
        window.set_size(slint::PhysicalSize::new(1220, 760));
        ui.show().unwrap();
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        ui.set_props_panel(PropertiesUi { open: true, name: "a".into(), kind: "file".into(), ..Default::default() });
        let picture = |name: &str| {
            slint::platform::update_timers_and_animations();
            let file = std::env::temp_dir().join(format!("favor-props-{}-{name}.png", std::process::id()));
            render_frame(&window, 1220, 760, &file).unwrap();
            let img = image::open(&file).unwrap().to_rgb8();
            let _ = std::fs::remove_file(file);
            img
        };
        picture("open");
        let pos = |x: f32, y: f32| slint::LogicalPosition::new(x, y);
        let button = slint::platform::PointerEventButton::Left;
        // The right edge of a card of 500 in a window of 1220.
        let y = 380.0;
        window.dispatch_event(WindowEvent::PointerMoved { position: pos(860.0, y) });
        window.dispatch_event(WindowEvent::PointerPressed { position: pos(860.0, y), button });
        window.dispatch_event(WindowEvent::PointerMoved { position: pos(960.0, y) });
        picture("drag");
        window.dispatch_event(WindowEvent::PointerMoved { position: pos(960.0, y) });
        assert_eq!(ui.get_props_width(), 700.0, "the edge stays under the pointer");
        window.dispatch_event(WindowEvent::PointerMoved { position: pos(9000.0, y) });
        assert_eq!(ui.get_props_width(), 1196.0, "never wider than the window");
        window.dispatch_event(WindowEvent::PointerMoved { position: pos(0.0, y) });
        assert_eq!(ui.get_props_width(), 320.0);
        window.dispatch_event(WindowEvent::PointerReleased { position: pos(0.0, y), button });
        assert!(ui.get_props_panel().open, "the drag is no click beside the card");

        ui.set_props_width(500.0);
        let short = picture("short");
        let mut long = ui.get_props_panel();
        long.name = "Очень длинное имя файла, которое не помещается в одну строку окна свойств целиком (копия 2).tar.gz".into();
        ui.set_props_panel(long);
        let tall = picture("long");
        // The card grows with the name: more changes than the line of the name.
        let changed: Vec<u32> = (0..760).filter(|&y| (0..1220).any(|x| short.get_pixel(x, y) != tall.get_pixel(x, y))).collect();
        let span = changed.last().unwrap() - changed.first().unwrap();
        assert!(span > 200, "{span}");
    }

    /// The part of Windows programs in the context menu: asking, then a menu inside a menu.
    #[test]
    fn windows_programs_in_the_menu() {
        use favor_fileops::winmenu::{Item, Picture};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ui = FilesWindow::new().unwrap();
        window.set_size(slint::PhysicalSize::new(900, 1000));
        ui.show().unwrap();
        let lang = std::env::var("FAVOR_LANG").unwrap_or_else(|_| "ru".into());
        let _ = slint::select_bundled_translation(&lang);
        ui.set_selected_count(1);
        ui.invoke_open_context_menu(300.0, 20.0, true);
        let keep = std::env::var_os("FAVOR_SHOTS").map(PathBuf::from).unwrap_or(dir.path().to_path_buf());
        let picture = |name: &str| {
            for _ in 0..4 {
                render_frame(&window, 900, 1000, &keep.join(format!("winmenu-{name}.png"))).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(90));
            }
            image::open(keep.join(format!("winmenu-{name}.png"))).unwrap().to_rgba8()
        };
        let entry = |id: &str, sub: Vec<Item>| Item { id: id.into(), label: id.into(), enabled: true, sub, ..Default::default() };
        let blue = Picture { width: 16, height: 16, rgba: [30, 120, 255, 255].repeat(256) };
        let zip = Item {
            picture: Some(blue),
            ..entry("7-Zip", vec![entry("Add to archive…", vec![]), Item { enabled: false, ..entry("Test archive", vec![]) }, Item::default(), entry("CRC SHA", vec![entry("SHA-256", vec![])])])
        };
        crate::winmenu::set_for_test(&ui, vec![entry("Edit with Notepad++", vec![])], true, &[]);
        let asking = picture("asking");
        crate::winmenu::set_for_test(&ui, vec![entry("Edit with Notepad++", vec![]), Item::default(), zip], false, &["7-Zip", "CRC SHA"]);
        let open = picture("open");
        assert!(open.pixels().any(|p| p.0 == [30, 120, 255, 255]) && !asking.pixels().any(|p| p.0 == [30, 120, 255, 255]));
    }

    /// An empty folder has the same menu as any other, in every view, and takes a pasted folder.
    #[test]
    fn an_empty_folder_has_its_menu_and_takes_a_pasted_folder() {
        use slint::platform::PointerEventButton as Button;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let (top, open) = (root.join("top"), root.join("top/video hub"));
        std::fs::create_dir_all(&open).unwrap();
        std::fs::create_dir_all(top.join("Clips/day one")).unwrap();
        std::fs::write(top.join("Clips/day one/a.mp4"), "a").unwrap();
        let ui = FilesWindow::new().unwrap();
        window.set_size(slint::PhysicalSize::new(1220, 760));
        ui.show().unwrap();
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        let state = setup(
            &ui,
            LaunchConfig {
                root: root.join("system"),
                user: "Alex".into(),
                lang: "en".into(),
                config_dir: root.join("config"),
                net_data_dir: root.join("net"),
                net_runtime_dir: root.join("run"),
                xbel_path: root.join("recent.xbel"),
                thumb_cache_dir: root.join("thumbs"),
                mimeapps_path: root.join("mimeapps.list"),
                desktop_dirs: Vec::new(),
                start: Some(open.clone()),
                sync_io: true,
            },
        );
        let keep = std::env::var_os("FAVOR_SHOTS").map(PathBuf::from).unwrap_or(root.clone());
        let frame = |name: &str| {
            for _ in 0..2 {
                render_frame(&window, 1220, 760, &keep.join(format!("empty-{name}.png"))).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(90));
            }
        };
        let click = |x: f32, y: f32, button: Button| {
            let position = slint::LogicalPosition::new(x, y);
            window.dispatch_event(WindowEvent::PointerMoved { position });
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        let ctrl_v = || {
            let (ctrl, v): (slint::SharedString, slint::SharedString) = (slint::platform::Key::Control.into(), "v".into());
            window.dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
            window.dispatch_event(WindowEvent::KeyPressed { text: v.clone() });
            window.dispatch_event(WindowEvent::KeyReleased { text: v });
            window.dispatch_event(WindowEvent::KeyReleased { text: ctrl });
        };
        for mode in 0..4 {
            // In the columns the open folder is the last one.
            let x = if mode == 2 { 260.0 + 232.0 * 0.5 } else { 900.0 };
            ui.invoke_set_view_mode(mode);
            frame(&format!("{mode}"));
            assert!(ui.get_is_empty(), "view {mode}");
            let xs: Vec<f32> = if mode == 2 { (0..8).map(|i| x + 116.0 * i as f32).collect() } else { vec![x] };
            let opened = xs.into_iter().any(|x| {
                click(x, 600.0, Button::Right);
                ui.get_menu_open()
            });
            assert!(opened && !ui.get_menu_on_item(), "no menu in view {mode}");
            frame(&format!("{mode}-menu"));
            ui.invoke_close_all_popups();

            // A folder copied elsewhere, pasted with the keys after a click on the empty place.
            state.borrow_mut().clipboard = vec![top.join("Clips")];
            click(900.0, 600.0, Button::Left);
            ctrl_v();
            assert!(open.join("Clips/day one/a.mp4").exists(), "not pasted in view {mode}");
            frame(&format!("{mode}-pasted"));
            assert!(!ui.get_is_empty(), "view {mode} does not show what was pasted");
            if mode != 2 {
                click(900.0, 560.0, Button::Right);
                assert!(ui.get_menu_open(), "no menu in the filled view {mode}");
                ui.invoke_close_all_popups();
            }
            std::fs::remove_dir_all(open.join("Clips")).unwrap();
            crate::refresh_active_tab(&ui, &state, false);
        }
    }

    /// Files dragged from another window light up the folder under them and land in it.
    #[test]
    fn files_dragged_over_the_window_land_in_the_folder_under_them() {
        use favor_drop::{Action, Drag};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let (open, other) = (root.join("open"), root.join("other"));
        std::fs::create_dir_all(open.join("Folder")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        for n in ["one.txt", "two.txt", "three.txt", "four.txt"] {
            std::fs::write(other.join(n), n).unwrap();
        }
        // Run by root as on a computer: the folders belong to the person.
        // SAFETY: geteuid has no preconditions.
        let person = (unsafe { libc::geteuid() } == 0).then(favor_config::session_account).flatten();
        // Root of a namespace without this person: nothing can be done in their name there.
        if person.as_ref().is_some_and(|p| std::os::unix::fs::chown(&root, Some(p.1), Some(p.2)).is_err()) {
            return;
        }
        if let Some((_, uid, gid, _)) = &person {
            let all = [&root, &open, &other].map(|p| p.clone()).into_iter().chain([open.join("Folder")]);
            for p in all.chain(["one.txt", "two.txt", "three.txt", "four.txt"].map(|n| other.join(n))) {
                std::os::unix::fs::chown(p, Some(*uid), Some(*gid)).unwrap();
            }
        }
        let ui = FilesWindow::new().unwrap();
        window.set_size(slint::PhysicalSize::new(1220, 760));
        ui.show().unwrap();
        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        let state = setup(
            &ui,
            LaunchConfig {
                root: root.join("system"),
                user: "Alex".into(),
                lang: "en".into(),
                config_dir: root.join("config"),
                net_data_dir: root.join("net"),
                net_runtime_dir: root.join("run"),
                xbel_path: root.join("recent.xbel"),
                thumb_cache_dir: root.join("thumbs"),
                mimeapps_path: root.join("mimeapps.list"),
                desktop_dirs: Vec::new(),
                start: Some(open.clone()),
                sync_io: true,
            },
        );
        let frame = |name: &str| {
            let keep = std::env::var_os("FAVOR_SHOTS").map(PathBuf::from).unwrap_or(root.clone());
            for _ in 0..3 {
                render_frame(&window, 1220, 760, &keep.join(format!("drag-{name}.png"))).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(90));
            }
        };
        frame("before");
        let incoming = state.borrow().incoming.clone();
        let say = |d: Drag| {
            incoming.drag(&ui, &state, d);
            slint::platform::update_timers_and_animations();
        };
        let enter = |n: &str, ours: bool| Drag::Enter { paths: vec![other.join(n)], ours };
        // Where the row of the folder is: the pointer is led over the window until it lights up.
        say(enter("one.txt", true));
        let folder = open.join("Folder").to_string_lossy().into_owned();
        let at = (0..70)
            .flat_map(|y| (0..20).map(move |x| (260.0 + x as f32 * 40.0, 60.0 + y as f32 * 10.0)))
            .find(|&(x, y)| {
                say(Drag::Move { x, y });
                state.borrow().drag_hover.as_deref() == Some(folder.as_str())
            })
            .expect("the folder lights up");
        // Lower once a message is shown above the files.
        let lower = Drag::Move { x: at.0 + 40.0, y: at.1 + 90.0 };
        say(Drag::Will { action: Action::Move });
        frame("over");
        assert_eq!(ui.get_drag().hover_label, "Folder");
        assert_eq!(ui.get_drag().action_kind, "move");
        say(Drag::Drop { action: Action::Move });
        assert!(open.join("Folder/one.txt").exists() && !other.join("one.txt").exists());
        assert!(!ui.get_drag().active);

        // Into the open folder, copied with Ctrl.
        say(enter("two.txt", true));
        say(Drag::Move { x: 900.0, y: 600.0 });
        say(Drag::Will { action: Action::Copy });
        assert_eq!(ui.get_drag().hover_label, "open");
        say(Drag::Drop { action: Action::Copy });
        assert!(open.join("two.txt").exists() && other.join("two.txt").exists());

        frame("copied");
        // What another window copied can be pasted here; the own copy counts only when nobody can tell.
        let (own, asked) = (ui.get_has_clipboard(), ui.get_clipboard_files());
        for (mine, desktop, can) in [(false, 1, true), (true, 0, false), (true, -1, true), (false, -1, false)] {
            ui.set_has_clipboard(mine);
            ui.set_clipboard_files(desktop);
            assert_eq!(ui.get_can_paste(), can, "copied here: {mine}, on the desktop: {desktop}");
        }
        ui.set_has_clipboard(own);
        ui.set_clipboard_files(asked);
        // A file of another program is copied without any key.
        say(enter("three.txt", false));
        say(lower.clone());
        say(Drag::Drop { action: Action::Copy });
        assert!(open.join("Folder/three.txt").exists() && other.join("three.txt").exists());
        // Named by another program, also when it says it is Files: with the person's rights, and
        // so is undoing it. What a window of Files gave out is not.
        assert!(state.borrow().foreign.contains(&other.join("three.txt")) && state.borrow().foreign.contains(&other.join("one.txt")));
        use favor_fileops::clipboard::{remember_given, Given};
        remember_given(Given::Drag, &[other.join("five.txt")]);
        say(enter("five.txt", true));
        assert!(!state.borrow().drag_foreign);
        say(Drag::Leave);
        say(enter("four.txt", true));
        assert!(state.borrow().drag_foreign);
        say(Drag::Leave);

        frame("three");
        // Carried away again, and let go where it already is: nothing happens.
        say(enter("four.txt", true));
        say(Drag::Move { x: 900.0, y: 600.0 });
        say(Drag::Leave);
        assert!(!ui.get_drag().active && state.borrow().drag_sources.is_empty());
        say(Drag::Enter { paths: vec![open.join("two.txt")], ours: true });
        say(Drag::Move { x: 900.0, y: 600.0 });
        say(Drag::Drop { action: Action::Move });
        assert_eq!(std::fs::read_dir(&open).unwrap().count(), 2);
        // A folder becomes a bookmark in its place of the sidebar.
        say(Drag::Enter { paths: vec![open.join("Folder")], ours: true });
        frame("bookmark");
        let there = (0..70).any(|y| {
            say(Drag::Move { x: 100.0, y: 20.0 + y as f32 * 10.0 });
            state.borrow().drag_hover.as_deref() == Some("bookmark://")
        });
        assert!(there, "no place for a bookmark");
        frame("bookmark");
        say(Drag::Drop { action: Action::Copy });
        assert!(state.borrow().store.bookmarks.iter().any(|b| b.path == open.join("Folder")));
        frame("bookmarked");
        // A folder does not go into itself.
        say(Drag::Enter { paths: vec![open.join("Folder")], ours: true });
        say(lower.clone());
        say(Drag::Drop { action: Action::Move });
        assert!(open.join("Folder/one.txt").exists());

        // What the person may not read or take away stays closed to files named by a program,
        // although Files itself is root.
        let Some((_, uid, _, _)) = person else { return };
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let theirs = root.join("theirs");
        std::fs::create_dir(&theirs).unwrap();
        let put = |n: &str, mode: u32| {
            std::fs::write(theirs.join(n), n).unwrap();
            std::fs::set_permissions(theirs.join(n), std::fs::Permissions::from_mode(mode)).unwrap();
            theirs.join(n)
        };
        let (secret, readable) = (put("secret", 0o600), put("readable", 0o644));
        let drop_on = |p: &std::path::Path, target: &str, action: Action| {
            say(Drag::Enter { paths: vec![p.to_path_buf()], ours: true });
            state.borrow_mut().drag_hover = Some(target.to_string());
            say(Drag::Drop { action });
        };
        for (target, action) in [(&*folder, Action::Copy), (&folder, Action::Move), (crate::LOC_TRASH, Action::Move)] {
            drop_on(&secret, target, action);
            assert!(secret.exists() && !open.join("Folder/secret").exists(), "{target}");
        }
        drop_on(&readable, crate::LOC_TRASH, Action::Move);
        assert!(readable.exists());
        drop_on(&readable, &folder, Action::Copy);
        assert_eq!(std::fs::metadata(open.join("Folder/readable")).unwrap().uid(), uid);
        drop_on(&open.join("Folder/readable"), crate::LOC_TRASH, Action::Move);
        assert!(!open.join("Folder/readable").exists());
        crate::undo_in_background(&ui, &state, false);
        assert!(open.join("Folder/readable").exists());
        // Chosen in a window of Files: with the rights of Files, as before.
        remember_given(Given::Drag, &[secret.clone()]);
        drop_on(&secret, &folder, Action::Copy);
        assert!(open.join("Folder/secret").exists());
    }
}
