//! Gaming accounts shown in Favor Game Bar.
//!
//! * Xbox: the account signed in to `xodus-service` — friends, achievements and invites to a
//!   game's multiplayer session go through its RPC on `xodus.sock`.
//! * Steam and Discord: only what can be checked locally (installed, running, signed-in Steam
//!   user) plus buttons that open the apps. Their friends and voice features are not
//!   available to other programs, so the bar does not pretend to have them.
//!
//! All network calls run on a worker thread ([`spawn_worker`]); the UI only sends commands and
//! receives [`AccountEvent`]s.

pub mod discord;
pub mod steam;
pub mod xbox;

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Supported gaming services.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Xbox,
    Discord,
    Steam,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Xbox => "xbox",
            Self::Discord => "discord",
            Self::Steam => "steam",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "xbox" => Some(Self::Xbox),
            "discord" => Some(Self::Discord),
            "steam" => Some(Self::Steam),
            _ => None,
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Xbox => "Xbox",
            Self::Discord => "Discord",
            Self::Steam => "Steam",
        }
    }
}

/// What an account card shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardState {
    /// Signed in (Xbox, Steam) or running (Discord).
    Connected,
    /// Xbox sign-in in progress in the browser.
    Connecting,
    /// Installed but nobody signed in / not running.
    Idle,
    /// The app is not installed.
    NotInstalled,
    /// The service answered with an error.
    Error,
}

/// One account card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountCard {
    pub kind: ProviderKind,
    pub state: CardState,
    /// Gamertag / Steam persona name (empty when unknown).
    pub name: String,
    /// Error text for [`CardState::Error`].
    pub detail: String,
    /// The app is running right now (Steam, Discord).
    pub running: bool,
}

/// Presence state of a friend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceState {
    Online,
    InGame,
    Away,
    Offline,
}

/// An Xbox friend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendEntry {
    pub id: String,
    pub display_name: String,
    pub presence: PresenceState,
    pub current_game: Option<String>,
    pub joinable: bool,
}

/// An Xbox achievement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AchievementEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub unlocked: bool,
    pub progress_percent: u8,
    pub gamerscore: Option<u32>,
    pub title_name: String,
}

/// The game's multiplayer session an invite points at (from `XGameUiShowSendGameInviteAsync`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteSession {
    pub title_id: String,
    pub service_config_id: String,
    pub session_template_name: String,
    pub session_id: String,
    pub invitation_text: String,
    pub custom_activation_context: String,
}

impl InviteSession {
    /// True when the game named a session friends can be invited to.
    pub fn is_complete(&self) -> bool {
        !self.service_config_id.is_empty() && !self.session_template_name.is_empty() && !self.session_id.is_empty()
    }
}

/// Incoming invite received from a friend (pushed over the Game Bar socket).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingInvite {
    pub id: String,
    pub provider: ProviderKind,
    pub sender_id: String,
    pub sender_name: String,
    pub title_id: Option<String>,
    pub game_name: String,
    pub invite_uri: String,
    pub received_unix_secs: u64,
}

/// Pending incoming invites (newest first, deduplicated).
#[derive(Debug, Default)]
pub struct InviteQueue {
    invites: Vec<IncomingInvite>,
}

impl InviteQueue {
    pub fn push(&mut self, invite: IncomingInvite) {
        self.invites.retain(|i| i.id != invite.id);
        self.invites.insert(0, invite);
        self.invites.truncate(16);
    }

    pub fn list(&self) -> &[IncomingInvite] {
        &self.invites
    }

    /// Removes an invite by id or by its URI (games accept invites by URI).
    pub fn take(&mut self, id_or_uri: &str) -> Option<IncomingInvite> {
        let pos = self.invites.iter().position(|i| i.id == id_or_uri || i.invite_uri == id_or_uri)?;
        Some(self.invites.remove(pos))
    }
}

/// Which services the bar shows (Settings → Gaming).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Enabled {
    pub xbox: bool,
    pub discord: bool,
    pub steam: bool,
}

/// Commands for the account worker.
#[derive(Debug, Clone)]
pub enum AccountCmd {
    /// Re-check every card (and Xbox friends when `friends`).
    Refresh { friends: bool },
    SetEnabled(Enabled),
    /// Starts the Microsoft sign-in (browser) and watches for it to finish.
    XboxSignIn,
    /// Opens the app (Steam: its friends list).
    Open(ProviderKind),
    SendInvite { id: u64, targets: Vec<String>, session: InviteSession },
    /// Achievements of a title (`None`: recent ones across games).
    Achievements { title_id: Option<String> },
}

/// Results from the account worker.
#[derive(Debug, Clone)]
pub enum AccountEvent {
    Cards(Vec<AccountCard>),
    Friends(Result<Vec<FriendEntry>, String>),
    InviteSent { id: u64, result: Result<usize, String> },
    Achievements(Result<Vec<AchievementEntry>, String>),
    /// Something to tell the player (sign-in could not start, app could not be opened).
    Notice(String),
}

fn cards(enabled: Enabled, xbox_connecting: bool) -> Vec<AccountCard> {
    let mut out = Vec::new();
    if enabled.xbox {
        let mut card = xbox::card();
        if xbox_connecting && card.state != CardState::Connected {
            card.state = CardState::Connecting;
        }
        out.push(card);
    }
    if enabled.steam {
        out.push(steam::card());
    }
    if enabled.discord {
        out.push(discord::card());
    }
    out
}

/// Starts the worker. Returns the command sender; events arrive on `events` and `wake` is
/// called after each one.
pub fn spawn_worker(
    mut enabled: Enabled,
    events: Sender<AccountEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Sender<AccountCmd> {
    let (tx, rx): (Sender<AccountCmd>, Receiver<AccountCmd>) = mpsc::channel();
    let _ = std::thread::Builder::new().name("gamebar-accounts".into()).spawn(move || {
        let send = |e: AccountEvent| {
            let ok = events.send(e).is_ok();
            wake();
            ok
        };
        let mut sign_in_until: Option<Instant> = None;
        let mut last: Vec<AccountCard> = Vec::new();
        loop {
            let wait = if sign_in_until.is_some() { Duration::from_secs(3) } else { Duration::from_secs(20) };
            let cmd = match rx.recv_timeout(wait) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if sign_in_until.is_some_and(|t| Instant::now() > t) {
                sign_in_until = None;
            }
            let mut want_cards = cmd.is_none();
            let mut want_friends = false;
            match cmd {
                None => {}
                Some(AccountCmd::Refresh { friends }) => {
                    want_cards = true;
                    want_friends = friends;
                }
                Some(AccountCmd::SetEnabled(e)) => {
                    enabled = e;
                    want_cards = true;
                }
                Some(AccountCmd::XboxSignIn) => match xbox::start_sign_in() {
                    Ok(()) => {
                        sign_in_until = Some(Instant::now() + Duration::from_secs(300));
                        want_cards = true;
                    }
                    Err(e) => {
                        if !send(AccountEvent::Notice(e)) {
                            return;
                        }
                    }
                },
                Some(AccountCmd::Open(kind)) => {
                    let r = match kind {
                        ProviderKind::Steam => steam::open_friends(),
                        ProviderKind::Discord => discord::open(),
                        ProviderKind::Xbox => Ok(()),
                    };
                    if let Err(e) = r {
                        if !send(AccountEvent::Notice(e)) {
                            return;
                        }
                    }
                }
                Some(AccountCmd::SendInvite { id, targets, session }) => {
                    let result = xbox::send_invite(&targets, &session);
                    if !send(AccountEvent::InviteSent { id, result }) {
                        return;
                    }
                }
                Some(AccountCmd::Achievements { title_id }) => {
                    if !send(AccountEvent::Achievements(xbox::achievements(title_id.as_deref()))) {
                        return;
                    }
                }
            }
            if want_cards {
                let now = cards(enabled, sign_in_until.is_some());
                let xbox_signed_in = now.iter().any(|c| c.kind == ProviderKind::Xbox && c.state == CardState::Connected);
                if xbox_signed_in && sign_in_until.take().is_some() {
                    want_friends = true;
                }
                if now != last {
                    last = now.clone();
                    if !send(AccountEvent::Cards(now)) {
                        return;
                    }
                }
            }
            if want_friends {
                let signed_in = last.iter().any(|c| c.kind == ProviderKind::Xbox && c.state == CardState::Connected);
                let friends = if enabled.xbox && signed_in { xbox::friends() } else { Ok(Vec::new()) };
                if !send(AccountEvent::Friends(friends)) {
                    return;
                }
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invite(id: &str, uri: &str) -> IncomingInvite {
        IncomingInvite {
            id: id.into(),
            provider: ProviderKind::Xbox,
            sender_id: "2535412345678901".into(),
            sender_name: "PlayerOne".into(),
            title_id: Some("1828326430".into()),
            game_name: "Minecraft".into(),
            invite_uri: uri.into(),
            received_unix_secs: 1000,
        }
    }

    #[test]
    fn invite_queue_deduplicates_and_takes_by_id_or_uri() {
        let mut q = InviteQueue::default();
        q.push(invite("inv-1", "ms-xbl-multiplayer://inviteHandleAccept?handle=a"));
        q.push(invite("inv-1", "ms-xbl-multiplayer://inviteHandleAccept?handle=a"));
        q.push(invite("inv-2", "ms-xbl-multiplayer://inviteHandleAccept?handle=b"));
        assert_eq!(q.list().len(), 2);
        assert_eq!(q.take("ms-xbl-multiplayer://inviteHandleAccept?handle=a").unwrap().id, "inv-1");
        assert_eq!(q.take("inv-2").unwrap().id, "inv-2");
        assert!(q.list().is_empty());
    }

    #[test]
    fn invite_session_needs_scid_template_and_name() {
        let mut s = InviteSession::default();
        assert!(!s.is_complete());
        s.service_config_id = "scid".into();
        s.session_template_name = "tmpl".into();
        s.session_id = "sess".into();
        assert!(s.is_complete());
    }
}
