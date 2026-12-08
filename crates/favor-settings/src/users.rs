//! Settings → Users → Other users: people added on this computer (each with their own home
//! folder, signing in from the lock screen). Settings runs as root and writes the accounts into
//! /etc right away (favor-init does the same at every boot).

use crate::{OtherUser, SettingsWindow};
use favor_config::users::{self, Account};
use favor_install::auth;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::{Path, PathBuf};

fn initial(name: &str) -> String {
    name.trim().chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into())
}

/// Everyone except the person whose session this is.
pub fn refresh(ui: &SettingsWindow, root: &Path) {
    let extras = users::load(root);
    let current = users::session_login(root);
    let mut rows: Vec<OtherUser> = Vec::new();
    // The installer's account, when someone else's session runs.
    if current.is_some() {
        let s = favor_config::Settings::load(root);
        let name = users::primary_stash(root).map(|(n, _)| n).unwrap_or(s.session.user_name);
        rows.push(OtherUser { login: "".into(), initial: initial(&name).into(), name: name.into(), admin: true, removable: false });
    }
    for a in extras.iter().filter(|a| Some(&a.login) != current.as_ref()) {
        rows.push(OtherUser {
            login: a.login.as_str().into(),
            name: a.name.as_str().into(),
            initial: initial(&a.name).into(),
            admin: a.admin,
            removable: true,
        });
    }
    ui.set_other_users(ModelRc::new(VecModel::from(rows)));
    // The installer's account is an administrator; added people only when made one.
    let can = users::session_extra(root).map(|a| a.admin).unwrap_or(true);
    ui.set_can_manage_users(can);
}

fn add(ui: &SettingsWindow, root: &Path) -> Result<(), String> {
    let pick = favor_config::i18n::pick;
    let name = ui.get_add_user_name().trim().to_string();
    let (p1, p2) = (ui.get_add_user_password().to_string(), ui.get_add_user_password2().to_string());
    if name.is_empty() {
        return Err(pick("Введите имя.", "Enter a name.", "Введіть ім'я.").into());
    }
    if p1 != p2 {
        return Err(pick("Пароли не совпадают.", "The passwords do not match.", "Паролі не збігаються.").into());
    }
    if !p1.is_empty() && p1.chars().count() < 4 {
        return Err(pick("Пароль слишком короткий (минимум 4 символа).", "The password is too short (at least 4 characters).", "Пароль закороткий (мінімум 4 символи).").into());
    }
    let mut list = users::load(root);
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let taken: Vec<String> = passwd.lines().filter_map(|l| l.split(':').next().map(str::to_string)).chain(list.iter().map(|a| a.login.clone())).collect();
    if list.iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
        return Err(pick("Пользователь с таким именем уже есть.", "There already is a person with this name.", "Користувач із таким ім'ям уже є.").into());
    }
    let login = users::login_from_name(&name, &taken, "user");
    let uid = users::next_uid(&list, &passwd);
    list.push(Account {
        login,
        name,
        uid,
        admin: ui.get_add_user_admin(),
        password_hash: if p1.is_empty() { String::new() } else { auth::hash_password(&p1) },
        linux_hash: if p1.is_empty() { String::new() } else { auth::linux_crypt(&p1).unwrap_or_default() },
        live_avatar: (uid as i32) % 10,
        avatar: String::new(),
    });
    users::save(root, &list).map_err(|e| e.to_string())?;
    favor_sysroot::accounts::apply_extra(root);
    Ok(())
}

fn remove(root: &Path, login: &str, delete_files: bool) {
    let mut list = users::load(root);
    let Some(pos) = list.iter().position(|a| a.login == login) else { return };
    let gone = list.remove(pos);
    if users::save(root, &list).is_err() {
        return;
    }
    favor_sysroot::accounts::apply_extra(root);
    if delete_files {
        let dir: String = gone.name.chars().filter(|c| !matches!(c, '/' | '\\' | ':' | '\0')).collect();
        let home: PathBuf = root.join("drive_c/Users").join(dir.trim());
        if home.is_dir() && home.parent().is_some_and(|p| p.ends_with("Users")) {
            let _ = std::fs::remove_dir_all(home);
        }
    }
}

pub fn wire(ui: &SettingsWindow, root: &Path) {
    refresh(ui, root);
    {
        let weak = ui.as_weak();
        let root = root.to_path_buf();
        ui.on_add_user(move || {
            let Some(ui) = weak.upgrade() else { return };
            match add(&ui, &root) {
                Ok(()) => {
                    ui.set_users_message(SharedString::default());
                    ui.set_add_user_name("".into());
                    ui.set_add_user_password("".into());
                    ui.set_add_user_password2("".into());
                    ui.set_add_user_admin(false);
                    ui.set_users_version(ui.get_users_version() + 1);
                    refresh(&ui, &root);
                }
                Err(e) => ui.set_users_message(e.into()),
            }
        });
    }
    {
        let weak = ui.as_weak();
        let root = root.to_path_buf();
        ui.on_remove_user(move |login, delete_files| {
            let Some(ui) = weak.upgrade() else { return };
            remove(&root, &login, delete_files);
            refresh(&ui, &root);
        });
    }
}
