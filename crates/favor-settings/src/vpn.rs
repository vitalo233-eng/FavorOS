//! Network page → VPN: list, connect/disconnect (WireGuard, OpenVPN, PPTP) and the «Add VPN»
//! form with a file chooser for `.conf`/`.ovpn`. Connecting runs on worker threads; the list
//! refreshes every 2 s while the Network page is open.

use crate::{Icons, PickerEntry, PickerPlace, SettingsWindow, VpnItem};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use favor_sys::vpn::{self, VpnConnection, VpnKind};

const NET_PAGE: i32 = 4;

/// Connections being brought up (1) or down (4); cleared when the worker finishes.
type Busy = Arc<Mutex<HashMap<String, i32>>>;

thread_local! {
    static PK: RefCell<(PathBuf, Vec<favor_ui::picker::Entry>)> = RefCell::new((PathBuf::new(), Vec::new()));
}

fn root() -> PathBuf {
    favor_config::favor_root()
}

fn refresh(ui: &SettingsWindow, busy: &Busy) {
    let busy = busy.lock().map(|b| b.clone()).unwrap_or_default();
    let items: Vec<VpnItem> = vpn::list(&root())
        .iter()
        .map(|c| {
            let err = vpn::last_error(c);
            let state = match busy.get(&c.id) {
                Some(s) => *s,
                None if vpn::is_connected(c) => 2,
                None if err.is_some() => 3,
                None => 0,
            };
            VpnItem {
                id: c.id.as_str().into(),
                name: c.name.as_str().into(),
                kind: c.kind.label().into(),
                server: c.server.as_str().into(),
                state,
                message: err.map(|e| vpn::explain(favor_config::i18n::lang(), &e)).unwrap_or_default().into(),
            }
        })
        .collect();
    // Avoid resetting the model (and the rows' animations) when nothing changed.
    let cur = ui.get_vpns();
    let same = cur.row_count() == items.len() && items.iter().enumerate().all(|(i, it)| cur.row_data(i).as_ref() == Some(it));
    if !same {
        ui.set_vpns(ModelRc::new(VecModel::from(items)));
    }
}

fn pk_show(ui: &SettingsWindow, dir: &Path) {
    let entries = favor_ui::picker::list(dir, &["conf", "ovpn"]);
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
    PK.with(|s| *s.borrow_mut() = (dir.to_path_buf(), entries));
}

pub(crate) fn home() -> PathBuf {
    favor_config::user_home()
}

pub(crate) fn places(ui: &SettingsWindow) -> Vec<PickerPlace> {
    let ic = ui.global::<Icons>();
    favor_ui::picker::places(&home())
        .into_iter()
        .filter(|(k, _)| matches!(*k, "home" | "desktop" | "documents" | "downloads"))
        .map(|(k, p)| {
            let (icon, title) = match k {
                "home" => (ic.get_home(), "~".to_string()),
                "desktop" => (ic.get_desktop_folder(), p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
                "documents" => (ic.get_documents(), p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
                _ => (ic.get_downloads(), p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            };
            PickerPlace { title: title.into(), path: p.to_string_lossy().as_ref().into(), icon }
        })
        .collect()
}

pub fn wire(ui: &SettingsWindow) {
    let busy: Busy = Arc::default();
    ui.set_vpn_kinds_ok(ModelRc::new(VecModel::from(
        [VpnKind::WireGuard, VpnKind::OpenVpn, VpnKind::Pptp].iter().map(|k| vpn::kind_available(*k)).collect::<Vec<_>>(),
    )));
    refresh(ui, &busy);

    {
        let (weak, busy) = (ui.as_weak(), busy.clone());
        ui.on_vpn_toggle(move |id, on| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(c) = vpn::list(&root()).into_iter().find(|c| c.id == id.as_str()) else { return };
            ui.set_vpn_message(SharedString::new());
            if let Ok(mut b) = busy.lock() {
                b.insert(c.id.clone(), if on { 1 } else { 4 });
            }
            refresh(&ui, &busy);
            let (weak, busy) = (weak.clone(), busy.clone());
            std::thread::spawn(move || {
                let r = if on { vpn::connect(&c) } else { vpn::disconnect(&c) };
                if let Ok(mut b) = busy.lock() {
                    b.remove(&c.id);
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        if let Err(e) = r {
                            ui.set_vpn_message(format!("{}: {}", c.name, vpn::explain(favor_config::i18n::lang(), &e)).into());
                        }
                        refresh(&ui, &busy);
                    }
                });
            });
        });
    }
    {
        let (weak, busy) = (ui.as_weak(), busy.clone());
        ui.on_vpn_remove(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(c) = vpn::list(&root()).into_iter().find(|c| c.id == id.as_str()) {
                // Disconnecting may wait for the daemon: keep the UI responsive.
                let (weak, busy) = (weak.clone(), busy.clone());
                if let Ok(mut b) = busy.lock() {
                    b.insert(c.id.clone(), 4);
                }
                refresh(&ui, &busy);
                std::thread::spawn(move || {
                    vpn::remove(&root(), &c);
                    if let Ok(mut b) = busy.lock() {
                        b.remove(&c.id);
                    }
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak.upgrade() {
                            refresh(&ui, &busy);
                        }
                    });
                });
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_vpn_browse(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_pk_places(ModelRc::new(VecModel::from(places(&ui))));
            let start = ui.get_vpn_file();
            let dir = Path::new(start.as_str()).parent().filter(|d| d.is_dir()).map(Path::to_path_buf).unwrap_or_else(|| {
                let dl = favor_ui::picker::places(&home()).into_iter().find(|(k, _)| *k == "downloads").map(|(_, p)| p);
                dl.unwrap_or_else(home)
            });
            ui.set_pk_name(SharedString::new());
            pk_show(&ui, &dir);
            ui.set_vpn_picking(true);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pk_go(move |p| {
            if let Some(ui) = weak.upgrade() {
                pk_show(&ui, Path::new(p.as_str()));
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pk_up(move || {
            let Some(ui) = weak.upgrade() else { return };
            let cur = PK.with(|s| s.borrow().0.clone());
            if let Some(p) = cur.parent() {
                pk_show(&ui, p);
            }
        });
    }
    let choose = |ui: &SettingsWindow, path: &Path| {
        ui.set_vpn_file(path.to_string_lossy().as_ref().into());
        if ui.get_vpn_name().is_empty() {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            ui.set_vpn_name(stem.into());
        }
        // A WireGuard file picked while «OpenVPN» is selected (or vice versa): follow the file.
        if path.extension().is_some_and(|e| e == "ovpn") {
            ui.set_vpn_kind(1);
        } else if std::fs::read_to_string(path).is_ok_and(|t| t.contains("[Interface]")) {
            ui.set_vpn_kind(0);
        }
        ui.set_vpn_picking(false);
    };
    {
        let weak = ui.as_weak();
        ui.on_pk_open(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let e = PK.with(|s| s.borrow().1.get(i as usize).cloned());
            match e {
                Some(e) if e.is_dir => pk_show(&ui, &e.path),
                Some(e) => choose(&ui, &e.path),
                None => {}
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_pk_accept(move || {
            let Some(ui) = weak.upgrade() else { return };
            let i = ui.get_pk_selected();
            let e = PK.with(|s| s.borrow().1.get(i.max(0) as usize).cloned());
            match e {
                Some(e) if i >= 0 && e.is_dir => pk_show(&ui, &e.path),
                Some(e) if i >= 0 => choose(&ui, &e.path),
                _ => {}
            }
        });
    }
    {
        let (weak, busy) = (ui.as_weak(), busy.clone());
        ui.on_vpn_save(move || {
            let Some(ui) = weak.upgrade() else { return };
            let kind = [VpnKind::WireGuard, VpnKind::OpenVpn, VpnKind::Pptp][ui.get_vpn_kind().clamp(0, 2) as usize];
            let name = ui.get_vpn_name().trim().to_string();
            let mut c = VpnConnection::new(kind, if name.is_empty() { kind.label() } else { &name });
            c.server = ui.get_vpn_server().trim().to_string();
            c.username = ui.get_vpn_user().trim().to_string();
            c.password = ui.get_vpn_password().to_string();
            c.key_password = ui.get_vpn_key_password().to_string();
            if kind == VpnKind::OpenVpn {
                c.routes = ui.get_vpn_routes().trim().to_string();
            }
            c.mppe = ui.get_vpn_mppe();
            let file = ui.get_vpn_file();
            let import = (kind != VpnKind::Pptp && !file.is_empty()).then(|| PathBuf::from(file.as_str()));
            match vpn::save(&root(), c, import.as_deref()) {
                Ok(_) => {
                    ui.set_vpn_adding(false);
                    ui.set_vpn_file(SharedString::new());
                    ui.set_vpn_password(SharedString::new());
                    ui.set_vpn_key_password(SharedString::new());
                    ui.set_vpn_message(SharedString::new());
                }
                Err(e) => ui.set_vpn_message(vpn::explain(favor_config::i18n::lang(), &e).into()),
            }
            refresh(&ui, &busy);
        });
    }

    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    let weak = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
        let _ = &keep;
        if let Some(ui) = weak.upgrade() {
            if ui.get_section() == NET_PAGE {
                refresh(&ui, &busy);
            }
        }
    });
}
