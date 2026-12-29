//! The window of `first_start`: a program from elsewhere is about to run for the first time.
//! It opens at once; the check of the signature and the question to the network whether the
//! certificate is revoked fill it in as they come.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use favor_authenticode::{Revocation, Verdict, Why};
use favor_config::i18n::pick;
use favor_config::tr;

use crate::first_start::{Admin, News};
use favor_fileops::trust::{self, Origin, Signature};

/// An answer sooner than this was meant for the window before.
const SETTLE: Duration = Duration::from_millis(600);

/// What is known without the check.
#[derive(Debug, Clone)]
pub(crate) struct Facts {
    pub name: String,
    pub size: u64,
    pub from: Origin,
    /// The command of a shortcut.
    pub runs: String,
    pub installer: bool,
    /// The person blocked another file that had this name.
    pub blocked_before: bool,
    /// Does it want to change the system, and is this window about that alone?
    pub admin: Admin,
}

/// What the check has said so far.
pub(crate) enum State {
    Reading(u64),
    Failed,
    /// SHA-256; `None` for a kind of file without a check.
    Checked(String, Option<Verdict>, Option<Revocation>),
}

impl State {
    pub(crate) fn from_first(first: Option<std::io::Result<(String, Option<Verdict>)>>) -> Self {
        match first {
            None => State::Reading(0),
            Some(Err(_)) => State::Failed,
            Some(Ok((hash, v))) => State::Checked(hash, v, None),
        }
    }

    fn take(&mut self, n: News) {
        match n {
            News::Read(b) => {
                if let State::Reading(r) = self {
                    *r = b;
                }
            }
            News::Checked(r) => *self = State::from_first(Some(r)),
            News::Revocation(r) => {
                if let State::Checked(_, _, rev) = self {
                    *rev = Some(r);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Checking,
    /// The publisher is confirmed.
    Known,
    Unknown,
    /// Damaged, changed or revoked.
    Serious,
}

/// What the window says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    pub level: Level,
    pub publisher: String,
    pub signature: String,
    pub note: String,
    pub can_start: bool,
}

pub(crate) fn view(facts: &Facts, state: &State) -> View {
    let mut v = of_state(facts, state);
    if facts.blocked_before && v.level != Level::Checking {
        let before = pick(
            "Прежний файл с этим именем вы заблокировали. Это другой файл.",
            "You blocked the former file with this name. This is another file.",
            "Попередній файл із цим іменем ви заблокували. Це інший файл.",
        );
        v.note = format!("{before} {}", v.note).trim().to_string();
    }
    v
}

fn of_state(facts: &Facts, state: &State) -> View {
    let unconfirmed = || pick("Не подтверждён", "Not confirmed", "Не підтверджено").to_string();
    let make = |level, publisher: String, signature: &str, note: &str| View { level, publisher, signature: signature.into(), note: note.into(), can_start: true };
    let (verdict, revocation) = match state {
        State::Reading(_) => {
            return View {
                can_start: false,
                ..make(Level::Checking, "…".into(), pick("Проверяется…", "Checking…", "Перевіряється…"), "")
            }
        }
        State::Failed => {
            return View {
                can_start: false,
                ..make(
                    Level::Serious,
                    unconfirmed(),
                    pick("Не удалось проверить", "Could not be checked", "Не вдалося перевірити"),
                    pick("Файл не читается. Скачайте его заново.", "The file cannot be read. Download it again.", "Файл не читається. Завантажте його знову."),
                )
            }
        }
        State::Checked(_, v, r) => (v, *r),
    };
    let unknown = || pick("Неизвестен", "Unknown", "Невідомий").to_string();
    if !facts.runs.is_empty() {
        return make(
            Level::Unknown,
            unknown(),
            pick("Нет", "Not signed", "Немає"),
            pick(
                "Это ярлык: он выполнит команду, показанную выше. Продолжайте, если знаете, что она делает.",
                "This is a shortcut: it runs the command shown above. Continue if you know what it does.",
                "Це ярлик: він виконає команду, показану вище. Продовжуйте, якщо знаєте, що вона робить.",
            ),
        );
    }
    let signed = match verdict {
        None => {
            return make(
                Level::Unknown,
                unconfirmed(),
                pick("Не проверялась", "Not checked", "Не перевірявся"),
                pick(
                    "Подписи пакетов этого вида FavorOS пока не проверяет. Продолжайте, если доверяете источнику файла.",
                    "FavorOS does not check signatures of packages of this kind yet. Continue if you trust the source of the file.",
                    "Підписи пакетів цього виду FavorOS поки не перевіряє. Продовжуйте, якщо довіряєте джерелу файлу.",
                ),
            )
        }
        Some(Verdict::Unsigned) => {
            return make(
                Level::Unknown,
                unknown(),
                pick("Нет", "Not signed", "Немає"),
                pick(
                    "Файл не подписан, поэтому узнать, кто его сделал, нельзя. Продолжайте, если доверяете источнику файла.",
                    "The file is not signed, so there is no telling who made it. Continue if you trust the source of the file.",
                    "Файл не підписано, тому дізнатися, хто його зробив, не можна. Продовжуйте, якщо довіряєте джерелу файлу.",
                ),
            )
        }
        Some(Verdict::Broken) => {
            return make(
                Level::Serious,
                unconfirmed(),
                pick("Не совпадает с файлом", "Does not match the file", "Не збігається з файлом"),
                pick(
                    "Файл изменился после того, как его подписали: он повреждён или его подменили. Лучше скачать его заново с сайта разработчика.",
                    "The file has changed since it was signed: it is damaged or was tampered with. It is better to download it again from the developer's site.",
                    "Файл змінився після того, як його підписали: він пошкоджений або його підмінили. Краще завантажити його знову із сайту розробника.",
                ),
            )
        }
        Some(Verdict::Signed(s)) => s,
    };
    if let Some(why) = signed.problem {
        return make(
            Level::Unknown,
            unconfirmed(),
            match why {
                Why::Expired => pick("Срок сертификата истёк", "The certificate has expired", "Строк дії сертифіката минув"),
                Why::UnknownRoot => pick("Сертификат от неизвестного центра", "The certificate comes from an unknown authority", "Сертифікат від невідомого центру"),
                Why::Weak => pick("Сделана устаревшим способом", "Made in an outdated way", "Зроблено застарілим способом"),
                Why::Other => pick("Сертификат не подходит для программ", "The certificate is not meant for programs", "Сертифікат не призначений для програм"),
            },
            pick(
                "Подпись есть, но подтвердить по ней издателя нельзя. Продолжайте, если доверяете источнику файла.",
                "There is a signature, but it does not confirm the publisher. Continue if you trust the source of the file.",
                "Підпис є, але підтвердити за ним видавця не можна. Продовжуйте, якщо довіряєте джерелу файлу.",
            ),
        );
    }
    let publisher = favor_fileops::scripts::visible(&signed.publisher);
    let valid = pick("Действительна", "Valid", "Дійсний");
    match revocation {
        Some(Revocation::Revoked) => make(
            Level::Serious,
            publisher,
            pick("Сертификат отозван", "The certificate was revoked", "Сертифікат відкликано"),
            pick(
                "Сертификат издателя отозван. Так делают, когда ключ попал в чужие руки или им подписали вредоносную программу. Лучше не запускать этот файл.",
                "The publisher's certificate was revoked. This is done when the key got into the wrong hands or was used to sign malware. It is better not to run this file.",
                "Сертифікат видавця відкликано. Так роблять, коли ключ потрапив у чужі руки або ним підписали шкідливу програму. Краще не запускати цей файл.",
            ),
        ),
        Some(Revocation::Unknown) => make(
            Level::Known,
            publisher,
            valid,
            pick(
                "Подпись подтверждает издателя и то, что файл не меняли. Узнать, не отозван ли сертификат, не удалось.",
                "The signature confirms the publisher and that the file was not changed. Whether the certificate was revoked could not be checked.",
                "Підпис підтверджує видавця і те, що файл не змінювали. Дізнатися, чи не відкликано сертифікат, не вдалося.",
            ),
        ),
        r => make(
            Level::Known,
            publisher,
            valid,
            if r.is_none() {
                pick(
                    "Подпись подтверждает издателя и то, что файл не меняли. Проверяется, не отозван ли сертификат…",
                    "The signature confirms the publisher and that the file was not changed. Checking whether the certificate was revoked…",
                    "Підпис підтверджує видавця і те, що файл не змінювали. Перевіряється, чи не відкликано сертифікат…",
                )
            } else {
                pick(
                    "Подпись подтверждает издателя и то, что файл не меняли.",
                    "The signature confirms the publisher and that the file was not changed.",
                    "Підпис підтверджує видавця і те, що файл не змінювали.",
                )
            },
        ),
    }
}

slint::slint! {
    component AskButton inherits Rectangle {
        in property <string> text;
        in property <bool> dark;
        in property <bool> primary;
        in property <bool> enabled: true;
        in property <bool> focused;
        in property <color> tint;
        callback clicked();
        accessible-role: button;
        accessible-label: root.text;
        accessible-enabled: root.enabled;
        accessible-action-default => { if (root.enabled) { root.clicked(); } }
        min-width: label.preferred-width + 36px;
        height: 40px;
        border-radius: 12px;
        opacity: root.enabled ? 1 : 0.45;
        background: root.primary
            ? (ta.has-hover && root.enabled ? root.tint.brighter(18%) : root.tint)
            : root.dark ? (ta.has-hover ? #FFFFFF22 : #FFFFFF12) : (ta.has-hover ? #0F172A1C : #0F172A0D);
        border-width: root.focused ? 2px : 0px;
        border-color: root.dark ? #F1F5F9 : #0F172A;
        animate background, opacity { duration: 160ms; easing: ease-out; }
        label := Text { text: root.text; font-size: 14px; font-weight: root.primary ? 700 : 500; color: root.primary ? #04111F : root.dark ? #F1F5F9 : #0F172A; horizontal-alignment: center; vertical-alignment: center; }
        ta := TouchArea { enabled: root.enabled; mouse-cursor: pointer; clicked => { root.clicked(); } }
    }

    // An action that must not catch the eye.
    component QuietButton inherits Rectangle {
        in property <string> text;
        in property <bool> dark;
        in property <bool> focused;
        callback clicked();
        accessible-role: button;
        accessible-label: root.text;
        accessible-action-default => { root.clicked(); }
        min-width: label.preferred-width + 20px;
        height: 40px;
        border-radius: 12px;
        border-width: root.focused ? 2px : 0px;
        border-color: root.dark ? #F1F5F9 : #0F172A;
        background: ta.has-hover ? (root.dark ? #FFFFFF12 : #0F172A0D) : transparent;
        animate background { duration: 160ms; easing: ease-out; }
        label := Text { text: root.text; font-size: 13px; color: root.dark ? #8E9BB3 : #64748B; horizontal-alignment: center; vertical-alignment: center; }
        ta := TouchArea { mouse-cursor: pointer; clicked => { root.clicked(); } }
    }

    component Fact inherits Rectangle {
        in property <string> label;
        in property <string> value;
        in property <bool> dark;
        in property <bool> narrow;
        in property <bool> mono;
        in property <color> dot: transparent;
        in property <bool> last;
        accessible-role: text;
        accessible-label: root.label + ": " + root.value;
        // A long value takes as many lines as it needs.
        min-height: max(words.preferred-height, title.preferred-height) + 18px + (root.narrow ? title.preferred-height + 2px : 0px);
        l := GridLayout {
            padding-top: 9px;
            padding-bottom: 9px;
            padding-left: 14px;
            padding-right: 14px;
            spacing-horizontal: 12px;
            spacing-vertical: 2px;
            title := Text { row: 0; col: 0; width: root.narrow ? root.width - 28px : 112px; text: root.label; font-size: root.narrow ? 12px : 13px; vertical-alignment: top; wrap: word-wrap; color: root.dark ? #8E9BB3 : #64748B; }
            HorizontalLayout {
                row: root.narrow ? 1 : 0;
                col: root.narrow ? 0 : 1;
                spacing: 8px;
                if root.dot != transparent: VerticalLayout {
                    padding-top: 5px;
                    alignment: start;
                    Rectangle { width: 8px; height: 8px; border-radius: 4px; background: root.dot; animate background { duration: 260ms; } }
                }
                words := Text { horizontal-stretch: 1; min-width: 0px; text: root.value; font-size: 13px; font-weight: 600; font-family: root.mono ? "monospace" : ""; wrap: word-wrap; color: root.dark ? #F1F5F9 : #0F172A; }
            }
        }
        if !root.last: Rectangle { x: 14px; y: parent.height - 1px; width: parent.width - 28px; height: 1px; background: root.dark ? #FFFFFF12 : #0F172A12; }
    }

    export component AskDialog inherits Window {
        in property <bool> dark: true;
        in property <bool> animations: true;
        in property <string> heading;
        in property <string> subtitle;
        in property <string> name-label;
        in property <string> name;
        in property <string> size-label;
        in property <string> size;
        in property <string> from-label;
        in property <string> from;
        in property <string> runs-label;
        in property <string> runs;
        in property <string> access-label;
        in property <string> access;
        // The question is whether it may change the system; the third button is "Always allow".
        in property <bool> only-admin;
        in property <string> publisher-label;
        in property <string> publisher;
        in property <string> signature-label;
        in property <string> signature;
        in property <string> note;
        // 0 checking, 1 publisher confirmed, 2 unknown, 3 serious
        in property <int> level;
        // 0…1 of the file read
        in property <float> progress;
        in property <bool> can-start;
        in property <string> start-text;
        in property <string> cancel-text;
        in property <string> block-text;
        // 0 the default button, 1 start, 2 cancel, 3 block: where the keyboard is
        in-out property <int> at;
        out property <length> wanted: col.preferred-height;
        callback agree();
        callback cancel();
        callback block();

        // Someone unknown does not get the rights with one press of Enter.
        private property <bool> cancel-first: root.level == 3 || (root.only-admin && root.level != 1);
        private property <bool> on-start: root.at == 1 || (root.at == 0 && !root.cancel-first);
        private property <color> tint: root.level == 1 ? #34D399 : root.level == 3 ? #F87171 : root.level == 2 ? #94A3B8 : #38BDF8;
        private property <bool> narrow: root.width < 420px;
        private property <bool> shown: !root.animations;

        title: root.heading;
        min-width: 300px;
        preferred-width: 480px;
        max-width: 720px;
        min-height: min(col.preferred-height, 560px);
        preferred-height: col.preferred-height;
        background: root.dark ? #0D1426 : #F7F9FD;
        init => { root.shown = true; keys.focus(); }

        Rectangle { x: -70px; y: -100px; width: 280px; height: 280px; border-radius: 140px; background: @radial-gradient(circle, root.tint.with-alpha(0.24) 0%, root.tint.with-alpha(0) 70%); }
        Rectangle { x: parent.width - 180px; y: parent.height - 160px; width: 240px; height: 240px; border-radius: 120px; background: @radial-gradient(circle, #A78BFA26 0%, #A78BFA00 70%); }

        keys := FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape || e.text == Key.Back) { root.cancel(); return accept; }
                if (e.text == Key.LeftArrow || e.text == Key.RightArrow || e.text == Key.UpArrow || e.text == Key.DownArrow) {
                    root.at = root.on-start ? 2 : 1;
                    return accept;
                }
                if (e.text == Key.Tab || e.text == Key.Backtab) {
                    // start, cancel, block, start…; never from the default button to "Block" at once
                    root.at = e.text == Key.Tab
                        ? (root.at == 0 ? (root.cancel-first ? 1 : 2) : Math.mod(root.at, 3) + 1)
                        : (root.at == 0 ? (root.cancel-first ? 1 : 2) : root.at == 1 ? 3 : root.at - 1);
                    return accept;
                }
                if ((e.text == Key.Return || e.text == " ") && !e.repeat) {
                    if (root.at == 3) { root.block(); } else if (!root.on-start) { root.cancel(); } else if (root.can-start) { root.agree(); }
                    return accept;
                }
                reject
            }
        }

        Flickable {
            width: 100%;
            height: 100%;
            content-width: root.width;
            content-height: max(root.height, col.preferred-height);
            col := VerticalLayout {
                x: 0px;
                y: root.shown ? 0px : 12px;
                width: root.width;
                height: max(root.height, self.preferred-height);
                opacity: root.shown ? 1 : 0;
                animate y { duration: root.animations ? 360ms : 0ms; easing: cubic-bezier(0.2, 0.9, 0.25, 1.1); }
                animate opacity { duration: root.animations ? 220ms : 0ms; easing: ease-out; }
                padding: root.narrow ? 18px : 24px;
                spacing: 16px;

                HorizontalLayout {
                    spacing: 14px;
                    VerticalLayout {
                        alignment: start;
                        Rectangle {
                            width: 48px;
                            height: 48px;
                            border-radius: 15px;
                            background: root.tint.with-alpha(0.16);
                            border-width: 1px;
                            border-color: root.tint.with-alpha(0.42);
                            animate background, border-color { duration: root.animations ? 260ms : 0ms; }
                            Path {
                                width: 26px;
                                height: 28px;
                                viewbox-width: 24;
                                viewbox-height: 26;
                                stroke: root.tint;
                                stroke-width: 2px;
                                stroke-line-cap: round;
                                stroke-line-join: round;
                                commands: root.level == 1
                                    ? "M12 2 L21 5.5 V12 C21 18 17 22 12 24 C7 22 3 18 3 12 V5.5 Z M8 12.8 L11 15.8 L16.2 9.8"
                                    : root.level == 3
                                    ? "M12 2 L21 5.5 V12 C21 18 17 22 12 24 C7 22 3 18 3 12 V5.5 Z M12 8 V13.5 M12 17.2 V17.4"
                                    : root.level == 2
                                    ? "M12 2 L21 5.5 V12 C21 18 17 22 12 24 C7 22 3 18 3 12 V5.5 Z M9.4 10 C9.4 6.8 14.6 6.8 14.6 10 C14.6 12 12 11.8 12 14 M12 17.6 V17.8"
                                    : "M12 2 L21 5.5 V12 C21 18 17 22 12 24 C7 22 3 18 3 12 V5.5 Z";
                            }
                        }
                    }
                    VerticalLayout {
                        horizontal-stretch: 1;
                        spacing: 4px;
                        Text { text: root.heading; font-size: 18px; font-weight: 700; wrap: word-wrap; color: root.dark ? #F1F5F9 : #0F172A; accessible-role: text; }
                        Text { text: root.subtitle; font-size: 13px; wrap: word-wrap; color: root.dark ? #A9B4C7 : #475569; accessible-role: text; }
                    }
                }

                Rectangle {
                    border-radius: 14px;
                    background: root.dark ? #FFFFFF0C : #FFFFFFB8;
                    border-width: 1px;
                    border-color: root.dark ? #FFFFFF14 : #0F172A14;
                    clip: true;
                    VerticalLayout {
                        Fact { label: root.name-label; value: root.name; dark: root.dark; narrow: root.narrow; }
                        // The size of a shortcut says nothing, its command does.
                        Fact { label: root.runs != "" ? root.runs-label : root.size-label; value: root.runs != "" ? root.runs : root.size; mono: root.runs != ""; dark: root.dark; narrow: root.narrow; }
                        Fact { label: root.from-label; value: root.from; dark: root.dark; narrow: root.narrow; }
                        if root.access != "": Fact { label: root.access-label; value: root.access; dark: root.dark; narrow: root.narrow; }
                        Fact { label: root.publisher-label; value: root.publisher; dark: root.dark; narrow: root.narrow; }
                        Fact { label: root.signature-label; value: root.signature; dot: root.tint; dark: root.dark; narrow: root.narrow; last: true; }
                        if root.level == 0: Rectangle {
                            height: 3px;
                            background: root.dark ? #FFFFFF14 : #0F172A14;
                            Rectangle { x: 0px; width: parent.width * clamp(root.progress, 0, 1); background: #38BDF8; animate width { duration: root.animations ? 200ms : 0ms; } }
                        }
                    }
                }

                if root.note != "": Rectangle {
                    border-radius: 12px;
                    background: root.level == 3 ? root.tint.with-alpha(root.dark ? 0.14 : 0.18) : transparent;
                    VerticalLayout {
                        padding: root.level == 3 ? 12px : 0px;
                        Text { text: root.note; font-size: 13px; wrap: word-wrap; color: root.level == 3 ? (root.dark ? #FECACA : #991B1B) : root.dark ? #A9B4C7 : #475569; accessible-role: text; }
                    }
                }

                Rectangle { vertical-stretch: 1; }

                HorizontalLayout {
                    spacing: 10px;
                    if !root.narrow: QuietButton { text: root.block-text; dark: root.dark; focused: root.at == 3; clicked => { root.block(); } }
                    if !root.narrow: Rectangle { horizontal-stretch: 1; }
                    AskButton { horizontal-stretch: root.narrow ? 1 : 0; text: root.cancel-text; dark: root.dark; primary: root.cancel-first; tint: root.dark ? #E2E8F0 : #B6C2D2; focused: root.at == 2; clicked => { root.cancel(); } }
                    AskButton { horizontal-stretch: root.narrow ? 1 : 0; text: root.start-text; dark: root.dark; primary: !root.cancel-first; tint: #38BDF8; focused: root.at == 1; enabled: root.can-start; clicked => { root.agree(); } }
                }
                if root.narrow: QuietButton { text: root.block-text; dark: root.dark; focused: root.at == 3; clicked => { root.block(); } }
            }
        }
    }

    export struct NoticeFact { label: string, value: string, }

    // Something to know or to decide about a program: see `notice`.
    export component NoticeDialog inherits Window {
        in property <bool> dark: true;
        in property <bool> animations: true;
        in property <string> heading;
        in property <string> subtitle;
        in property <[NoticeFact]> facts;
        in property <string> note;
        // 1 all is well, 2 a part does not work, 3 serious, 4 a question
        in property <int> level;
        // Empty: no such button. The secondary one is always there and closes the window.
        in property <string> primary;
        in property <string> secondary;
        in property <string> quiet;
        // Enter means the secondary button.
        in property <bool> careful;
        // 0 the default button, 1 primary, 2 secondary, 3 quiet
        in-out property <int> at;
        out property <length> wanted: col.preferred-height;
        callback chosen(int);

        private property <bool> second-first: root.careful || root.primary == "";
        private property <int> on: root.at != 0 ? root.at : root.second-first ? 2 : 1;
        private property <bool> narrow: root.width < 420px;
        // Long labels do not fit beside each other: one under another then.
        private property <bool> stacked: root.primary != "" && root.width < first.preferred-width + second.preferred-width + 2 * 36px + 10px + 2 * (root.narrow ? 18px : 24px);
        private property <bool> shown: !root.animations;
        private property <color> tint: root.level == 1 ? #34D399 : root.level == 2 ? #F59E0B : root.level == 3 ? #F87171 : #38BDF8;
        function step(to: int) -> int {
            if (to == 1 && root.primary == "") || (to == 3 && root.quiet == "") { return 2; }
            return to;
        }

        title: root.heading;
        min-width: 300px;
        preferred-width: 480px;
        max-width: 720px;
        min-height: min(col.preferred-height, 520px);
        preferred-height: col.preferred-height;
        background: root.dark ? #0D1426 : #F7F9FD;
        init => { root.shown = true; keys.focus(); }

        first := Text { visible: false; x: 0px; y: 0px; text: root.primary; font-size: 14px; font-weight: 700; }
        second := Text { visible: false; x: 0px; y: 0px; text: root.secondary; font-size: 14px; font-weight: 700; }

        Rectangle { x: -70px; y: -100px; width: 280px; height: 280px; border-radius: 140px; background: @radial-gradient(circle, root.tint.with-alpha(0.24) 0%, root.tint.with-alpha(0) 70%); }
        Rectangle { x: parent.width - 180px; y: parent.height - 160px; width: 240px; height: 240px; border-radius: 120px; background: @radial-gradient(circle, #A78BFA26 0%, #A78BFA00 70%); }

        keys := FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape || e.text == Key.Back) { root.chosen(2); return accept; }
                if (e.text == Key.Tab || e.text == Key.RightArrow || e.text == Key.DownArrow) { root.at = root.step(root.on == 1 ? 2 : root.on == 2 ? (root.quiet != "" ? 3 : 1) : 1); return accept; }
                if (e.text == Key.Backtab || e.text == Key.LeftArrow || e.text == Key.UpArrow) { root.at = root.step(root.on == 1 ? 3 : root.on == 2 ? (root.primary != "" ? 1 : 3) : 2); return accept; }
                if ((e.text == Key.Return || e.text == " ") && !e.repeat) { root.chosen(root.on); return accept; }
                reject
            }
        }

        Flickable {
            width: 100%;
            height: 100%;
            content-width: root.width;
            content-height: max(root.height, col.preferred-height);
            col := VerticalLayout {
                x: 0px;
                y: root.shown ? 0px : 12px;
                width: root.width;
                height: max(root.height, self.preferred-height);
                opacity: root.shown ? 1 : 0;
                animate y { duration: root.animations ? 360ms : 0ms; easing: cubic-bezier(0.2, 0.9, 0.25, 1.1); }
                animate opacity { duration: root.animations ? 220ms : 0ms; easing: ease-out; }
                padding: root.narrow ? 18px : 24px;
                spacing: 16px;

                HorizontalLayout {
                    spacing: 14px;
                    VerticalLayout {
                        alignment: start;
                        Rectangle {
                            width: 48px;
                            height: 48px;
                            border-radius: 15px;
                            background: root.tint.with-alpha(0.16);
                            border-width: 1px;
                            border-color: root.tint.with-alpha(0.42);
                            Path {
                                width: 26px;
                                height: 26px;
                                viewbox-width: 24;
                                viewbox-height: 24;
                                stroke: root.tint;
                                stroke-width: 2px;
                                stroke-line-cap: round;
                                stroke-line-join: round;
                                commands: root.level == 1 ? "M4 12.5 L9.5 18 L20 6.5"
                                    : root.level == 4 ? "M4 9 H15 C18.3 9 20.5 11.2 20.5 14 C20.5 16.8 18.3 19 15 19 H9 M8 4.5 L3.5 9 L8 13.5"
                                    : "M12 3 L22 20.5 H2 Z M12 10 V14.5 M12 17.4 V17.6";
                            }
                        }
                    }
                    VerticalLayout {
                        horizontal-stretch: 1;
                        spacing: 4px;
                        Text { text: root.heading; font-size: 18px; font-weight: 700; wrap: word-wrap; color: root.dark ? #F1F5F9 : #0F172A; accessible-role: text; }
                        Text { text: root.subtitle; font-size: 13px; wrap: word-wrap; color: root.dark ? #A9B4C7 : #475569; accessible-role: text; }
                    }
                }

                if root.facts.length > 0: Rectangle {
                    border-radius: 14px;
                    background: root.dark ? #FFFFFF0C : #FFFFFFB8;
                    border-width: 1px;
                    border-color: root.dark ? #FFFFFF14 : #0F172A14;
                    clip: true;
                    VerticalLayout {
                        for f[i] in root.facts: Fact { label: f.label; value: f.value; dark: root.dark; narrow: root.narrow; last: i == root.facts.length - 1; }
                    }
                }

                if root.note != "": Text { text: root.note; font-size: 13px; wrap: word-wrap; color: root.dark ? #A9B4C7 : #475569; accessible-role: text; }

                Rectangle { vertical-stretch: 1; }

                if !root.stacked: HorizontalLayout {
                    spacing: 10px;
                    if !root.narrow && root.quiet == "": Rectangle { horizontal-stretch: 1; }
                    AskButton { horizontal-stretch: root.narrow || root.quiet != "" ? 1 : 0; text: root.secondary; dark: root.dark; primary: root.second-first; tint: root.dark ? #E2E8F0 : #B6C2D2; focused: root.at == 2; clicked => { root.chosen(2); } }
                    if root.primary != "": AskButton { horizontal-stretch: root.narrow || root.quiet != "" ? 1 : 0; text: root.primary; dark: root.dark; primary: !root.second-first; tint: #38BDF8; focused: root.at == 1; clicked => { root.chosen(1); } }
                }
                if root.stacked: VerticalLayout {
                    spacing: 8px;
                    AskButton { text: root.primary; dark: root.dark; primary: !root.second-first; tint: #38BDF8; focused: root.at == 1; clicked => { root.chosen(1); } }
                    AskButton { text: root.secondary; dark: root.dark; primary: root.second-first; tint: root.dark ? #E2E8F0 : #B6C2D2; focused: root.at == 2; clicked => { root.chosen(2); } }
                }
                if root.quiet != "": QuietButton { text: root.quiet; dark: root.dark; focused: root.at == 3; clicked => { root.chosen(3); } }
            }
        }
    }

    // A blocked program was opened.
    export component StopDialog inherits Window {
        in property <bool> dark: true;
        in property <bool> animations: true;
        in property <string> heading;
        in property <string> name-label;
        in property <string> name;
        in property <string> by-label;
        in property <string> by;
        in property <string> when-label;
        in property <string> when;
        in property <string> note;
        in property <string> close-text;
        in property <string> trust-text;
        // Empty: no other program opens the document.
        in property <string> other-text;
        in-out property <int> at;
        out property <length> wanted: col.preferred-height;
        callback dismiss();
        callback trust();
        callback other();

        private property <bool> narrow: root.width < 420px;
        private property <bool> shown: !root.animations;
        private property <color> tint: #F59E0B;

        title: root.heading;
        min-width: 300px;
        preferred-width: 460px;
        max-width: 720px;
        min-height: min(col.preferred-height, 480px);
        preferred-height: col.preferred-height;
        background: root.dark ? #0D1426 : #F7F9FD;
        init => { root.shown = true; keys.focus(); }

        Rectangle { x: -70px; y: -100px; width: 280px; height: 280px; border-radius: 140px; background: @radial-gradient(circle, root.tint.with-alpha(0.22) 0%, root.tint.with-alpha(0) 70%); }

        keys := FocusScope {
            key-pressed(e) => {
                if (e.text == Key.Escape || e.text == Key.Back) { root.dismiss(); return accept; }
                if (e.text == Key.Tab || e.text == Key.RightArrow || e.text == Key.DownArrow) { root.at = root.at == 0 ? (root.other-text != "" ? 2 : 1) : root.at == 2 ? 1 : 0; return accept; }
                if (e.text == Key.Backtab || e.text == Key.LeftArrow || e.text == Key.UpArrow) { root.at = root.at == 0 ? 1 : root.at == 1 ? (root.other-text != "" ? 2 : 0) : 0; return accept; }
                if ((e.text == Key.Return || e.text == " ") && !e.repeat) {
                    if (root.at == 1) { root.trust(); } else if (root.at == 2) { root.other(); } else { root.dismiss(); }
                    return accept;
                }
                reject
            }
        }

        Flickable {
            width: 100%;
            height: 100%;
            content-width: root.width;
            content-height: max(root.height, col.preferred-height);
            col := VerticalLayout {
                x: 0px;
                y: root.shown ? 0px : 12px;
                width: root.width;
                height: max(root.height, self.preferred-height);
                opacity: root.shown ? 1 : 0;
                animate y { duration: root.animations ? 360ms : 0ms; easing: cubic-bezier(0.2, 0.9, 0.25, 1.1); }
                animate opacity { duration: root.animations ? 220ms : 0ms; easing: ease-out; }
                padding: root.narrow ? 18px : 24px;
                spacing: 16px;

                HorizontalLayout {
                    spacing: 14px;
                    VerticalLayout {
                        alignment: start;
                        Rectangle {
                            width: 48px;
                            height: 48px;
                            border-radius: 15px;
                            background: root.tint.with-alpha(0.16);
                            border-width: 1px;
                            border-color: root.tint.with-alpha(0.42);
                            Path {
                                width: 26px;
                                height: 28px;
                                viewbox-width: 24;
                                viewbox-height: 26;
                                stroke: root.tint;
                                stroke-width: 2px;
                                stroke-line-cap: round;
                                stroke-line-join: round;
                                commands: "M12 2 L21 5.5 V12 C21 18 17 22 12 24 C7 22 3 18 3 12 V5.5 Z M8 13 H16";
                            }
                        }
                    }
                    VerticalLayout {
                        horizontal-stretch: 1;
                        alignment: center;
                        Text { text: root.heading; font-size: 18px; font-weight: 700; wrap: word-wrap; color: root.dark ? #F1F5F9 : #0F172A; accessible-role: text; }
                    }
                }

                Rectangle {
                    border-radius: 14px;
                    background: root.dark ? #FFFFFF0C : #FFFFFFB8;
                    border-width: 1px;
                    border-color: root.dark ? #FFFFFF14 : #0F172A14;
                    clip: true;
                    VerticalLayout {
                        Fact { label: root.name-label; value: root.name; dark: root.dark; narrow: root.narrow; }
                        Fact { label: root.by-label; value: root.by; dark: root.dark; narrow: root.narrow; }
                        Fact { label: root.when-label; value: root.when; dark: root.dark; narrow: root.narrow; last: true; }
                    }
                }

                Text { text: root.note; font-size: 13px; wrap: word-wrap; color: root.dark ? #A9B4C7 : #475569; accessible-role: text; }

                Rectangle { vertical-stretch: 1; }

                if root.other-text != "": AskButton { text: root.other-text; dark: root.dark; focused: root.at == 2; clicked => { root.other(); } }
                HorizontalLayout {
                    spacing: 10px;
                    if !root.narrow: Rectangle { horizontal-stretch: 1; }
                    AskButton { horizontal-stretch: root.narrow ? 1 : 0; text: root.trust-text; dark: root.dark; focused: root.at == 1; clicked => { root.trust(); } }
                    AskButton { horizontal-stretch: root.narrow ? 1 : 0; text: root.close-text; dark: root.dark; primary: true; tint: #38BDF8; clicked => { root.dismiss(); } }
                }
            }
        }
    }
}

/// What was chosen in the window of a blocked program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum After {
    Close,
    Trust,
    Other,
}

/// Why nothing starts. `other` is a program that can open the document instead.
pub(crate) fn blocked(stop: &trust::Stop, other: Option<&str>) -> Option<After> {
    use slint::ComponentHandle;
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    let look = favor_config::Settings::load(&favor_config::favor_root()).appearance;
    let (d, after) = stop_window(stop, other, look.dark, look.animations)?;
    d.run().ok()?;
    Some(after.get())
}

fn stop_window(stop: &trust::Stop, other: Option<&str>, dark: bool, animations: bool) -> Option<(StopDialog, Rc<Cell<After>>)> {
    use slint::ComponentHandle;
    let d = StopDialog::new().ok()?;
    let e = &stop.entry;
    let admin = e.by == trust::By::Admin;
    d.set_dark(dark);
    d.set_animations(animations);
    d.set_heading(pick("Программа заблокирована", "This program is blocked", "Програму заблоковано").into());
    d.set_name_label(pick("Программа", "Program", "Програма").into());
    d.set_name(favor_fileops::scripts::visible(&e.about.name).into());
    d.set_by_label(pick("Кто заблокировал", "Blocked by", "Хто заблокував").into());
    d.set_by(if admin { pick("Администратор", "The administrator", "Адміністратор") } else { pick("Вы", "You", "Ви") }.into());
    d.set_when_label(pick("Когда", "When", "Коли").into());
    d.set_when(trust::date(e.when).into());
    d.set_note(
        match (admin, stop.replaced) {
            (true, true) => pick(
                "Прежний файл на этом месте заблокировал администратор. Новый запустится, только когда он это разрешит.",
                "The administrator blocked the former file at this place. The new one starts only after they allow it.",
                "Попередній файл на цьому місці заблокував адміністратор. Новий запуститься, лише коли він це дозволить.",
            ),
            (true, false) => pick(
                "Снять блокировку можно в Favor Trust с паролем администратора.",
                "The block can be lifted in Favor Trust with the administrator's password.",
                "Зняти блокування можна у Favor Trust з паролем адміністратора.",
            ),
            _ => pick("Снять блокировку можно в Favor Trust.", "You can lift the block in Favor Trust.", "Зняти блокування можна у Favor Trust."),
        }
        .into(),
    );
    d.set_close_text(pick("Закрыть", "Close", "Закрити").into());
    d.set_trust_text(pick("Открыть Favor Trust", "Open Favor Trust", "Відкрити Favor Trust").into());
    d.set_other_text(other.map(|o| tr!("Открыть в «{0}»", "Open in “{0}”", "Відкрити у «{0}»", o)).unwrap_or_default().into());
    let after = Rc::new(Cell::new(After::Close));
    let end = |to: After| {
        let (weak, after) = (d.as_weak(), after.clone());
        move || {
            after.set(to);
            if let Some(d) = weak.upgrade() {
                let _ = d.hide();
            }
        }
    };
    d.on_dismiss(end(After::Close));
    d.on_trust(end(After::Trust));
    d.on_other(end(After::Other));
    Some((d, after))
}

/// The window of a notice and the button pressed (1, 2 or 3); 0 when it was closed otherwise.
pub(crate) fn notice(n: &crate::notice::Notice) -> Option<i32> {
    use slint::ComponentHandle;
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    let look = favor_config::Settings::load(&favor_config::favor_root()).appearance;
    let (d, pressed) = notice_window(n, look.dark, look.animations)?;
    d.run().ok()?;
    Some(pressed.get())
}

fn notice_window(n: &crate::notice::Notice, dark: bool, animations: bool) -> Option<(NoticeDialog, Rc<Cell<i32>>)> {
    use slint::ComponentHandle;
    let d = NoticeDialog::new().ok()?;
    d.set_dark(dark);
    d.set_animations(animations);
    d.set_heading(n.heading.as_str().into());
    d.set_subtitle(n.subtitle.as_str().into());
    let facts: Vec<NoticeFact> = n.facts.iter().map(|(l, v)| NoticeFact { label: l.as_str().into(), value: v.as_str().into() }).collect();
    d.set_facts(slint::ModelRc::new(slint::VecModel::from(facts)));
    d.set_note(n.note.as_str().into());
    d.set_level(n.level as i32);
    d.set_careful(n.careful);
    d.set_primary(n.primary.as_str().into());
    d.set_secondary(n.secondary.as_str().into());
    d.set_quiet(n.quiet.as_str().into());
    let pressed = Rc::new(Cell::new(0));
    let (weak, p, since) = (d.as_weak(), pressed.clone(), Instant::now());
    d.on_chosen(move |b| {
        // A key meant for the window before closes nothing and starts nothing.
        if since.elapsed() < SETTLE {
            return;
        }
        p.set(b);
        if let Some(d) = weak.upgrade() {
            let _ = d.hide();
        }
    });
    Some((d, pressed))
}

fn fill(d: &AskDialog, facts: &Facts) {
    let net = matches!(facts.from, Origin::Internet(_));
    let only = facts.admin == Admin::Only;
    d.set_heading(if facts.installer { pick("Установить программу?", "Install this program?", "Встановити програму?") } else { pick("Запустить программу?", "Run this program?", "Запустити програму?") }.into());
    d.set_subtitle(
        if net {
            pick(
                "Она скачана из интернета и открывается впервые. Больше этот вопрос о ней не появится.",
                "It was downloaded from the internet and is opened for the first time. You will not be asked about it again.",
                "Її завантажено з інтернету, і вона відкривається вперше. Більше це запитання про неї не з'явиться.",
            )
        } else {
            pick(
                "Она открывается впервые. Больше этот вопрос о ней не появится.",
                "It is opened for the first time. You will not be asked about it again.",
                "Вона відкривається вперше. Більше це запитання про неї не з'явиться.",
            )
        }
        .into(),
    );
    if only {
        d.set_heading(pick("Разрешить программе менять систему?", "Allow this program to change the system?", "Дозволити програмі змінювати систему?").into());
        d.set_subtitle(
            pick(
                "Она просит права администратора Windows. Прав администратора FavorOS она не получит.",
                "It asks for the rights of a Windows administrator. It does not get administrator rights in FavorOS.",
                "Вона просить права адміністратора Windows. Прав адміністратора FavorOS вона не отримає.",
            )
            .into(),
        );
    }
    d.set_only_admin(only);
    if facts.admin != Admin::No {
        d.set_access_label(pick("Доступ", "Access", "Доступ").into());
        d.set_access(
            pick(
                "Папки программ на C:\\, общий реестр и службы Windows",
                "Program folders on C:\\, the shared registry and Windows services",
                "Папки програм на C:\\, спільний реєстр і служби Windows",
            )
            .into(),
        );
    }
    d.set_name_label(pick("Файл", "File", "Файл").into());
    d.set_name(facts.name.clone().into());
    d.set_size_label(pick("Размер", "Size", "Розмір").into());
    d.set_size(favor_config::i18n::size(facts.size).into());
    d.set_from_label(if net { pick("Откуда", "Downloaded from", "Звідки") } else { pick("Источник", "File source", "Джерело") }.into());
    d.set_from(trust::origin_text(&facts.from).into());
    d.set_runs_label(pick("Команда", "Command", "Команда").into());
    d.set_runs(facts.runs.clone().into());
    d.set_publisher_label(pick("Издатель", "Publisher", "Видавець").into());
    d.set_signature_label(pick("Подпись", "Signature", "Підпис").into());
    d.set_start_text(pick("Запустить", "Run", "Запустити").into());
    d.set_cancel_text(pick("Отмена", "Cancel", "Скасувати").into());
    d.set_block_text(pick("Заблокировать", "Block", "Заблокувати").into());
    if only {
        d.set_start_text(pick("Разрешить", "Allow", "Дозволити").into());
        d.set_block_text(pick("Всегда разрешать", "Always allow", "Завжди дозволяти").into());
    }
}

fn apply(d: &AskDialog, facts: &Facts, state: &State) {
    let v = view(facts, state);
    if let State::Reading(n) = state {
        d.set_progress(if facts.size == 0 { 0.0 } else { (*n as f64 / facts.size as f64) as f32 });
    }
    d.set_level(match v.level {
        Level::Checking => 0,
        Level::Known => 1,
        Level::Unknown => 2,
        Level::Serious => 3,
    });
    let signature = match state {
        State::Reading(n) if facts.size > 0 && *n > 0 => {
            tr!("Проверяется… {0}%", "Checking… {0}%", "Перевіряється… {0}%", (n.saturating_mul(100) / facts.size).min(100))
        }
        _ => v.signature,
    };
    d.set_publisher(v.publisher.into());
    d.set_signature(signature.into());
    d.set_note(v.note.into());
    d.set_can_start(v.can_start);
}

/// What the window ended with, and what it said about the file then.
#[derive(Debug, Clone)]
pub(crate) enum Answer {
    Run { hash: String, signature: Signature, publisher: String },
    No { signature: Signature, publisher: String },
    /// Now and every time, for these contents.
    Always(String),
    /// Not now and never again.
    Block { signature: Signature, publisher: String },
    /// These contents turned out to be allowed already.
    Known(String),
}

/// The state in one word, and the publisher when the signature confirms one.
fn summary(state: &State) -> (Signature, String) {
    let State::Checked(_, verdict, revocation) = state else { return (Signature::Unchecked, String::new()) };
    match verdict {
        None => (Signature::Unchecked, String::new()),
        Some(Verdict::Unsigned) => (Signature::None, String::new()),
        Some(Verdict::Broken) => (Signature::Damaged, String::new()),
        Some(Verdict::Signed(s)) if s.problem.is_some() => (Signature::Unconfirmed, String::new()),
        Some(Verdict::Signed(s)) => {
            let publisher = favor_fileops::scripts::visible(&s.publisher);
            (if *revocation == Some(Revocation::Revoked) { Signature::Revoked } else { Signature::Valid }, publisher)
        }
    }
}

struct Question {
    window: AskDialog,
    state: Rc<RefCell<State>>,
    answer: Rc<RefCell<Option<Answer>>>,
    _timer: slint::Timer,
}

/// Shows the question. `None`: there is no screen to ask on. `allowed` tells of contents that need
/// no question.
pub(crate) fn show(facts: Facts, state: State, news: Receiver<News>, allowed: Box<dyn Fn(&str) -> bool>) -> Option<Answer> {
    use slint::ComponentHandle;
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    let look = favor_config::Settings::load(&favor_config::favor_root()).appearance;
    let q = question(facts, state, news, allowed, look.dark, look.animations)?;
    q.window.run().ok()?;
    let r = q.answer.borrow().clone();
    Some(r.unwrap_or_else(|| {
        let (signature, publisher) = summary(&q.state.borrow());
        Answer::No { signature, publisher }
    }))
}

fn question(facts: Facts, state: State, news: Receiver<News>, allowed: Box<dyn Fn(&str) -> bool>, dark: bool, animations: bool) -> Option<Question> {
    use slint::ComponentHandle;
    let d = AskDialog::new().ok()?;
    d.set_dark(dark);
    d.set_animations(animations);
    fill(&d, &facts);
    apply(&d, &facts, &state);

    let state = Rc::new(RefCell::new(state));
    let answer = Rc::new(RefCell::new(None::<Answer>));
    // The buttons mean something else after a change for the worse: that counts anew.
    let since = Rc::new(Cell::new(Instant::now()));
    let (weak, st, ans, t) = (d.as_weak(), state.clone(), answer.clone(), since.clone());
    d.on_agree(move || {
        let Some(d) = weak.upgrade() else { return };
        if t.get().elapsed() < SETTLE {
            return;
        }
        let st = st.borrow();
        if let State::Checked(hash, ..) = &*st {
            let (signature, publisher) = summary(&st);
            *ans.borrow_mut() = Some(Answer::Run { hash: hash.clone(), signature, publisher });
            let _ = d.hide();
        }
    });
    let weak = d.as_weak();
    d.on_cancel(move || {
        if let Some(d) = weak.upgrade() {
            let _ = d.hide();
        }
    });
    let (weak, st, ans, t, only) = (d.as_weak(), state.clone(), answer.clone(), since.clone(), facts.admin == Admin::Only);
    d.on_block(move || {
        if only {
            // More than "Allow", so held to the same: after the check and not by accident.
            let State::Checked(hash, ..) = &*st.borrow() else { return };
            if t.get().elapsed() < SETTLE {
                return;
            }
            *ans.borrow_mut() = Some(Answer::Always(hash.clone()));
            if let Some(d) = weak.upgrade() {
                let _ = d.hide();
            }
            return;
        }
        let (signature, publisher) = summary(&st.borrow());
        *ans.borrow_mut() = Some(Answer::Block { signature, publisher });
        if let Some(d) = weak.upgrade() {
            let _ = d.hide();
        }
    });
    let timer = slint::Timer::default();
    let (weak, st, ans, t) = (d.as_weak(), state.clone(), answer.clone(), since);
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(60), move || {
        let Some(d) = weak.upgrade() else { return };
        let mut any = false;
        while let Ok(n) = news.try_recv() {
            // A large file is read while the window is already there: it may be a known one.
            if let News::Checked(Ok((hash, _))) = &n {
                if allowed(hash) {
                    *ans.borrow_mut() = Some(Answer::Known(hash.clone()));
                    let _ = d.hide();
                    return;
                }
            }
            st.borrow_mut().take(n);
            any = true;
        }
        if any {
            let was = d.get_level();
            apply(&d, &facts, &st.borrow());
            // The text may have grown.
            let (size, scale) = (d.window().size(), d.window().scale_factor());
            let wanted = (d.get_wanted() * scale).ceil() as u32;
            if size.height < wanted {
                d.window().set_size(slint::PhysicalSize::new(size.width, wanted));
            }
            if d.get_level() != was {
                t.set(Instant::now());
                d.set_at(0);
            }
        }
    });
    Some(Question { window: d, state, answer, _timer: timer })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::first_start::start_check;
    use favor_authenticode::Trust;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Key, Platform, PlatformError, WindowAdapter, WindowEvent};
    use slint::ComponentHandle;
    use std::path::Path;

    /// The language is one for the process.
    static LANGUAGE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    const NOW: i64 = 1_798_000_000;

    fn sample(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../favor-authenticode/tests/data").join(name)
    }

    fn trust() -> Trust {
        Trust::from_certs([std::fs::read(sample("root.der")).unwrap().into()].into_iter())
    }

    fn state(name: &str, revocation: Option<Revocation>) -> State {
        let f = std::fs::File::open(sample(name)).unwrap();
        let r = favor_authenticode::check(&f, &trust(), NOW, &mut |_| true).unwrap();
        State::Checked(r.sha256, Some(r.verdict), revocation)
    }

    fn facts(name: &str) -> Facts {
        Facts { name: name.into(), size: 57_300_000, from: Origin::Internet("example.com".into()), runs: String::new(), installer: false, blocked_before: false, admin: Admin::No }
    }

    #[test]
    fn what_the_window_says() {
        let _one = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        favor_config::i18n::set_lang("en");
        let f = facts("Setup.exe");
        let see = |s: &State| view(&f, s);
        let v = see(&State::Reading(1));
        assert_eq!((v.level, v.can_start), (Level::Checking, false));
        assert!(!see(&State::Failed).can_start);

        let v = see(&state("good.exe", Some(Revocation::Good)));
        assert_eq!((v.level, v.signature.as_str(), v.can_start), (Level::Known, "Valid", true));
        assert!(!v.publisher.is_empty() && !v.note.contains("safe"));
        // The network does not hold up the start, and its silence is told.
        let v = see(&state("good.exe", None));
        assert!(v.can_start && v.note.contains("Checking whether"));
        let v = see(&state("good.exe", Some(Revocation::Unknown)));
        assert!(v.level == Level::Known && v.note.contains("could not be checked"));

        let v = see(&state("good.exe", Some(Revocation::Revoked)));
        assert_eq!((v.level, v.can_start), (Level::Serious, true));
        let v = see(&State::Checked(String::new(), Some(Verdict::Broken), None));
        assert_eq!((v.level, v.publisher.as_str(), v.can_start), (Level::Serious, "Not confirmed", true));
        let v = see(&state("plain.exe", None));
        assert_eq!((v.level, v.publisher.as_str()), (Level::Unknown, "Unknown"));
        // A name nobody vouches for is not shown.
        for bad in ["alien.exe", "expired.exe", "web.exe", "sha1.exe"] {
            let v = see(&state(bad, None));
            assert_eq!((v.level, v.publisher.as_str()), (Level::Unknown, "Not confirmed"), "{bad}");
        }
        assert_eq!(see(&State::Checked(String::new(), None, None)).signature, "Not checked");
        let shortcut = Facts { runs: "cmd /c x".into(), ..facts("Doc.lnk") };
        assert!(view(&shortcut, &state("plain.exe", None)).note.contains("shortcut"));
    }

    struct Offscreen(Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>, Instant);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            *self.0.borrow_mut() = Some(w.clone());
            Ok(w)
        }
        fn duration_since_start(&self) -> Duration {
            self.1.elapsed()
        }
    }

    fn wait(ms: u64) {
        for _ in 0..ms / 10 + 1 {
            std::thread::sleep(Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
        }
    }

    fn draw(w: &MinimalSoftwareWindow, x: u32, name: &str) {
        let y = PREFERRED.with(|p| p.get());
        w.set_size(slint::PhysicalSize::new(x, y));
        slint::platform::update_timers_and_animations();
        let mut buf = vec![PremultipliedRgbaColor::default(); (x * y) as usize];
        for _ in 0..2 {
            w.request_redraw();
            w.draw_if_needed(|r| {
                r.render(&mut buf, x as usize);
            });
        }
        let Some(dir) = std::env::var_os("FAVOR_SHOTS") else { return };
        std::fs::create_dir_all(&dir).unwrap();
        let raw: Vec<u8> = buf.iter().flat_map(|c| [c.red, c.green, c.blue, 255]).collect();
        image::RgbaImage::from_raw(x, y, raw).unwrap().save(Path::new(&dir).join(name)).unwrap();
    }

    thread_local!(static PREFERRED: Cell<u32> = const { Cell::new(560) });

    /// Answers, and with FAVOR_SHOTS=<folder> pictures of every state.
    #[test]
    fn answers_and_pictures() {
        let _one = LANGUAGE.lock().unwrap_or_else(|e| e.into_inner());
        let made = Rc::new(RefCell::new(None));
        slint::platform::set_platform(Box::new(Offscreen(made.clone(), Instant::now()))).unwrap();
        let lang = std::env::var("FAVOR_LANG").unwrap_or_else(|_| "ru".into());
        favor_config::i18n::set_lang(&lang);
        let idle = || std::sync::mpsc::channel().1;
        let press = |q: &Question, k: Key| {
            let text: slint::SharedString = k.into();
            q.window.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            q.window.window().dispatch_event(WindowEvent::KeyReleased { text });
        };
        let open = |f: Facts, s: State, news, dark| {
            let q = question(f, s, news, Box::new(|_| false), dark, false).unwrap();
            q.window.show().unwrap();
            q.window.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
            wait(1);
            q
        };

        // Enter that was meant for another window does nothing; after a moment it starts.
        let q = open(facts("Setup.exe"), state("good.exe", None), idle(), true);
        press(&q, Key::Return);
        assert!(q.answer.borrow().is_none());
        wait(650);
        press(&q, Key::Return);
        assert!(matches!(&*q.answer.borrow(), Some(Answer::Run { hash, signature: Signature::Valid, publisher }) if hash.len() == 64 && !publisher.is_empty()));

        // With a revoked certificate Enter is "Cancel"; the other button still starts.
        let q = open(facts("Setup.exe"), state("good.exe", Some(Revocation::Revoked)), idle(), true);
        wait(650);
        press(&q, Key::Return);
        assert!(q.answer.borrow().is_none());
        press(&q, Key::Tab);
        press(&q, Key::Return);
        assert!(matches!(&*q.answer.borrow(), Some(Answer::Run { signature: Signature::Revoked, .. })));

        // "Block" is the third stop of Tab.
        let q = open(Facts { blocked_before: true, ..facts("Setup.exe") }, state("plain.exe", None), idle(), true);
        assert!(!q.window.get_note().is_empty());
        for _ in 0..2 {
            press(&q, Key::Tab);
        }
        press(&q, Key::Return);
        assert!(matches!(&*q.answer.borrow(), Some(Answer::Block { signature: Signature::None, .. })));

        // The rights to change the system: Enter gives them to a confirmed publisher only, and
        // "Always allow" counts after the check.
        let admin = |f: Facts| Facts { admin: Admin::Only, ..f };
        let q = open(admin(facts("game.exe")), state("plain.exe", None), idle(), true);
        wait(650);
        press(&q, Key::Return);
        assert!(q.answer.borrow().is_none());
        let q = open(admin(facts("game.exe")), State::Reading(0), idle(), true);
        wait(650);
        q.window.invoke_block();
        q.window.invoke_agree();
        assert!(q.answer.borrow().is_none());
        let q = open(admin(facts("game.exe")), state("good.exe", None), idle(), true);
        q.window.invoke_block();
        assert!(q.answer.borrow().is_none());
        wait(650);
        q.window.invoke_block();
        assert!(matches!(&*q.answer.borrow(), Some(Answer::Always(h)) if h.len() == 64));

        // Nothing starts before the check ends, and the window follows it.
        let (tx, rx) = std::sync::mpsc::channel();
        let q = open(facts("Setup.exe"), State::Reading(0), rx, true);
        wait(650);
        press(&q, Key::Return);
        q.window.invoke_agree();
        assert!(q.answer.borrow().is_none());
        tx.send(News::Read(28_650_000)).unwrap();
        wait(100);
        assert!(q.window.get_signature().contains("50%"));
        for n in start_check(std::fs::File::open(sample("plain.exe")).unwrap(), false, trust()) {
            tx.send(n).unwrap();
        }
        wait(100);
        assert_eq!((q.window.get_level(), q.window.get_can_start()), (2, true));

        // One known by its contents needs no answer.
        let (tx, rx) = std::sync::mpsc::channel();
        let q = question(facts("Setup.exe"), State::Reading(0), rx, Box::new(|_| true), true, false).unwrap();
        tx.send(News::Checked(Ok(("0".repeat(64), None)))).unwrap();
        wait(100);
        assert!(matches!(&*q.answer.borrow(), Some(Answer::Known(_))));

        let long = "Visual-Studio-Community-Installer-x64-русская-версия-2026.12.26.exe";
        let all: Vec<(&str, Facts, fn() -> State)> = vec![
            ("checking", facts(long), || State::Reading(24_000_000)),
            ("valid", facts("Setup.exe"), || state("good.exe", Some(Revocation::Good))),
            ("not-asked", facts("Setup.exe"), || state("good.exe", Some(Revocation::Unknown))),
            ("unsigned", facts("Setup.exe"), || state("plain.exe", None)),
            ("unconfirmed", facts("Setup.exe"), || state("expired.exe", None)),
            ("damaged", facts("Setup.exe"), || State::Checked(String::new(), Some(Verdict::Broken), None)),
            ("revoked", facts("Setup.exe"), || state("good.exe", Some(Revocation::Revoked))),
            ("package", Facts { installer: true, ..facts("App.msixbundle") }, || State::Checked(String::new(), None, None)),
            ("linux", Facts { from: Origin::Unknown, ..facts("Krita-5.3.AppImage") }, || state("plain.exe", None)),
            ("disk", Facts { from: Origin::Medium("Фото 2024".into()), ..facts("setup") }, || state("plain.exe", None)),
            ("before", Facts { blocked_before: true, from: Origin::Own, ..facts("tool") }, || state("plain.exe", None)),
            ("admin", admin(facts("Game.exe")), || state("good.exe", Some(Revocation::Good))),
            ("admin-unknown", admin(facts("Trainer.exe")), || state("plain.exe", None)),
            ("first-admin", Facts { admin: Admin::Also, ..facts("Setup.exe") }, || state("good.exe", Some(Revocation::Good))),
            ("shortcut", Facts { runs: "cmd /c start https://example.com/very/long/address/of/something".into(), ..facts("Договор.lnk") }, || state("plain.exe", None)),
        ];
        for (name, f, s) in all {
            for (dark, theme) in [(true, "dark"), (false, "light")] {
                for x in [480, 340] {
                    let q = open(f.clone(), s(), idle(), dark);
                    let w = made.borrow().clone().unwrap();
                    w.set_size(slint::PhysicalSize::new(x, 700));
                    wait(1);
                    PREFERRED.with(|p| p.set(q.window.get_wanted() as u32));
                    draw(&w, x, &format!("{lang}-{name}-{theme}-{x}.png"));
                }
            }
        }

        use crate::notice::{Level as L, Notice};
        let notes = [
            ("notice-eac", crate::notice::about_trouble("Fortress.exe", crate::support::Trouble::EacWithoutLinux)),
            ("notice-module", crate::notice::about_trouble("Fortress.exe", crate::support::Trouble::NoModule("BattlEye", "Proton BattlEye Runtime"))),
            ("notice-16bit", crate::notice::about_trouble("SETUP.EXE", crate::support::Trouble::Bits16)),
            ("notice-arm", crate::notice::about_trouble("app.exe", crate::support::Trouble::Processor("ARM64"))),
            ("notice-undo", {
                let p = crate::installs::Plan { files: 214, size: 57_300_000, links: vec!["a".into(), "b".into()], ..Default::default() };
                crate::notice::about_undo("Sample 24.09", &["C:\\Program Files\\Sample".into()], &p, false, &["C:\\Program Files\\Sample\\notes.txt".into(), "C:\\Program Files\\Sample\\settings.ini".into()])
            }),
            ("notice-undone", crate::notice::about_undone("Sample 24.09", true, Some("C:\\ProgramData\\FavorOS\\undo\\1797621959-42.reg".into()))),
            ("notice-shared", crate::notice::about_no_undo("Sample 24.09", &crate::installs::Hindrance::Shared("Sample Plugins".into()))),
            ("notice-driver", crate::notice::about_driver("CpuTool.exe", "Low.sys")),
        ];
        for (name, n) in &notes {
            for (dark, theme) in [(true, "dark"), (false, "light")] {
                for x in [480, 340] {
                    let (d, _) = notice_window(n, dark, false).unwrap();
                    d.show().unwrap();
                    let w = made.borrow().clone().unwrap();
                    w.set_size(slint::PhysicalSize::new(x, 700));
                    wait(1);
                    PREFERRED.with(|p| p.set(d.get_wanted() as u32));
                    draw(&w, x, &format!("{lang}-{name}-{theme}-{x}.png"));
                }
            }
        }
        // Enter: the first button, or the second one when care is needed; never within a moment.
        for (careful, enter, tab) in [(false, 1, 2), (true, 2, 3)] {
            let n = Notice { level: L::Question, primary: "a".into(), secondary: "b".into(), quiet: "c".into(), careful, ..Default::default() };
            let (d, pressed) = notice_window(&n, true, false).unwrap();
            d.show().unwrap();
            d.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
            let key = |k: Key| d.window().dispatch_event(WindowEvent::KeyPressed { text: k.into() });
            key(Key::Return);
            assert_eq!(pressed.get(), 0);
            wait(650);
            key(Key::Return);
            assert_eq!(pressed.get(), enter);
            key(Key::Tab);
            key(Key::Return);
            assert_eq!(pressed.get(), tab);
        }

        let entry = |by| trust::Entry {
            answer: trust::Answer::Blocked,
            what: trust::What::App { ids: vec!["x".into()] },
            about: trust::About { name: "GIMP".into(), system: trust::System::Linux, from: None, publisher: String::new(), signature: Signature::Unchecked },
            by,
            who: "a".into(),
            when: NOW,
        };
        let own = trust::Stop { entry: entry(trust::By::User), replaced: false };
        let admin = trust::Stop { entry: entry(trust::By::Admin), replaced: false };
        let new = trust::Stop { replaced: true, ..admin.clone() };
        for (name, s, other) in [("stop", &own, None), ("stop-other", &own, Some("Просмотр")), ("stop-admin", &admin, None), ("stop-new", &new, None)] {
            for (dark, theme) in [(true, "dark"), (false, "light")] {
                for x in [460, 340] {
                    let (d, after) = stop_window(s, other, dark, false).unwrap();
                    d.show().unwrap();
                    let w = made.borrow().clone().unwrap();
                    w.set_size(slint::PhysicalSize::new(x, 700));
                    wait(1);
                    PREFERRED.with(|p| p.set(d.get_wanted() as u32));
                    draw(&w, x, &format!("{lang}-{name}-{theme}-{x}.png"));
                    d.invoke_trust();
                    assert_eq!(after.get(), After::Trust);
                }
            }
        }
    }
}
