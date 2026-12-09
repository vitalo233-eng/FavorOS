# 50 — Settings → Users: delete other users, their avatars, renaming

## Как сейчас (реальный ПК, пользователь — администратор)
1. Удалить другого пользователя не получается.
2. В списке других пользователей не показываются их аватарки.
3. Смена имени пользователя не сохраняется: после выхода из сеанса возвращается старое имя.

## Что сделать
- Разобраться в `crates/favor-settings/src/users.rs`, `account.rs`, UI в `settings.slint`, и как
  система хранит пользователей (`/etc/passwd`, `favor.toml` `session.user_name`, аватар
  `system/avatar.png` — он один на систему?), как привилегированные действия выполняются
  (помощник/pkexec/sudo — как другие системные настройки в favor-settings).
- Удаление: подтверждение (диалог с именем, опция «удалить домашнюю папку»), нельзя удалить
  себя и последнего администратора; после удаления пользователь исчезает из списка и с экрана
  входа. Ошибка — понятным сообщением.
- Аватарки: у каждого пользователя своя (хранить по пользователю, например
  `<favor_root>/users/<login>/avatar.png` или `~/.face`, с совместимостью со старым
  `system/avatar.png` для текущего пользователя); список пользователей и экран входа
  показывают их.
- Имя: «Имя» (отображаемое, GECOS/`user_name`) сохраняется туда, откуда его читают экран
  блокировки/входа и приветствие, и не перезаписывается при входе. Если меняется логин —
  `usermod -l` + перенос домашней папки, либо (если это слишком рискованно) менять только
  отображаемое имя и явно это показать в UI.
- Тесты на чистые функции (разбор `/etc/passwd`/`/etc/group`, решение «можно ли удалить»).

## Можно менять
`crates/favor-settings/*`, `crates/favor-config/*` (поля пользователя), экран входа/блокировки в
`crates/favor-shell` (только чтение имени и аватара), `crates/favor-init` (только если имя
перезаписывается при старте сеанса).

## Проверка
- `cargo build --offline -p favor-settings`, `cargo test --offline -p favor-settings -p favor-config`.
- `--workspace` НЕ запускать.

## Отчёт исполнителя

### Что сделано
1. **Удаление других пользователей (`crates/favor-config/src/users.rs`, `crates/favor-settings/src/users.rs`, `crates/favor-settings/ui/settings.slint`)**:
   - Выявлены причины сбоя: у основного пользователя в списке `OtherUser` был пустой `login: ""`, который совпадал с начальным значением `confirm-login` в UI, из-за чего клик «Удалить» вызывал удаление с пустым логином; `users::remove` молча глотал ошибки записи и `/etc`, а баннер `users-message` отображался только при открытой форме добавления пользователя.
   - В `favor-config::users` добавлены чистые функции `parse_passwd`, `parse_group_members`, `users_from_system`, `can_delete_user` (`DeleteBlockReason`), запрещающие удаление себя, последнего администратора, основной учётной записи (uid 1000) и действия не-администратора.
   - В `favor-settings/src/users.rs` реализовано удаление `remove_user_in` с проверкой `can_delete_user`, обновлением `system/users.toml`, синхронизацией `/etc/{passwd,group,shadow}` через `favor_sysroot::accounts::rewrite_extra` (с откатом `users.toml` при ошибке записи `/etc`), удалением `<favor_root>/users/<login>` и безопасным опциональным удалением домашней папки; ошибки выводятся в заметном баннере независимо от формы добавления.
   - В `settings.slint` добавлен модальный диалог подтверждения удаления с карточкой пользователя (аватар, имя, `@login`, роль), предупреждением и переключателем «Также удалить файлы» (с подсказкой о необратимости).

2. **Персональные аватарки пользователей (`crates/favor-config/src/users.rs`, `crates/favor-settings/src/{account.rs,users.rs,main.rs}`, `crates/favor-settings/ui/settings.slint`, `crates/favor-shell/src/lock.rs`, `crates/favor-shell/ui/lock.slint`)**:
   - Добавлено хранение аватаров по пользователям в `<favor_root>/users/<login>/avatar.png` с поддержкой `~/.face` и совместимым откатом на старый `<favor_root>/system/avatar.png` только для основного пользователя (чтобы аватар основного пользователя не подставлялся чужим аккаунтам).
   - Исправлено значение по умолчанию `primary_live_avatar` (`-1` вместо `0`) и добавлена синхронизация `live_avatar` в `users.toml` при изменении в настройках (`account::sync_live_avatar`).
   - В `OtherUser` (`settings.slint`) и `LockUser` (`lock.slint`) добавлены поля `avatar` и `live-avatar`; теперь аватарки других пользователей отображаются как в «Настройки → Пользователи → Другие пользователи», так и на экране блокировки/входа (и в списке снизу слева, и в основном круге выбранного пользователя).

3. **Сохранение смены имени пользователя (`crates/favor-settings/src/{account.rs,main.rs}`, `crates/favor-settings/ui/settings.slint`, `crates/favor-shell/src/lock.rs`, `crates/favor-init/src/main.rs`)**:
   - Выявлены причины отката имени: `on_save_names` сохранял `session.user_name` в файл и сразу вызывал `ui.invoke_changed()`, который перезаписывал `favor.toml` устаревшим `Settings` в памяти; для добавленных пользователей не обновлялся `Account.name` в `users.toml`; для основного пользователя не обновлялись `primary_stash` и `display_name`.
   - `account::wire` теперь работает с общим `Rc<RefCell<Settings>>`; `save_account_names` сохраняет отображаемое имя в `favor.toml` (`session.user_name`), `users.toml` (`Account.name` с сохранением `home_dir`, либо `primary_stash`), `favor-install.toml` (`display_name`, не трогая `user`) и GECOS в `/etc/passwd`.
   - В UI явно показано, что меняется только отображаемое имя, а системный логин `@login` и домашняя папка остаются прежними; отображается статус сохранения.
   - В `favor-shell/src/lock.rs` (`load_install_user_name`) приоритетно читается `display_name`.
   - В `favor-init/src/main.rs` при старте системы применяется `display_name` в GECOS uid 1000, а `HOME` в `favor_session_env` привязывается к `home_dir` / `favor-install.toml` `user`, чтобы переименование не ломало домашнюю папку.

4. **Тесты**:
   - `favor-config`: `parses_passwd_and_groups_and_rewrites_gecos`, `deletion_policy_blocks_self_primary_non_admin_and_last_admin`, `per_user_avatar_resolution_and_legacy_fallback`.
   - `favor-settings`: `rename_persists_for_primary_and_extra_without_changing_login`, `per_user_avatars_stay_isolated`, `remove_user_updates_users_toml_etc_avatar_and_optional_home`, `remove_user_rejects_self_primary_and_non_admin`, а также проверка переводов `translations_match_slint_ui`.
   - `favor-shell`: `lock_accounts_reads_display_name_and_per_user_avatars`.

### Что не сделано
- Проверка на реальном ПК/ВМ с живым перезапуском сеанса и экраном входа, а также полный прогон `--workspace` (оставлены проверяющему на сборочном ПК согласно правилам).

### Команды проверки
- `cargo build --offline -p favor-settings` — успешно (0 предупреждений).
- `cargo test --offline -p favor-settings -p favor-config` — успешно (`favor-config`: 22 passed + 1 doc-test; `favor-settings`: 23 passed, 1 ignored `render_docs_screenshots`).
- `cargo test --offline -p favor-shell lock::tests` — успешно (5 passed).
- `cargo check --offline -p favor-init` — успешно (0 предупреждений).
- `cargo clippy --offline -p favor-config --tests`, `cargo clippy --offline -p favor-settings --tests`, `cargo clippy --offline -p favor-shell --lib --tests` — в изменённых файлах 0 предупреждений.

### Вопросы
- Нет. Выбран безопасный вариант для смены имени — изменяется только отображаемое имя (GECOS / `session.user_name` / `display_name`), без переименования Linux-логина и домашней папки, о чём явно сообщается под полем ввода в UI.
