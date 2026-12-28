//! Settings → Users → Other users: people added on this computer (each with their own home
//! folder, avatar, and entry on the lock / sign-in screen). Settings runs as root and updates
//! `system/users.toml` and `/etc/{passwd,group,shadow}` immediately (favor-init mirrors them at boot).

use crate::{account, OtherUser, SettingsWindow};
use favor_config::admin::{AdminPolicy, UserPolicy};
use favor_config::users::{self, Account, DeleteBlockReason};
use favor_install::auth;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use std::fs;
use std::path::{Path, PathBuf};

fn initial(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".into())
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and never fails.
    unsafe { libc::geteuid() == 0 }
}

/// System `/etc` directory when running on FavorOS or as root; `None` on non-root dev hosts.
fn system_etc_dir() -> Option<&'static Path> {
    if Path::new("/etc/favor-release").exists() || is_root() {
        Some(Path::new("/etc"))
    } else {
        None
    }
}

fn primary_display_name(root: &Path) -> String {
    if let Some((n, _)) = users::primary_stash(root) {
        if !n.trim().is_empty() {
            return n;
        }
    }
    let install = fs::read_to_string(root.join("system").join("favor-install.toml")).unwrap_or_default();
    if let Some(n) = account::read_key(&install, "display_name").filter(|s| !s.trim().is_empty()) {
        return n;
    }
    if let Some(n) = account::read_key(&install, "user").filter(|s| !s.trim().is_empty()) {
        return n;
    }
    let s = favor_config::Settings::load(root);
    if !s.session.user_name.trim().is_empty() {
        s.session.user_name
    } else {
        "User".into()
    }
}

fn passwd_home_for(entries: &[users::PasswdEntry], login: &str) -> Option<PathBuf> {
    entries
        .iter()
        .find(|e| e.login == login)
        .map(|e| PathBuf::from(&e.home))
        .filter(|p| !p.as_os_str().is_empty())
}

fn account_home_dir(root: &Path, entries: &[users::PasswdEntry], a: &Account) -> Option<PathBuf> {
    if let Some(p) = passwd_home_for(entries, &a.login) {
        if p.is_dir() {
            return Some(p);
        }
    }
    let dir = if !a.home_dir.trim().is_empty() {
        users::safe_path_component(&a.home_dir)
    } else {
        users::safe_path_component(&a.name)
    };
    if !dir.is_empty() {
        let p = root.join("drive_c/Users").join(dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn load_row_avatar(
    root: &Path,
    login: Option<&str>,
    display_name: &str,
    account_avatar: Option<&str>,
    home: Option<&Path>,
) -> Image {
    users::resolve_avatar_path(root, login, display_name, account_avatar, home)
        .and_then(|p| account::load_avatar_image(&p, 84))
        .unwrap_or_default()
}

/// Everyone except the person whose session this is.
pub fn refresh(ui: &SettingsWindow, root: &Path) {
    let extras = users::load(root);
    let current = users::session_login(root);
    let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let group = fs::read_to_string("/etc/group").unwrap_or_default();
    let pw_entries = users::parse_passwd(&passwd);
    let primary_login = users::primary_login(root);

    let (actor_login, actor_is_admin) = match &current {
        Some(login) => {
            let admin = extras
                .iter()
                .find(|a| &a.login == login)
                .map(|a| a.admin)
                .unwrap_or_else(|| {
                    users::parse_group_members(&group, &["wheel", "sudo"])
                        .iter()
                        .any(|m| m == login)
                });
            (login.clone(), admin)
        }
        None => (primary_login.clone(), true),
    };

    let summaries = users::users_from_system(&passwd, &group, &extras, &primary_login);
    let mut rows: Vec<OtherUser> = Vec::new();
    let policy = AdminPolicy::load(root);
    let mine = policy.user(&actor_login);
    ui.set_admin_allowed(mine.is_allowed(actor_is_admin));
    ui.set_admin_confirm(mine.confirm);
    ui.set_admin_password(mine.ask_password);

    // The installer's account, when someone else's session runs.
    if current.is_some() {
        let name = primary_display_name(root);
        let live = users::primary_stash(root).map(|(_, l)| l.clamp(-1, 9)).unwrap_or(-1);
        let home = passwd_home_for(&pw_entries, &primary_login);
        let avatar = load_row_avatar(root, None, &name, None, home.as_deref());
        let removable = users::can_delete_user(&summaries, &actor_login, actor_is_admin, &primary_login).is_ok();
        rows.push(OtherUser {
            login: primary_login.as_str().into(),
            name: name.as_str().into(),
            initial: initial(&name).into(),
            avatar,
            live_avatar: live,
            admin: true,
            removable,
            may_admin: policy.user(&primary_login).is_allowed(true),
        });
    }

    for a in extras.iter().filter(|a| Some(&a.login) != current.as_ref()) {
        let home = account_home_dir(root, &pw_entries, a);
        let acct_av = (!a.avatar.trim().is_empty()).then_some(a.avatar.as_str());
        let avatar = load_row_avatar(root, Some(&a.login), &a.name, acct_av, home.as_deref());
        let removable = users::can_delete_user(&summaries, &actor_login, actor_is_admin, &a.login).is_ok();
        rows.push(OtherUser {
            login: a.login.as_str().into(),
            name: a.name.as_str().into(),
            initial: initial(&a.name).into(),
            avatar,
            live_avatar: a.live_avatar.clamp(-1, 9),
            admin: a.admin,
            removable,
            may_admin: policy.user(&a.login).is_allowed(a.admin),
        });
    }

    ui.set_other_users(ModelRc::new(VecModel::from(rows)));
    ui.set_can_manage_users(actor_is_admin);
}

fn delete_dialog_texts(lang: &str, name: &str) -> (String, String, String) {
    let title = favor_config::i18n::pick_in(
        lang,
        "Удалить пользователя «{name}»?",
        "Remove user \"{name}\"?",
        "Видалити користувача «{name}»?",
    )
    .replace("{name}", name);
    let body = favor_config::i18n::pick_in(
        lang,
        "Учётная запись исчезнет из списка пользователей и с экрана входа.",
        "This account will be removed from the user list and the sign-in screen.",
        "Обліковий запис зникне зі списку користувачів і з екрана входу.",
    )
    .to_string();
    let files_hint = favor_config::i18n::pick_in(
        lang,
        "Удалить домашнюю папку и все личные файлы пользователя. Это действие нельзя отменить.",
        "Delete their home folder and all personal files. This cannot be undone.",
        "Видалити домашню теку та всі особисті файли користувача. Цю дію не можна скасувати.",
    )
    .to_string();
    (title, body, files_hint)
}

pub fn relabel(ui: &SettingsWindow, lang: &str) {
    if ui.get_del_user_open() {
        let name = ui.get_del_user_name().to_string();
        let (title, body, hint) = delete_dialog_texts(lang, &name);
        ui.set_del_user_title(title.into());
        ui.set_del_user_body(body.into());
        ui.set_del_user_files_hint(hint.into());
    }
}

fn block_reason_message(reason: DeleteBlockReason) -> String {
    let pick = favor_config::i18n::pick;
    match reason {
        DeleteBlockReason::NotAuthorized => pick(
            "Удалять пользователей может только администратор.",
            "Only an administrator can remove users.",
            "Видаляти користувачів може лише адміністратор.",
        ),
        DeleteBlockReason::CannotDeleteSelf => pick(
            "Нельзя удалить текущего пользователя.",
            "You cannot remove the currently signed-in user.",
            "Не можна видалити поточного користувача.",
        ),
        DeleteBlockReason::CannotDeleteLastAdmin => pick(
            "Нельзя удалить последнего администратора.",
            "You cannot remove the last administrator.",
            "Не можна видалити останнього адміністратора.",
        ),
        DeleteBlockReason::CannotDeletePrimary => pick(
            "Основную учётную запись системы нельзя удалить.",
            "The primary system account cannot be removed.",
            "Основний обліковий запис системи не можна видалити.",
        ),
        DeleteBlockReason::NotFound => pick(
            "Пользователь не найден.",
            "User not found.",
            "Користувача не знайдено.",
        ),
    }
    .to_string()
}

/// Writes `users` into `<etc_dir>/{passwd,group,shadow}` preserving existing home directories.
fn sync_etc_accounts(root: &Path, etc_dir: &Path, list: &[Account]) -> Result<(), String> {
    let passwd_path = etc_dir.join("passwd");
    if !passwd_path.exists() {
        return Ok(());
    }
    let group_path = etc_dir.join("group");
    let shadow_path = etc_dir.join("shadow");
    let passwd = fs::read_to_string(&passwd_path).map_err(|e| format!("/etc/passwd: {e}"))?;
    let group = fs::read_to_string(&group_path).unwrap_or_default();
    let shadow = fs::read_to_string(&shadow_path).unwrap_or_default();
    let existing_entries = users::parse_passwd(&passwd);

    let home_fn = |u: &Account| -> String {
        if let Some(e) = existing_entries.iter().find(|e| e.login == u.login) {
            if !e.home.is_empty() {
                return e.home.clone();
            }
        }
        if !u.home_dir.trim().is_empty() {
            let safe = users::safe_path_component(&u.home_dir);
            if !safe.is_empty() {
                let real = root.join("drive_c/Users").join(&safe);
                let linux = Path::new("/home").join(&safe);
                return if linux.exists() {
                    linux.to_string_lossy().into_owned()
                } else {
                    real.to_string_lossy().into_owned()
                };
            }
        }
        favor_sysroot::accounts::extra_home(root, u)
    };

    let (p, g, s) = favor_sysroot::accounts::rewrite_extra(&passwd, &group, &shadow, list, &home_fn);
    if p != passwd {
        fs::write(&passwd_path, p).map_err(|e| format!("/etc/passwd: {e}"))?;
    }
    if group_path.exists() && g != group {
        fs::write(&group_path, g).map_err(|e| format!("/etc/group: {e}"))?;
    }
    if shadow_path.exists() && s != shadow {
        fs::write(&shadow_path, s).map_err(|e| format!("/etc/shadow: {e}"))?;
    }
    Ok(())
}

/// Resolves safe home directory paths under `<root>/drive_c/Users/` to delete for `gone`.
fn home_dirs_to_delete(
    root: &Path,
    pw_entries: &[users::PasswdEntry],
    gone: Option<&Account>,
    login: &str,
    protected_home: Option<&Path>,
) -> Vec<PathBuf> {
    let users_root = root.join("drive_c").join("Users");
    let mut names: Vec<String> = Vec::new();
    let mut push_name = |raw: &str| {
        let safe = users::safe_path_component(raw);
        if !safe.is_empty()
            && !matches!(safe.as_str(), "Public" | "Default" | "All Users")
            && !names.iter().any(|n| n == &safe)
        {
            names.push(safe);
        }
    };

    if let Some(a) = gone {
        if !a.home_dir.trim().is_empty() {
            push_name(&a.home_dir);
        }
        push_name(&a.name);
    }
    if let Some(entry) = pw_entries.iter().find(|e| e.login == login) {
        let hp = Path::new(&entry.home);
        if let Some(folder) = hp.file_name().and_then(|s| s.to_str()) {
            if hp.parent().is_some_and(|p| p == Path::new("/home") || p.ends_with("Users")) {
                push_name(folder);
            }
        }
    }

    let protected_canon = protected_home.and_then(|p| fs::canonicalize(p).ok());
    let mut paths = Vec::new();
    for dir in names {
        let candidate = users_root.join(&dir);
        if !candidate.is_dir() || candidate.parent() != Some(users_root.as_path()) {
            continue;
        }
        if let (Some(ref prot), Ok(cand_canon)) = (&protected_canon, fs::canonicalize(&candidate)) {
            if &cand_canon == prot {
                continue;
            }
        }
        paths.push(candidate);
    }
    paths
}

/// Removes `login` from `system/users.toml`, updates `<etc_dir>/{passwd,group,shadow}` when
/// present, removes their per-user avatar folder, and optionally deletes their home directory.
pub fn remove_user_in(
    root: &Path,
    etc_dir: Option<&Path>,
    login: &str,
    delete_files: bool,
) -> Result<(), String> {
    let pick = favor_config::i18n::pick;
    let login = login.trim();
    if login.is_empty() {
        return Err(block_reason_message(DeleteBlockReason::NotFound));
    }

    let mut list = users::load(root);
    let current = users::session_login(root);
    let passwd = etc_dir
        .and_then(|d| fs::read_to_string(d.join("passwd")).ok())
        .unwrap_or_default();
    let group = etc_dir
        .and_then(|d| fs::read_to_string(d.join("group")).ok())
        .unwrap_or_default();
    let install = fs::read_to_string(root.join("system").join("favor-install.toml")).unwrap_or_default();
    let install_user = account::read_key(&install, "user");
    let primary_login = users::primary_login_from(&passwd, install_user.as_deref());

    let (actor_login, actor_is_admin) = match &current {
        Some(l) => {
            let admin = list
                .iter()
                .find(|a| &a.login == l)
                .map(|a| a.admin)
                .unwrap_or_else(|| {
                    users::parse_group_members(&group, &["wheel", "sudo"])
                        .iter()
                        .any(|m| m == l)
                });
            (l.clone(), admin)
        }
        None => (primary_login.clone(), true),
    };

    let summaries = users::users_from_system(&passwd, &group, &list, &primary_login);
    if let Err(reason) = users::can_delete_user(&summaries, &actor_login, actor_is_admin, login) {
        return Err(block_reason_message(reason));
    }

    let pw_entries = users::parse_passwd(&passwd);
    let actor_home = passwd_home_for(&pw_entries, &actor_login);

    let prev_list = list.clone();
    let pos = list.iter().position(|a| a.login == login);
    let gone = pos.map(|i| list.remove(i));
    let homes = home_dirs_to_delete(root, &pw_entries, gone.as_ref(), login, actor_home.as_deref());

    if gone.is_some() {
        users::save(root, &list).map_err(|e| {
            format!(
                "{}: {e}",
                pick(
                    "Не удалось сохранить список пользователей",
                    "Could not save the user list",
                    "Не вдалося зберегти список користувачів",
                )
            )
        })?;
    }

    if let Some(etc) = etc_dir {
        if let Err(err) = sync_etc_accounts(root, etc, &list) {
            // Roll back users.toml if system account files could not be updated.
            if gone.is_some() {
                let _ = users::save(root, &prev_list);
            }
            return Err(format!(
                "{}: {err}",
                pick(
                    "Не удалось обновить системные учётные записи",
                    "Could not update system accounts",
                    "Не вдалося оновити системні облікові записи",
                )
            ));
        }
    }

    favor_bio::forget(root, login);

    // Remove the deleted user's per-account avatar directory (`<root>/users/<login>`).
    let safe_login = users::safe_path_component(login);
    if !safe_login.is_empty() {
        let _ = fs::remove_file(root.join("system").join(format!("new-account-{safe_login}")));
        let avatar_dir = root.join("users").join(&safe_login);
        if avatar_dir.is_dir() && avatar_dir.parent() == Some(root.join("users").as_path()) {
            let _ = fs::remove_dir_all(&avatar_dir);
        }
    }

    // Ensure session-user cannot point at a deleted account.
    if current.as_deref() == Some(login) {
        let _ = users::set_session_login(root, None);
    }

    if delete_files {
        for home in homes {
            if let Err(e) = fs::remove_dir_all(&home) {
                return Err(format!(
                    "{}: {e}",
                    pick(
                        "Пользователь удалён, но не удалось удалить его файлы",
                        "User removed, but could not delete their files",
                        "Користувача видалено, але не вдалося видалити його файли",
                    )
                ));
            }
        }
    }

    Ok(())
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
        return Err(pick(
            "Пароль слишком короткий (минимум 4 символа).",
            "The password is too short (at least 4 characters).",
            "Пароль закороткий (мінімум 4 символи).",
        )
        .into());
    }
    let mut list = users::load(root);
    let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let taken: Vec<String> = passwd
        .lines()
        .filter_map(|l| l.split(':').next().map(str::to_string))
        .chain(list.iter().map(|a| a.login.clone()))
        .collect();
    let primary_name = primary_display_name(root);
    if list.iter().any(|a| a.name.eq_ignore_ascii_case(&name))
        || primary_name.eq_ignore_ascii_case(&name)
    {
        return Err(pick(
            "Пользователь с таким именем уже есть.",
            "There already is a person with this name.",
            "Користувач із таким ім'ям уже є.",
        )
        .into());
    }
    let login = users::login_from_name(&name, &taken, "user");
    let uid = users::next_uid(&list, &passwd);
    let dir = users::safe_path_component(&name);
    let home_dir = if dir.is_empty() { login.clone() } else { dir };
    let mark = root.join("system").join(format!("new-account-{}", users::safe_path_component(&login)));
    list.push(Account {
        login,
        name,
        uid,
        admin: ui.get_add_user_admin(),
        password_hash: if p1.is_empty() { String::new() } else { auth::hash_password(&p1) },
        linux_hash: if p1.is_empty() { String::new() } else { auth::linux_crypt(&p1).unwrap_or_default() },
        live_avatar: (uid as i32) % 10,
        avatar: String::new(),
        home_dir,
    });
    users::save(root, &list).map_err(|e| e.to_string())?;
    if let Some(etc) = system_etc_dir() {
        sync_etc_accounts(root, etc, &list)?;
    }
    // Their first sign-in opens the welcome window.
    let _ = fs::write(mark, "");
    Ok(())
}

/// The person at this desktop: (login, is administrator).
fn actor(root: &Path) -> (String, bool) {
    let primary = users::primary_login(root);
    let Some(login) = users::session_login(root) else { return (primary, true) };
    let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let group = fs::read_to_string("/etc/group").unwrap_or_default();
    let admin = users::users_from_system(&passwd, &group, &users::load(root), &primary)
        .into_iter()
        .find(|u| u.login == login)
        .is_some_and(|u| u.admin);
    (login, admin)
}

/// Is the person of this session an administrator?
pub(crate) fn is_admin(root: &Path) -> bool {
    actor(root).1
}

/// What a switch of "Run as administrator" does to a person's policy. `Err` = not theirs to change.
/// The bool: the change makes the policy weaker and has to be confirmed with the password.
pub fn admin_policy_change(cur: &UserPolicy, is_admin: bool, what: &str, value: bool) -> Result<(UserPolicy, bool), ()> {
    let mut next = cur.clone();
    match what {
        // The right itself is given and taken by administrators only.
        "allowed" if is_admin => next.allowed = Some(value),
        "confirm" if cur.is_allowed(is_admin) => next.confirm = value,
        "password" if cur.is_allowed(is_admin) => next.ask_password = value,
        _ => return Err(()),
    }
    let weaker = (cur.confirm && !next.confirm) || (cur.ask_password && !next.ask_password);
    Ok((next, weaker))
}

fn wire_admin_policy(ui: &SettingsWindow, root: &Path) {
    {
        let weak = ui.as_weak();
        let root = root.to_path_buf();
        ui.on_admin_set(move |what, value| {
            let Some(ui) = weak.upgrade() else { return };
            let (login, is_admin) = actor(&root);
            let mut policy = AdminPolicy::load(&root);
            let Ok((next, weaker)) = admin_policy_change(&policy.user(&login), is_admin, what.as_str(), value) else {
                refresh(&ui, &root);
                return;
            };
            if weaker && ui.get_has_password() {
                // Fewer questions before root: the person confirms it with their password first.
                let (weak, root) = (ui.as_weak(), root.clone());
                std::thread::spawn(move || {
                    let ok = std::process::Command::new("favor-admin").arg("authorize").status().is_ok_and(|s| s.success());
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        if ok {
                            let mut policy = AdminPolicy::load(&root);
                            policy.set_user(&login, next);
                            if let Err(e) = policy.save(&root) {
                                ui.set_users_message(e.to_string().into());
                            }
                        }
                        refresh(&ui, &root);
                    });
                });
                return;
            }
            policy.set_user(&login, next);
            if let Err(e) = policy.save(&root) {
                ui.set_users_message(e.to_string().into());
            }
            refresh(&ui, &root);
        });
    }
    {
        let weak = ui.as_weak();
        let root = root.to_path_buf();
        ui.on_other_admin_set(move |idx, value| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(user) = ui.get_other_users().row_data(idx.max(0) as usize) else { return };
            if actor(&root).1 && !user.login.is_empty() {
                let mut policy = AdminPolicy::load(&root);
                let mut p = policy.user(user.login.as_str());
                p.allowed = Some(value);
                policy.set_user(user.login.as_str(), p);
                if let Err(e) = policy.save(&root) {
                    ui.set_users_message(e.to_string().into());
                }
            }
            refresh(&ui, &root);
        });
    }
}

pub fn wire(ui: &SettingsWindow, root: &Path) {
    refresh(ui, root);
    wire_admin_policy(ui, root);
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
        ui.on_ask_remove_user(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let model = ui.get_other_users();
            let Some(user) = model.row_data(idx.max(0) as usize) else { return };
            if !user.removable || !ui.get_can_manage_users() {
                return;
            }
            let lang = favor_ui::language_code(ui.get_language());
            let (title, body, hint) = delete_dialog_texts(lang, user.name.as_str());
            ui.set_del_user_login(user.login);
            ui.set_del_user_name(user.name);
            ui.set_del_user_initial(user.initial);
            ui.set_del_user_avatar(user.avatar);
            ui.set_del_user_live_avatar(user.live_avatar);
            ui.set_del_user_admin(user.admin);
            ui.set_del_user_delete_files(false);
            ui.set_del_user_title(title.into());
            ui.set_del_user_body(body.into());
            ui.set_del_user_files_hint(hint.into());
            ui.set_users_message(SharedString::default());
            ui.set_del_user_open(true);
        });
    }
    {
        let weak = ui.as_weak();
        let root = root.to_path_buf();
        ui.on_remove_user(move |login, delete_files| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_del_user_open(false);
            match remove_user_in(&root, system_etc_dir(), &login, delete_files) {
                Ok(()) => ui.set_users_message(SharedString::default()),
                Err(e) => ui.set_users_message(e.into()),
            }
            refresh(&ui, &root);
        });
    }
}

/// Sample other users for `--screenshots` visual verification.
pub fn demo_data(ui: &SettingsWindow, lang: &str) {
    let avatar = account::avatar_sources(Path::new("/nonexistent"), "nobody")
        .into_iter()
        .nth(2)
        .and_then(|p| account::load_avatar_image(&p, 84))
        .unwrap_or_default();
    ui.set_user_login("alex".into());
    ui.set_user_is_admin(true);
    account::relabel(ui, lang);
    ui.set_can_manage_users(true);
    ui.set_other_users(ModelRc::new(VecModel::from(vec![
        OtherUser {
            login: "anna".into(),
            name: "Анна".into(),
            initial: "А".into(),
            avatar,
            live_avatar: -1,
            admin: true,
            removable: true,
            may_admin: false,
        },
        OtherUser {
            login: "ivan".into(),
            name: "Иван".into(),
            initial: "И".into(),
            avatar: Image::default(),
            live_avatar: 3,
            admin: false,
            removable: true,
            may_admin: false,
        },
    ])));
}

/// Opens the delete confirmation dialog on demo data for screenshot verification.
pub fn demo_delete_dialog(ui: &SettingsWindow, lang: &str) {
    let model = ui.get_other_users();
    let Some(user) = model.row_data(0) else { return };
    let (title, body, hint) = delete_dialog_texts(lang, user.name.as_str());
    ui.set_del_user_login(user.login);
    ui.set_del_user_name(user.name);
    ui.set_del_user_initial(user.initial);
    ui.set_del_user_avatar(user.avatar);
    ui.set_del_user_live_avatar(user.live_avatar);
    ui.set_del_user_admin(user.admin);
    ui.set_del_user_delete_files(true);
    ui.set_del_user_title(title.into());
    ui.set_del_user_body(body.into());
    ui.set_del_user_files_hint(hint.into());
    ui.set_del_user_open(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_fixture() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let etc = root.join("etc");
        fs::create_dir_all(root.join("system")).unwrap();
        fs::create_dir_all(&etc).unwrap();
        fs::write(root.join("system/favor-install.toml"), "user = \"Alex\"\n").unwrap();
        fs::write(
            etc.join("passwd"),
            "root:x:0:0:root:/root:/usr/bin/bash\nalex:x:1000:1000:Alex:/home/Alex:/usr/bin/bash\nanna:x:1001:1001:Анна:/home/Анна:/usr/bin/bash\nivan:x:1002:1002:Иван:/home/Иван:/usr/bin/bash\n",
        )
        .unwrap();
        fs::write(
            etc.join("group"),
            "root:x:0:\nwheel:x:10:alex,anna\naudio:x:29:alex,anna,ivan\nvideo:x:44:alex,anna,ivan\ninput:x:104:alex,anna,ivan\nrender:x:105:alex,anna,ivan\nalex:x:1000:\nanna:x:1001:\nivan:x:1002:\n",
        )
        .unwrap();
        fs::write(
            etc.join("shadow"),
            "root:*:19000:0:99999:7:::\nalex:*:19000:0:99999:7:::\nanna:*:19000:0:99999:7:::\nivan:*:19000:0:99999:7:::\n",
        )
        .unwrap();
        users::save(
            root,
            &[
                Account {
                    login: "anna".into(),
                    name: "Анна Смирнова".into(),
                    uid: 1001,
                    admin: true,
                    home_dir: "Анна".into(),
                    ..Default::default()
                },
                Account {
                    login: "ivan".into(),
                    name: "Иван".into(),
                    uid: 1002,
                    admin: false,
                    home_dir: "Иван".into(),
                    ..Default::default()
                },
            ],
        )
        .unwrap();
        fs::create_dir_all(root.join("drive_c/Users/Alex")).unwrap();
        fs::create_dir_all(root.join("drive_c/Users/Анна")).unwrap();
        fs::create_dir_all(root.join("drive_c/Users/Иван")).unwrap();
        fs::create_dir_all(root.join("users/anna")).unwrap();
        fs::write(root.join("users/anna/avatar.png"), b"png").unwrap();
        (d, etc)
    }

    #[test]
    fn remove_user_updates_users_toml_etc_avatar_and_optional_home() {
        let (d, etc) = setup_fixture();
        let root = d.path();

        // Remove anna WITH delete_files: removes from users.toml, /etc/*, avatar dir, and renamed home dir "Анна".
        remove_user_in(root, Some(&etc), "anna", true).unwrap();
        let remaining = users::load(root);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].login, "ivan");
        assert!(!root.join("users/anna").exists());
        assert!(!root.join("drive_c/Users/Анна").exists());
        assert!(root.join("drive_c/Users/Alex").is_dir());
        let pw = fs::read_to_string(etc.join("passwd")).unwrap();
        assert!(!pw.contains("anna:"));
        assert!(pw.contains("ivan:"));
        let gr = fs::read_to_string(etc.join("group")).unwrap();
        assert!(!gr.contains("anna"));
        let sh = fs::read_to_string(etc.join("shadow")).unwrap();
        assert!(!sh.contains("anna:"));

        // Remove ivan WITHOUT delete_files: removes account, keeps home dir.
        remove_user_in(root, Some(&etc), "ivan", false).unwrap();
        assert!(users::load(root).is_empty());
        assert!(root.join("drive_c/Users/Иван").is_dir());
    }

    #[test]
    fn remove_user_rejects_self_primary_and_non_admin() {
        let (d, etc) = setup_fixture();
        let root = d.path();

        // Primary admin cannot delete themselves.
        assert!(remove_user_in(root, Some(&etc), "alex", false).is_err());

        // Non-admin (ivan) cannot delete anna.
        users::set_session_login(root, Some("ivan")).unwrap();
        assert!(remove_user_in(root, Some(&etc), "anna", false).is_err());
        assert_eq!(users::load(root).len(), 2);

        // Added admin (anna) cannot delete self or primary (alex), but CAN delete ivan.
        users::set_session_login(root, Some("anna")).unwrap();
        assert!(remove_user_in(root, Some(&etc), "anna", false).is_err());
        assert!(remove_user_in(root, Some(&etc), "alex", false).is_err());
        assert!(remove_user_in(root, Some(&etc), "ivan", false).is_ok());
        assert_eq!(users::load(root).len(), 1);
    }
}

#[cfg(test)]
mod admin_policy_tests {
    use super::*;

    #[test]
    fn only_administrators_give_the_right_and_weaker_needs_the_password() {
        let d = UserPolicy::default();
        // A standard person cannot give themselves the right, nor touch the questions.
        assert!(admin_policy_change(&d, false, "allowed", true).is_err());
        assert!(admin_policy_change(&d, false, "confirm", false).is_err());
        // An administrator: switching a question off is "weaker", switching on is not.
        let (p, weaker) = admin_policy_change(&d, true, "password", false).unwrap();
        assert!(!p.ask_password && weaker);
        let (p2, weaker) = admin_policy_change(&p, true, "password", true).unwrap();
        assert!(p2.ask_password && !weaker);
        let (_, weaker) = admin_policy_change(&d, true, "confirm", false).unwrap();
        assert!(weaker);
        // A standard person an administrator gave the right to sets their own questions.
        let given = UserPolicy { allowed: Some(true), ..Default::default() };
        assert!(admin_policy_change(&given, false, "confirm", false).is_ok());
        assert!(admin_policy_change(&given, false, "allowed", false).is_err());
        assert!(admin_policy_change(&d, true, "nonsense", true).is_err());
    }
}
