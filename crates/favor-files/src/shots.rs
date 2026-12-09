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

    let (w, h) = (1220u32, 760u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    ui.invoke_viewport_changed(0.0, 620.0, 990.0);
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
