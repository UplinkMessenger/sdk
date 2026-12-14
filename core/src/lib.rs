//! # uplink-core
//!
//! The Uplink protocol in Rust, held byte for byte to the app (github.com/UplinkMessenger/Uplink): an install's keys and
//! name, signing in to a relay's hub, rooms, a space's room, token and key made from its seed, and the space's chat,
//! all sealed end to end. What a space's chat believes is in `PROTOCOL.md`: messages, edits and deletions are signed
//! by their writers, rosters by the space's owner or an admin, each bound to its space. Every device
//! runs the space's automod ([automod]) on what it hears, as the relay can't read it.
//!
//! ```no_run
//! # async fn run() -> Result<(), uplink_core::Error> {
//! use uplink_core::{Keys, Space, Hub, SpaceChat};
//! let keys = Keys::generate();
//! let space = Space::create("Lobby", Some(&keys));
//! let hub = Hub::connect("wss://satellite.im/hub", keys, "bot").await?;
//! let chat = SpaceChat::open(&hub, space, "Lobby bot").await?;
//! chat.send("Hello from Rust").await?;
//! # Ok(()) }
//! ```

pub mod automod;
pub mod chat;
pub mod crypto;
pub mod embed;
pub mod groups;
pub mod hub;
pub mod members;
pub mod moderation;
pub mod pins;
pub mod push;
mod refused;
pub mod roster;
pub mod space;
pub mod text;

pub use automod::{
    automod_words, AutomodAction, AutomodAi, AutomodApproval, AutomodLevel, AutomodReason,
    AutomodRules, NameVerdict, SpaceAutomod, Verdict,
};
pub use chat::{
    is_emoji, BanResult, ChatEvent, HeldMessage, Hidden, Invite, KickResult, Message,
    MessagesByOptions, ReactionCount, SendOptions, SpaceChat, ThreadNode, TimeoutOptions,
    EMOJI_MOST, REACTIONS_PER_PERSON, THREAD_DEPTH_MOST,
};
pub use crypto::Keys;
pub use embed::{Embed, EmbedAction, EmbedField};
pub use groups::{
    open_group_profile, Channel, GroupList, GroupProfile, HeldProfile, ProfileLink, CHANNELS_MOST,
};
pub use hub::{Hub, HubEvent};
pub use members::{HistoryPolicy, Member, MemberList, MembersChange, MembersState, MembersUpdate};
pub use moderation::{
    evidence_of, may_ban_by, may_delete_by, may_hide_by, may_remove_by, may_set_report_keys_by,
    may_set_role_by, may_timeout_by, open_report, report_of, seal_report, verify_evidence,
    BanSwitch, Evidence, HideSwitch, Report, ReportKeys, ReportTarget, Timeout, REPORT_REASONS,
    TIMEOUT_FOREVER,
};
pub use pins::{CommentSwitch, PinList, PINS_MOST};
pub use push::{Hint, Platform, PushKeys, PushKind, PushRegistration};
pub use roster::{Perm, Role, Roster};
pub use space::{Space, SpaceKind};

/// What can go wrong.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a key")]
    BadKey,
    #[error("not a space link")]
    BadLink,
    #[error("the relay refused: {0}")]
    Refused(String),
    #[error("the connection closed")]
    Closed,
    #[error("no answer in time")]
    Timeout,
    #[error("websocket: {0}")]
    Socket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("not allowed: {0}")]
    NotAllowed(&'static str),
    /// The automod would block it, for this reason's category (`slur`, `hate`…): it was not sent.
    #[error("blocked by the automod: {0}")]
    Blocked(String),
    #[error("{0}")]
    Other(String),
}
