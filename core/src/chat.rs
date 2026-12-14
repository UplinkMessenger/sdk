//! A space's chat (`lib/voice/hangout.dart`, `HangoutRoom`): its room on the hub, sealed with the space's key, where
//! messages, edits, deletions, the roster and moderation are said. Each packet is JSON with its kind in `t`.
//!
//! Who wrote what: a message, an edit, a deletion and a kick are signed by whoever says them (`PROTOCOL.md`, and
//! [sign_packet] here), so neither the relay nor another member can say one in someone's name. What an app that
//! doesn't sign yet writes is read as before: its writer is the one the hub says sent it.
//!
//! History: the hub keeps the newest kept packets of a room (a message, an edit, a deletion, the roster) for whoever
//! joins later; coming in, a device also asks (`sync?`) for what it missed, and the one there with the lowest name
//! answers (`hist`), so one copy comes back, not one from each. A signed message in an answer is read by its own
//! signature; an unsigned one only as the answerer's own.
//!
//! The automod (`automod/README.md`, [crate::automod]) looks at each message heard: what it would hold or block is kept
//! out of the timeline, in [SpaceChat::held], until a moderator lets it through ([SpaceChat::approve]); names it finds
//! unfit are shown as a stand-in. The owner, and whoever may manage messages, are never looked at.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};
use tokio::sync::broadcast;

use crate::automod::{
    self, AutomodAction, AutomodApproval, AutomodRules, SpaceAutomod, Verdict, DEFAULT_RULES,
};
use crate::crypto;
use crate::embed::{self, Embed};
use crate::groups::{
    channel_json, channels_of, check_channels, is_channel_id, newer_signed, profile_json,
    profile_of, version_of, Channel, GroupList, GroupProfile, HeldProfile,
};
use crate::hub::{Hub, HubEvent};
use crate::moderation::{
    evidence_of, may_ban_by, may_delete_by, may_hide_by, may_remove_by, may_set_report_keys_by,
    may_set_role_by, may_timeout_by, open_report, reason_of, report_dedupe_key, report_keys_of,
    seal_report, verify_evidence, BanBook, BanSwitch, Evidence, HideBook, HideSwitch, Recent,
    Report, ReportKeys, ReportKeysBook, ReportTarget, Timeout, TimeoutBook, MODERATOR_CATEGORY,
    NOTE_MOST, REASON_MOST, REPORTS_KEPT_MOST, REPORTS_PER_MINUTE, REPORT_KEYS_MOST,
    REPORT_REASONS, TIMED_OUT_ASIDE_MOST, TIMEOUT_FOREVER,
};
use crate::pins::{
    comments_open_at, is_message_id, may_pin, may_turn_comments, pin_ids_of, CommentSwitch,
    PinBook, PinList, SwitchBook, PINS_MOST,
};
use crate::push::{self, PushKeys, PushRegistration};
use crate::refused::{Refusal, Refused};
use crate::roster::{Perm, Role, Roster};
use crate::space::Space;
use crate::text::{self, time_of, AHEAD_MOST_MS, NAME_MOST, WORDS_MOST};
use crate::Error;

#[path = "chat_members.rs"]
mod members_chat;
use crate::members::{MemberList, MembersState};
pub use members_chat::Invite;

/// The most messages kept here and handed to someone catching up.
pub const KEEP: usize = 5000;
const ANSWER_MOST: usize = 1000;
/// The most approvals kept for one message, one each from as many signers: a ninth puts out the first one heard.
const APPROVERS_MOST: usize = 8;
/// The most signers whose rules are kept waiting on a roster, one set each: a ninth puts out the first one heard.
const RULES_WAITING_MOST: usize = 8;
/// Approvals handed on in one `amoks`.
const AMOKS_LOT: usize = 100;
/// The most bytes in a message as said, to go in one of the hub's packets (64 KB, sealed) and one lot of a history.
pub const MESSAGE_MOST: usize = 48_000;
/// A history's entry for a signed message carries the message's own fields too, for readers that don't know signed
/// packets, where it stays under this many bytes.
const BOTH_MOST: usize = 24_000;
/// The most bytes in one entry of a history: with more it fits no packet, and the hub closes whoever sends it. A signed
/// message full of quotes can grow past it, its packet being written as a string in the entry.
const ENTRY_MOST: usize = 64_000;
/// The most messages waiting for the post their thread hangs from.
const WAITING_MOST: usize = 1000;
/// The most comments kept aside while comments on their post are off.
const CLOSED_MOST: usize = 1000;
/// Pin lists and comment switches handed on in one `marks`.
const MARKS_LOT: usize = 100;
/// How deep comments nest: a post is 0, a comment on it 1, a reply to the comment 2, a reply to that 3. A message one
/// deeper is refused at the writer and dropped by readers.
pub const THREAD_DEPTH_MOST: usize = 3;
/// The most deleted messages kept as a placeholder for the replies under them.
const GONE_MOST: usize = KEEP;
/// The most characters (Unicode scalar values) in a reaction's emoji.
pub const EMOJI_MOST: usize = 16;
/// The most emoji one person has on one message.
pub const REACTIONS_PER_PERSON: usize = 20;
/// The most reactions kept, the oldest heard going first.
const REACTIONS_MOST: usize = 50_000;
/// Reactions handed on in one `reacts`.
const REACTS_LOT: usize = 100;
/// The most people held as here.
pub const PRESENT_MOST: usize = 1000;
/// How often one asker's catching up is answered: this many times in this long (a device coming back after a dropped
/// connection asks again).
const ANSWERS_MOST: usize = 3;
const ANSWERS_IN: Duration = Duration::from_secs(30);

/// What a signed packet signs: `ghost-hangout signed v1|<chat room>|<kind>|` and `fields`, the packet's fields as a
/// compact JSON object with the signer's public key in `k` (and no `t` or `sg`).
pub fn signed_message(room: &str, kind: &str, fields: &str) -> Vec<u8> {
    format!("ghost-hangout signed v1|{room}|{kind}|{fields}").into_bytes()
}

/// A packet of `kind` (`msg`, `edit`, `del`, `kick`) signed by `keys` for the chat room `room`: the text said in the
/// room, `{"t":"<kind>","sg":"<signature>",` and then `fields` (with `k` added) without its first brace.
pub fn sign_packet(
    keys: &crypto::Keys,
    room: &str,
    kind: &str,
    mut fields: Map<String, Value>,
) -> String {
    fields.remove("t");
    fields.remove("sg");
    fields.insert("k".into(), keys.public_hex().into());
    let body = Value::Object(fields).to_string();
    let sig = hex::encode(keys.sign(&signed_message(room, kind, &body)));
    format!("{{\"t\":\"{kind}\",\"sg\":\"{sig}\",{}", &body[1..])
}

/// Reads a signed packet's text (`clear`) of `kind` said in `room`: its fields and the name of whoever signed it, or
/// `None` where it is not exactly what [sign_packet] writes or its signature doesn't check out.
pub fn open_signed(clear: &str, kind: &str, room: &str) -> Option<(Value, String)> {
    let rest = clear.strip_prefix(&format!("{{\"t\":\"{kind}\",\"sg\":\""))?;
    let sig = rest.get(..128).filter(|s| text::is_hex(s, 128))?;
    let body = format!("{{{}", rest[128..].strip_prefix("\",")?);
    let fields = text::read_json(&body)?;
    let o = fields.as_object()?;
    if o.contains_key("t") || o.contains_key("sg") {
        return None;
    }
    let key = hex::decode(o.get("k")?.as_str().filter(|k| text::is_hex(k, 66))?).ok()?;
    let sig = hex::decode(sig).ok()?;
    crypto::verify(&key, &signed_message(room, kind, &body), &sig)
        .then(|| (fields.clone(), crypto::id_of(&key)))
}

/// A message in a space's chat.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// 16 hex digits, made by its writer.
    pub id: String,
    /// Its writer's name on the hub, as the hub said it.
    pub from: String,
    /// The name its writer wrote under.
    pub name: String,
    /// The words.
    pub text: String,
    /// When it was written, in milliseconds since 1970.
    pub at: u64,
    /// When it was last edited.
    pub edited: Option<u64>,
    /// The message it replies to.
    pub reply_to: Option<String>,
    /// The thread it is in: the id of the post the thread hangs from, at every depth.
    pub thread: Option<String>,
    /// What it answers in its thread: the post for a comment, the comment or reply for a reply (`pa` on the wire, where
    /// that isn't the post). `None` for a post.
    pub parent: Option<String>,
    /// How deep it is: 0 a post, 1 a comment, 2 a reply, 3 a reply to a reply ([THREAD_DEPTH_MOST]). Set by the chat
    /// that takes it; read alone, a reply is taken to be 2.
    pub depth: usize,
    /// Its cards ([crate::embed]): what an app built on Uplink put in it.
    pub embeds: Vec<Embed>,
    /// A post sent with comments off (`nc`): comments under it aren't taken until its writer or a moderator turns them
    /// on.
    pub no_comments: bool,
    /// Everything it said, for what this crate doesn't read yet (files, stickers, polls…).
    pub raw: Value,
    /// Where the automod held or blocked it ([SpaceChat::held]): why. On this install's own message, held: the others
    /// see it only once a moderator lets it through.
    pub automod: Option<Verdict>,
    /// Whether its writer signed it: `from` is then the name of the key that signed, whatever the relay said.
    /// Where false, `from` is only who the relay (or, in a history, a manager of the space) says wrote it.
    pub signed: bool,
    /// The signed packet it came in, to hand on in a history.
    pub packet: Option<String>,
    /// Its latest signed edit's packet, handed on after it.
    pub edit_packet: Option<String>,
    /// On this install's own message, where a moderator hid it for review ([SpaceChat::hide]): who, and when. The
    /// others see it only once it is shown again.
    pub hidden: Option<Hidden>,
}

/// Who hid a message for review, and when ([Message::hidden]).
#[derive(Clone, Debug, PartialEq)]
pub struct Hidden {
    pub by: String,
    pub at: u64,
}

/// What the automod reads of a message: its words, its poll's answers, its files' names, and of each card the title (else
/// its kind, as that is shown then), the words, the footer, the facts and the buttons' labels. What is empty is left out, one
/// to a line. An approval is of exactly this (`automod/README.md`), so every library and the app build it alike.
pub fn automod_text(m: &Message) -> String {
    // The first ten of a list: a poll's answers, the files.
    let ten = |list: &Value| -> Vec<Value> {
        let all = list.as_array().map(Vec::as_slice).unwrap_or(&[]);
        all.iter().take(10).cloned().collect()
    };
    let said = |v: &Value| v.as_str().map(|s| crate::text::trim(s).to_string());
    let mut parts = vec![m.text.clone()];
    parts.extend(ten(&m.raw["pl"]["o"]).iter().filter_map(said));
    parts.extend(ten(&m.raw["a"]).iter().filter_map(|f| said(&f["n"])));
    for e in &m.embeds {
        let head = if e.title.is_empty() {
            &e.kind
        } else {
            &e.title
        };
        parts.extend([head, &e.description, &e.footer].map(String::clone));
        for f in &e.fields {
            parts.push(if f.name.is_empty() {
                f.value.clone()
            } else {
                format!("{} {}", f.name, f.value)
            });
        }
        parts.extend(e.actions.iter().map(|a| a.label.clone()));
    }
    parts.retain(|p| !p.is_empty());
    parts.join("\n")
}

/// A thread's id (`th`, `pa`): 1 to 64 characters, not the message's own; else `None`.
fn thread_id_of(v: &Value, id: &str) -> Option<String> {
    v.as_str()
        .filter(|t| !t.is_empty() && t.chars().count() <= 64 && *t != id)
        .map(String::from)
}

/// A post or a comment and the replies under it ([SpaceChat::tree]), oldest first.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadNode {
    pub id: String,
    /// 0 a post, to [THREAD_DEPTH_MOST].
    pub depth: usize,
    /// `None` where it was deleted and replies stay under it: shown as a placeholder.
    pub message: Option<Message>,
    pub children: Vec<ThreadNode>,
}

/// The reactions with one emoji on a message ([SpaceChat::reactions]).
#[derive(Clone, Debug, PartialEq)]
pub struct ReactionCount {
    pub emoji: String,
    pub count: usize,
    /// Who reacted, first first.
    pub by: Vec<String>,
    /// Whether this install is among them.
    pub mine: bool,
}

/// One person's latest reaction with one emoji on one message, as signed: `on` false where they took it back.
#[derive(Clone, Debug)]
struct Reaction {
    id: String,
    by: String,
    emoji: String,
    on: bool,
    at: u64,
    packet: String,
}

/// A reaction's place: one for each message, writer and emoji.
type ReactionKey = (String, String, String);

/// A deleted message kept as a placeholder, for the replies under it.
#[derive(Clone, Debug)]
struct Gone {
    thread: Option<String>,
    parent: Option<String>,
    depth: usize,
    at: u64,
}

/// Whether `e` is a reaction's emoji: 1 to [EMOJI_MOST] characters, trimmed, with no white space, control or format
/// characters but those emoji are made of (U+200D, and the tags U+E0020–U+E007F of a flag).
pub fn is_emoji(e: &str) -> bool {
    !e.is_empty()
        && e.chars().count() <= EMOJI_MOST
        && e.chars().all(|c| {
            let n = c as u32;
            if n == 0x200d || (0xe0020..=0xe007f).contains(&n) {
                return true;
            }
            let mut b = [0; 4];
            let s: &str = c.encode_utf8(&mut b);
            n >= 0x20 && !(0x7f..0xa0).contains(&n) && !text::is_format(c) && text::trim(s) == s
        })
}

/// A message the automod held or blocked, and why: for a moderator to let through or take away.
#[derive(Clone, Debug, PartialEq)]
pub struct HeldMessage {
    pub message: Message,
    pub verdict: Verdict,
}

impl Message {
    /// Whether its words can be edited: words only, never a poll, a sticker, a plugin's note or a voice message. Only
    /// its writer edits it.
    pub fn editable(&self) -> bool {
        !["pl", "st", "pn"].iter().any(|k| self.raw.get(k).is_some())
            && text::int_in(self.raw.get("vo"), 1, 1).is_none()
    }

    /// As said in the room: who wrote it is not in it, since the hub says who sent it.
    pub fn to_json(&self) -> Value {
        let mut m = json!({"id": self.id, "x": self.text, "at": self.at, "n": self.name});
        if !self.embeds.is_empty() {
            m["x"] = embed::fallback(&self.text, &self.embeds).into();
            m["w"] = self.text.clone().into();
            m["em"] = self.embeds.iter().map(Embed::to_json).collect();
        }
        if let Some(e) = self.edited {
            m["ed"] = e.into();
        }
        if let Some(r) = &self.reply_to {
            m["rp"] = json!({"id": r});
        }
        if let Some(t) = &self.thread {
            m["th"] = t.clone().into();
            if let Some(p) = self.parent.as_ref().filter(|p| *p != t) {
                m["pa"] = p.clone().into();
            }
        } else if self.no_comments {
            m["nc"] = true.into();
        }
        m
    }

    /// From what `from` said; `None` where it is not a message.
    pub fn from_json(j: &Value, from: &str) -> Option<Message> {
        if text::depth(j) > text::MESSAGE_DEPTH_MOST {
            return None;
        }
        let id = j["id"].as_str()?;
        let x = j["x"].as_str()?;
        let at = time_of(j.get("at"))?;
        let embeds = Embed::list_from_json(j.get("em"));
        let extras = j.get("a").is_some()
            || j.get("st").is_some()
            || j.get("pl").is_some()
            || !embeds.is_empty();
        let text = if extras {
            j["w"].as_str().unwrap_or("")
        } else {
            x
        }
        .trim();
        if text.is_empty() && !extras {
            return None;
        }
        let text: String = text.chars().take(WORDS_MOST).collect();
        let thread = thread_id_of(&j["th"], id);
        // `pa` is read as `th` is, and only beside one: anything else is no `pa`, and a comment answers its post.
        let parent = thread
            .as_ref()
            .map(|t| thread_id_of(&j["pa"], id).unwrap_or_else(|| t.clone()));
        let depth = match (&thread, &parent) {
            (None, _) => 0,
            (Some(t), Some(p)) if t == p => 1,
            _ => 2,
        };
        Some(Message {
            id: id.into(),
            from: from.into(),
            name: text::cut(j["n"].as_str().unwrap_or(""), NAME_MOST),
            text,
            at,
            edited: time_of(j.get("ed")),
            reply_to: j["rp"]["id"].as_str().map(String::from),
            no_comments: thread.is_none() && j["nc"] == true,
            thread,
            parent,
            depth,
            embeds,
            raw: j.clone(),
            signed: false,
            packet: None,
            edit_packet: None,
            automod: None,
            hidden: None,
        })
    }

    /// What a history says of it: a signed message by its packet (and its latest signed edit after it), with its own
    /// fields beside the packet where that stays small, for readers that don't know signed packets.
    fn stored(&self) -> Vec<Value> {
        let mut j = if self.raw.is_object() {
            self.raw.clone()
        } else {
            self.to_json()
        };
        if let Some(at) = self.edited {
            // The words as they stand now: what a reader that knows no packets shows.
            let now = self.to_json();
            j["x"] = now["x"].clone();
            // A message with files, a sticker, a poll or cards has its words in `w` ([Message::from_json]).
            if ["a", "st", "pl", "em"].iter().any(|k| j.get(k).is_some()) {
                j["w"] = self.text.clone().into();
            }
            j["ed"] = at.into();
        }
        j["f"] = self.from.clone().into();
        let fits = |j: &Value| j.to_string().len() <= ENTRY_MOST;
        let Some(p) = &self.packet else {
            return if fits(&j) { vec![j] } else { vec![] };
        };
        if let Some(o) = j.as_object_mut() {
            for k in ["k", "t", "sg"] {
                o.remove(k);
            }
            o.insert("p".into(), p.clone().into());
        }
        if j.to_string().len() > BOTH_MOST {
            j = json!({"f": self.from, "p": p});
        }
        let mut out = vec![j];
        if let Some(e) = &self.edit_packet {
            out.push(json!({"f": self.from, "p": e}));
        }
        out.retain(fits);
        out
    }
}

/// Someone in the space's chat.
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub username: Option<String>,
}

/// What happens in a space's chat.
#[derive(Clone, Debug)]
pub enum ChatEvent {
    /// A message, new or caught up on.
    Message(Message),
    /// A message was edited; `from` is its writer. Whoever keeps messages of their own changes theirs only where the
    /// writer is the same: an id says nothing of who it belongs to.
    Edited {
        id: String,
        from: String,
        text: String,
    },
    /// A message was taken away; `from` is its writer, as for [ChatEvent::Edited].
    Deleted { id: String, from: String },
    /// Someone said who they are.
    Hello(Person),
    /// Someone left.
    Left { id: String },
    /// Someone started or stopped typing.
    Typing { id: String, on: bool },
    /// A newer roster was taken.
    Roster(Roster),
    /// Someone reacted to a message with `emoji` (`on`), or took their reaction back.
    Reaction {
        id: String,
        from: String,
        emoji: String,
        on: bool,
    },
    /// The automod held or blocked a message ([SpaceChat::held]); a moderator may let it through.
    Held { message: Message, verdict: Verdict },
    /// A moderator let a held message through: a [ChatEvent::Message] follows. For one's own, held as it went, the
    /// mark is gone ([Message::automod]) and nothing follows: it was shown here all along.
    Released { id: String, by: String },
    /// The space's automod rules changed.
    Automod(AutomodRules),
    /// The pinned messages changed: their ids, pinned message #1 first ([SpaceChat::pins]).
    Pins(Vec<String>),
    /// Comments on post `id` were turned on or off ([SpaceChat::comments_open]).
    Comments { id: String, open: bool },
    /// A group's channels changed ([SpaceChat::channels]).
    Channels(Vec<Channel>),
    /// A group's profile changed ([SpaceChat::profile]).
    Profile(GroupProfile),
    /// A members-only space's member list changed ([SpaceChat::member_list]).
    Members(MemberList),
    /// A members-only space's push keys changed ([SpaceChat::push_keys]): its members' key turned, or the first came.
    /// An app that keeps them for a background push handler ([PushKeys::to_json]) keeps these now. Never said in a
    /// space that isn't members-only, nor at open.
    PushKeys(PushKeys),
    /// A moderator hid message `id` (by `from`) for review, or showed it again (`on` false). For everyone but its writer a
    /// [ChatEvent::Held] or [ChatEvent::Released] comes with it.
    Hidden {
        id: String,
        from: String,
        on: bool,
        by: String,
    },
    /// `member`'s timeout changed: until when they are timed out now (`None`: they aren't), everywhere or in `channel`.
    Timeout {
        member: String,
        until: Option<u64>,
        channel: Option<String>,
    },
    /// `member` was banned by a `ban` packet, or the ban was lifted (`on` false). A roster's bans come in
    /// [ChatEvent::Roster].
    Banned { member: String, on: bool },
    /// A report reached this install, one of the keys reports go to ([SpaceChat::report_keys]).
    Report(Report),
    /// This install was put out of the space.
    Removed { banned: bool },
    /// The relay connection closed (`code` as [HubEvent::Closed] said it).
    Closed { code: Option<u16> },
}

struct State {
    me: String,
    name: String,
    space: Space,
    room: String,
    roster: Roster,
    messages: BTreeMap<(u64, String), Message>,
    by_id: HashMap<String, (u64, String)>,
    present: HashMap<String, Person>,
    /// Messages in a thread whose parent (post, comment or reply) isn't shown yet, by that parent's id.
    waiting: HashMap<String, Vec<Message>>,
    waiting_count: usize,
    /// Deleted messages with replies under them, kept as placeholders, by id (with the order they were kept in).
    gone: HashMap<String, (u64, Gone)>,
    gone_count: u64,
    /// Reactions by message, writer and emoji (with the order they were heard in), and those keys by that order, the
    /// one heard longest ago first.
    reactions: HashMap<ReactionKey, (u64, Reaction)>,
    reaction_order: BTreeMap<u64, ReactionKey>,
    reaction_count: u64,
    /// The writers and emoji of [State::reactions] by message.
    reactions_of: HashMap<String, BTreeSet<(String, String)>>,
    /// Pin lists heard, each signer's newest ([PinBook]).
    pin_book: PinBook,
    /// The pins last told of, to tell only of a change.
    pins_said: Vec<String>,
    /// Comment switches heard, each post's and signer's newest.
    switches: SwitchBook,
    /// Comments not taken while comments on their post are off, the one set aside longest ago first.
    closed: Vec<Message>,
    /// When each asker's catching up was last answered.
    answered: HashMap<String, Vec<Instant>>,
    /// The space's automod rules as signed; `None`: none yet, so the default's.
    automod: Option<SpaceAutomod>,
    /// The rules let go when a roster no longer let their signer set them: what an admin sets next goes on from them.
    automod_gone: Option<SpaceAutomod>,
    /// Deletions refused for want of a role, until a roster comes.
    refused: Refused,
    /// Messages the automod held or blocked, by id (with the order they were held in), until a moderator lets them
    /// through or takes them away.
    held: HashMap<String, (u64, HeldMessage)>,
    held_count: u64,
    /// Approvals heard, by message id (one per signer, their newest, at most [APPROVERS_MOST], the one heard from
    /// longest ago first), and the order the ids first came in: a message may come after its approval, and newcomers
    /// are handed them. Kept per signer, so one who may not let a message through can't, by signing first with a
    /// later edit time, shut out one who may.
    approvals: HashMap<String, Vec<AutomodApproval>>,
    approval_order: VecDeque<String>,
    /// Rules signed by someone the roster doesn't yet let set them, newer than the rules taken: each signer's newest,
    /// at most [RULES_WAITING_MOST], the one heard from longest ago first. The newest of them a roster lets set the rules is
    /// taken with it. Kept per signer, so one who may never set them can't, with a huge version, shut out one who
    /// soon may.
    rules_waiting: Vec<SpaceAutomod>,
    /// A members-only space's list and keys (`chat_members.rs`); `None` in any other space.
    mo: Option<members_chat::ChatMembers>,
    /// This device's push registration and the scope it was made in, to make again when a members-only space's key
    /// turns.
    push_reg: Option<(PushRegistration, String)>,
    /// In a members-only space, the scope of the push keys last told of ([ChatEvent::PushKeys]), whether or not this
    /// device registered; `None` in any other space, which never tells of them.
    push_scope: Option<String>,
    /// In a channel, its group's chat, which holds the roster, the list of channels and the members.
    group: Option<SpaceChat>,
    /// In a channel, the channel as its group's list says it now: the group hands it on whenever the list changes,
    /// so a channel never waits on its group's lock while holding its own.
    channel: Option<Channel>,
    /// In a channel, rosters heard here, to hand to the group once this chat's lock is let go.
    roster_out: Vec<Roster>,
    /// In a group, the chats of its channels open from it, to hand the roster, the list and the keys to.
    channels: Vec<ChannelLink>,
    /// In a group, the list of channels held, and its profile.
    group_list: Option<GroupList>,
    profile: Option<HeldProfile>,
    /// Hide switches on this room's messages.
    hides: HideBook,
    /// Timeouts, bans and where reports go: the group's (or a space's with no channels), shared with its channels.
    /// Locked only while this chat's lock is held, and never holding it while taking another.
    mods: Arc<Mutex<ModBooks>>,
    /// In a channel, timeouts and bans heard here, to hand to the group once this chat's lock is let go.
    mods_out: Vec<ModOut>,
    /// Messages kept aside because their writer was timed out when they wrote them.
    timed_aside: Recent<Message>,
    /// When this install sent its latest reports; and the reports that reached it, one for each reporter and target.
    reports_sent: Vec<u64>,
    reports_heard: Recent<Report>,
}

/// What a group keeps of timeouts, `ban` packets and where reports go, for itself and its channels.
#[derive(Default)]
struct ModBooks {
    timeouts: TimeoutBook,
    bans: BanBook,
    report_keys: ReportKeysBook,
}

/// A timeout or a ban heard in a channel: the group's to take.
enum ModOut {
    Timeout(Timeout),
    Ban(BanSwitch),
}

/// Why a message a moderator hid is held.
fn hidden_verdict() -> Verdict {
    Verdict {
        action: AutomodAction::Hold,
        severity: 0,
        reasons: vec![automod::AutomodReason {
            category: MODERATOR_CATEGORY.into(),
            severity: 0,
            matched: String::new(),
        }],
    }
}

/// Whether `v` is why a message a moderator hid is held.
fn is_hidden_verdict(v: &Verdict) -> bool {
    v.reasons
        .first()
        .is_some_and(|r| r.category == MODERATOR_CATEGORY)
}

/// The signer of the switch on a message heard last, or none: who is named where none counts.
fn last_by(l: &[HideSwitch]) -> String {
    l.last().map(|s| s.by.clone()).unwrap_or_default()
}

/// A channel's chat as its group holds it: never keeping it open.
#[derive(Clone)]
struct ChannelLink {
    hub: Hub,
    state: Weak<Mutex<State>>,
    events: broadcast::Sender<ChatEvent>,
}

impl ChannelLink {
    fn chat(&self) -> Option<SpaceChat> {
        Some(SpaceChat {
            hub: self.hub.clone(),
            state: self.state.upgrade()?,
            events: self.events.clone(),
        })
    }
}

/// What `marks` hands on: pin lists, comment switches, a group's channels and its profile, and the moderation packets.
const MARK_KINDS: [&str; 8] = [
    "pins", "cmts", "group", "gprof", "hide", "tmo", "ban", "rkeys",
];

impl State {
    fn new(me: &str, name: &str, space: Space, roster: Roster) -> State {
        State {
            me: me.to_string(),
            name: name.to_string(),
            room: space.chat_room(),
            space,
            roster,
            messages: BTreeMap::new(),
            by_id: HashMap::new(),
            present: HashMap::new(),
            automod: None,
            automod_gone: None,
            refused: Refused::default(),
            held: HashMap::new(),
            held_count: 0,
            approvals: HashMap::new(),
            approval_order: VecDeque::new(),
            rules_waiting: Vec::new(),
            waiting: HashMap::new(),
            waiting_count: 0,
            gone: HashMap::new(),
            gone_count: 0,
            reactions: HashMap::new(),
            reaction_order: BTreeMap::new(),
            reaction_count: 0,
            reactions_of: HashMap::new(),
            pin_book: PinBook::default(),
            pins_said: vec![],
            switches: SwitchBook::default(),
            closed: vec![],
            answered: HashMap::new(),
            mo: None,
            push_reg: None,
            push_scope: None,
            group: None,
            channel: None,
            roster_out: vec![],
            channels: vec![],
            group_list: None,
            profile: None,
            hides: HideBook::default(),
            mods: Arc::default(),
            mods_out: vec![],
            timed_aside: Recent::default(),
            reports_sent: vec![],
            reports_heard: Recent::default(),
        }
    }

    /// Whether `id` may post here: one who may chat, and in a channel for posts, one who hosts the group.
    fn may_post(&self, id: &str) -> bool {
        self.roster.can(id, Perm::Chat)
            && self
                .channel
                .as_ref()
                .is_none_or(|c| c.kind == "chat" || push::is_leader(&self.roster, id))
    }

    fn add(&mut self, m: Message) -> bool {
        if self.by_id.contains_key(&m.id) {
            return false;
        }
        let key = (m.at, m.id.clone());
        self.by_id.insert(m.id.clone(), key.clone());
        // Shown again (let through after an edit held it, or said again after its deletion): no longer a placeholder.
        self.gone.remove(&m.id);
        self.messages.insert(key, m);
        while self.messages.len() > KEEP {
            if let Some((k, m)) = self.messages.pop_first() {
                self.by_id.remove(&m.id);
                let _ = k;
            }
        }
        true
    }

    fn get(&self, id: &str) -> Option<&Message> {
        self.by_id.get(id).and_then(|k| self.messages.get(k))
    }

    /// The key this space's pushes are named and sealed with ([PushKeys::of]): the space's key. A space whose members'
    /// key turns when someone is put out (members-only spaces) names that one here, so the removed are left registered
    /// where nobody hints any more.
    ///
    /// In a members-only space, the newest epoch's key held: a removed member is never given the next, so the hints said
    /// after are named and sealed where they are not.
    fn push_key(&self) -> [u8; 32] {
        if let Some(k) = self.mo.as_ref().and_then(|mo| mo.key(mo.st.newest_key())) {
            return k;
        }
        self.space.key()
    }

    // --- the automod (automod/README.md) ------------------------------------------------------------------------

    /// The space's automod rules: as its owner or an admin set them, else the default.
    fn rules(&self) -> &AutomodRules {
        self.automod.as_ref().map_or(&DEFAULT_RULES, |a| &a.rules)
    }

    /// Whose messages the automod doesn't look at: the owner's, and those of whoever may manage messages.
    fn exempt(&self, id: &str) -> bool {
        self.roster.is_owner(id) || self.roster.can(id, Perm::ManageMessages)
    }

    /// `name` as others are shown it: a stand-in where the automod finds it unfit.
    fn shown_name(&self, id: &str, name: &str) -> String {
        if id == self.me || self.exempt(id) || automod::check_name(name, self.rules()).ok {
            name.to_string()
        } else {
            automod::stand_in(id)
        }
    }

    /// Why `msg` is held or blocked; `None` where it is shown (its writer's own, a moderator's, let through, or fine).
    fn verdict(&self, msg: &Message) -> Option<Verdict> {
        if msg.from == self.me {
            return None;
        }
        // Hidden by a moderator: held, whoever wrote it, until it is shown again.
        if self.hidden_by(msg).is_some() {
            return Some(hidden_verdict());
        }
        if self.exempt(&msg.from) {
            return None;
        }
        if self.let_through(msg) {
            return None;
        }
        let v = automod::check(&automod_text(msg), self.rules());
        (v.action != AutomodAction::Allow).then_some(v)
    }

    /// Whether one of the approvals heard lets `msg` through: given for it as it stands now, words and all, by someone
    /// who, under the roster now, may let its writer's messages through.
    fn let_through(&self, msg: &Message) -> bool {
        let edited = msg.edited.unwrap_or(0);
        self.approvals.get(&msg.id).is_some_and(|all| {
            let text = automod_text(msg);
            all.iter()
                .any(|a| a.covers(edited, &text) && a.counts_for(&msg.from, &self.roster))
        })
    }

    fn hold(&mut self, message: Message, verdict: Verdict) {
        self.held_count += 1;
        let id = message.id.clone();
        self.held
            .insert(id, (self.held_count, HeldMessage { message, verdict }));
        // The newest kept, as many as the chat keeps.
        while self.held.len() > KEEP {
            let oldest = self
                .held
                .iter()
                .min_by_key(|(_, (n, _))| *n)
                .map(|(id, _)| id.clone());
            let Some(oldest) = oldest else { break };
            self.held.remove(&oldest);
        }
    }

    /// Takes `m`, heard or handed on, where the roster lets its writer write it and what it answers is shown (kept for
    /// later where that isn't shown yet): shown, or held for review.
    fn take(&mut self, mut m: Message, ev: &broadcast::Sender<ChatEvent>) {
        if self.by_id.contains_key(&m.id)
            || self.held.contains_key(&m.id)
            || m.at > now_ms() + AHEAD_MOST_MS
        {
            return;
        }
        // Written while its writer was timed out: kept aside, looked at again when their timeouts change.
        if self.timed_out_at(&m.from, m.at).is_some() {
            self.aside_timed_out(m);
            return;
        }
        let Some(post) = m.thread.clone() else {
            m.depth = 0;
            if self.may_post(&m.from) {
                self.consider(m, ev);
            }
            return;
        };
        let parent_id = m.parent.clone().unwrap_or_else(|| post.clone());
        // What it answers, shown (or kept as a placeholder), else held: the post it hangs from, and its depth.
        let place = |thread: &Option<String>, depth: usize| {
            (thread.clone().unwrap_or_else(|| parent_id.clone()), depth)
        };
        let shown = self
            .get(&parent_id)
            .map(|p| place(&p.thread, p.depth))
            .or_else(|| {
                self.gone
                    .get(&parent_id)
                    .map(|(_, g)| place(&g.thread, g.depth))
            });
        let parent = shown.clone().or_else(|| {
            self.held
                .get(&parent_id)
                .map(|(_, h)| place(&h.message.thread, h.message.depth))
        });
        // Under a message of the same post, at most THREAD_DEPTH_MOST deep: a comment under its post, a reply under a
        // comment or reply of the post `th` names.
        if parent.is_some_and(|(p, d)| p != post || d >= THREAD_DEPTH_MOST) {
            return;
        }
        if let Some((_, d)) = shown {
            m.depth = d + 1;
            if !self.roster.can(&m.from, Perm::Comment) {
                return;
            }
            // Written while comments on its post were off: kept aside, and taken if they are turned on.
            if self.get(&post).is_some_and(|p| !self.open_at(p, m.at)) {
                self.set_aside(m);
                return;
            }
            self.consider(m, ev);
            return;
        }
        // What it answers isn't here yet, or the automod holds it: it waits.
        self.wait(parent_id, m);
    }

    fn wait(&mut self, parent_id: String, m: Message) {
        if self.waiting_count < WAITING_MOST {
            let lot = self.waiting.entry(parent_id).or_default();
            if lot.iter().all(|w| w.id != m.id) {
                self.waiting_count += 1;
                lot.push(m);
            }
        }
    }

    /// Takes again what waited for `id`, now shown: each is looked at as if it came now.
    fn unwait(&mut self, id: &str, ev: &broadcast::Sender<ChatEvent>) {
        let lot = self.waiting.remove(id).unwrap_or_default();
        self.waiting_count -= lot.len();
        // Another's may have come under its id while it waited: take passes over it.
        for c in lot {
            self.take(c, ev);
        }
    }

    /// Shows `m`, or holds it for review where the automod says so.
    fn consider(&mut self, mut m: Message, ev: &broadcast::Sender<ChatEvent>) {
        m.name = self.shown_name(&m.from, &m.name);
        if let Some(verdict) = self.verdict(&m) {
            m.automod = Some(verdict.clone());
            self.hold(m.clone(), verdict.clone());
            let _ = ev.send(ChatEvent::Held {
                message: m,
                verdict,
            });
            return;
        }
        self.show(m, ev);
    }

    /// Puts `m` in the timeline, and what was waiting for it, each looked at in turn.
    fn show(&mut self, m: Message, ev: &broadcast::Sender<ChatEvent>) {
        if !self.add(m.clone()) {
            return;
        }
        let id = m.id.clone();
        let _ = ev.send(ChatEvent::Message(m));
        self.unwait(&id, ev);
    }

    fn release(&mut self, id: &str, by: &str, ev: &broadcast::Sender<ChatEvent>) {
        let Some((_, h)) = self.held.remove(id) else {
            return;
        };
        let mut msg = h.message;
        msg.automod = None;
        let _ = ev.send(ChatEvent::Released {
            id: id.into(),
            by: by.into(),
        });
        self.show(msg, ev);
    }

    /// The writer of message `id`, shown or held, where it is known here.
    fn writer_of(&self, id: &str) -> Option<&str> {
        self.get(id)
            .or_else(|| self.held.get(id).map(|(_, h)| &h.message))
            .map(|m| m.from.as_str())
    }

    /// An approval, its signature checked: kept beside any others for the message, one per signer.
    fn take_approval(&mut self, a: AutomodApproval, ev: &broadcast::Sender<ChatEvent>) {
        // For a message known here, only one whose signer may let its writer's messages through is kept.
        if let Some(writer) = self.writer_of(&a.id) {
            if !a.counts_for(writer, &self.roster) {
                return;
            }
        }
        // Nor one of other words under the same id and time.
        let here = self
            .get(&a.id)
            .or_else(|| self.held.get(&a.id).map(|(_, h)| &h.message));
        if here.is_some_and(|m| {
            a.edited == m.edited.unwrap_or(0) && !a.covers(a.edited, &automod_text(m))
        }) {
            return;
        }
        let (id, by) = (a.id.clone(), a.by.clone());
        if !self.approvals.contains_key(&id) {
            self.approval_order.push_back(id.clone());
        }
        let all = self.approvals.entry(id.clone()).or_default();
        // A signer's newer one takes the place of theirs, at the back.
        if let Some(i) = all.iter().position(|x| x.by == a.by) {
            let had = &all[i];
            if had.edited > a.edited || (had.edited == a.edited && had.words == a.words) {
                return;
            }
            all.remove(i);
        }
        all.push(a);
        if all.len() > APPROVERS_MOST {
            all.remove(0);
        }
        while self.approvals.len() > KEEP {
            let Some(old) = self.approval_order.pop_front() else {
                break;
            };
            self.approvals.remove(&old);
        }
        let msg = self.held.get(&id).map(|(_, h)| h.message.clone());
        if let Some(msg) = msg {
            if self.verdict(&msg).is_none() {
                self.release(&id, &by, ev);
            }
        }
        // This install's own, held as it went: no longer marked once let through.
        if let Some(k) = self.by_id.get(&id).cloned() {
            let own = self.messages[&k].from == self.me;
            if own && self.messages[&k].automod.is_some() && self.let_through(&self.messages[&k]) {
                self.messages.get_mut(&k).unwrap().automod = None;
                // Told so: it was shown here all along, so no `Message` follows.
                let _ = ev.send(ChatEvent::Released { id, by });
            }
        }
    }

    /// What is held, looked at again (new rules, or a roster that may make its writer, or whoever let it through, a
    /// moderator): shown where it is fine now. `by` is who is named as letting it through.
    fn look_again(&mut self, by: &str, ev: &broadcast::Sender<ChatEvent>) {
        let mut ids: Vec<(u64, String)> = self
            .held
            .iter()
            .map(|(id, (n, _))| (*n, id.clone()))
            .collect();
        ids.sort();
        for (_, id) in ids {
            let msg = self.held[&id].1.message.clone();
            match self.verdict(&msg) {
                None => self.release(&id, by, ev),
                Some(v) => {
                    let h = &mut self.held.get_mut(&id).unwrap().1;
                    h.message.automod = Some(v.clone());
                    h.verdict = v;
                }
            }
        }
    }

    fn take_automod(&mut self, a: SpaceAutomod, ev: &broadcast::Sender<ChatEvent>) {
        let (rules, by) = (a.rules.clone(), a.by.clone());
        // What these overtake has nothing left to wait for.
        self.rules_waiting.retain(|w| w.newer_than(Some(&a)));
        self.automod = Some(a);
        self.automod_gone = None;
        let _ = ev.send(ChatEvent::Automod(rules));
        // What the new rules let through is shown now.
        self.look_again(&by, ev);
    }

    /// Rules heard: taken where they are newer and their signer may set them; kept waiting where the signature checks
    /// out but the roster doesn't let its signer set them (yet: the roster naming them admin may come after).
    fn heard_automod(&mut self, a: SpaceAutomod, ev: &broadcast::Sender<ChatEvent>) {
        if !a.newer_than(self.automod.as_ref()) || !a.signed_in(&self.room, &self.roster) {
            return;
        }
        if self.roster.can_manage(&a.by) {
            self.take_automod(a, ev);
            return;
        }
        // A signer's newer rules take the place of theirs, at the back.
        if let Some(i) = self.rules_waiting.iter().position(|w| w.by == a.by) {
            if !a.newer_than(Some(&self.rules_waiting[i])) {
                return;
            }
            self.rules_waiting.remove(i);
        }
        self.rules_waiting.push(a);
        if self.rules_waiting.len() > RULES_WAITING_MOST {
            self.rules_waiting.remove(0);
        }
    }

    /// A newer roster, believed: rules waiting on it are taken where it lets their signer set them, and what is held
    /// is looked at again.
    fn take_roster(&mut self, r: Roster, ev: &broadcast::Sender<ChatEvent>) {
        // Who may turn comments off may have changed: as they stood before it, to tell of a change.
        let switched: Vec<(String, bool)> = self
            .switches
            .posts()
            .into_iter()
            .map(|id| {
                let open = self.comments_open(&id);
                (id, open)
            })
            .collect();
        let was_banned = std::mem::take(&mut self.roster.also_banned);
        self.roster = r.clone();
        // Who is banned by a `ban` packet, as this roster says: in a group, before it is handed to its channels.
        if self.group.is_none() {
            let now = self.mods.lock().unwrap().bans.banned(&self.roster);
            self.roster.also_banned = now.clone();
            self.banned_changed(&was_banned, &now, ev);
        }
        let by = r.by.clone().unwrap_or_default();
        let _ = ev.send(ChatEvent::Roster(r));
        // A group hands its roster to its channels: a group locks a channel, never the other way round.
        for link in self.channels.clone() {
            let Some(state) = link.state.upgrade() else {
                continue;
            };
            let mut c = state.lock().unwrap();
            if self.roster.replaces(&c.roster) {
                c.take_roster(self.roster.clone(), &link.events);
            }
        }
        // Deletions heard before it from who it lets delete, before anything held is let through.
        for (from, f) in self.refused.take() {
            let held = self.held.get(&f.id).map(|(_, h)| &h.message);
            let Some(m) = self.get(&f.id).or(held) else {
                continue;
            };
            if above(&self.roster, &f.by, &m.from) && may_delete(&self.roster, &f.by, f.signed, m) {
                self.drop_id(&f.id, ev);
            } else {
                self.refused.add(&from, f);
            }
        }
        // Rules whose signer this roster no longer lets set them are let go, as a newcomer wouldn't take them.
        let gone = self
            .automod
            .as_ref()
            .is_some_and(|a| !self.roster.can_manage(&a.by));
        if gone {
            self.automod_gone = self.automod.take();
        }
        // The newest of the rules waiting whose signer this roster lets set them (their signatures were checked when
        // they came): taken where newer than the rules held, which drops what they overtake and looks at what is held.
        let mut best: Option<&SpaceAutomod> = None;
        for w in self
            .rules_waiting
            .iter()
            .chain(&self.automod_gone)
            .filter(|w| self.roster.can_manage(&w.by))
        {
            if w.newer_than(best) {
                best = Some(w);
            }
        }
        if let Some(w) = best
            .filter(|w| w.newer_than(self.automod.as_ref()))
            .cloned()
        {
            self.take_automod(w, ev);
        } else {
            if gone {
                let _ = ev.send(ChatEvent::Automod(self.rules().clone()));
            }
            if !self.held.is_empty() {
                self.look_again(&by, ev);
            }
        }
        // Who may pin, and who may turn comments off, as this roster says.
        self.pins_may_have_changed(ev);
        for (id, was) in switched {
            self.look_again_under(&id, was, ev);
        }
        // Who may hide and who may time out, as this roster says.
        for id in self.hides.ids() {
            self.look_again_hidden(&id, ev);
        }
        let members = self.mods.lock().unwrap().timeouts.members();
        for to in members {
            self.look_again_timed_out(&to, ev);
        }
    }

    // --- pinned messages and comments turned off (pins.rs) -----------------------------------------------------

    /// The ids of the pinned messages, pinned message #1 first.
    fn pins(&self) -> Vec<String> {
        self.pin_book
            .current(&self.roster)
            .map(|l| l.ids.clone())
            .unwrap_or_default()
    }

    fn take_pins(&mut self, l: PinList, ev: &broadcast::Sender<ChatEvent>) {
        if self.pin_book.take(l, &self.roster) {
            self.pins_may_have_changed(ev);
        }
    }

    fn pins_may_have_changed(&mut self, ev: &broadcast::Sender<ChatEvent>) {
        let now = self.pins();
        if now != self.pins_said {
            self.pins_said = now.clone();
            let _ = ev.send(ChatEvent::Pins(now));
        }
    }

    fn open_at(&self, post: &Message, at: u64) -> bool {
        let off = self.channel.as_ref().is_some_and(|c| c.no_comments);
        self.open_at_in(post, at, off)
    }

    fn open_at_in(&self, post: &Message, at: u64, channel_off: bool) -> bool {
        comments_open_at(
            &post.from,
            post.at,
            post.no_comments,
            self.switches.of(&post.id),
            &self.roster,
            at,
            channel_off,
        )
    }

    /// Whether comments on post `id` are on, by the newest switch that counts. True for a post not held.
    fn comments_open(&self, id: &str) -> bool {
        self.get(id).is_none_or(|p| self.open_at(p, u64::MAX))
    }

    fn take_switch(&mut self, s: CommentSwitch, ev: &broadcast::Sender<ChatEvent>) {
        let id = s.id.clone();
        let was = self.comments_open(&id);
        if self.switches.take(s) {
            self.look_again_under(&id, was, ev);
        }
    }

    /// Keeps aside a comment written while comments on its post were off.
    fn set_aside(&mut self, m: Message) {
        self.closed.retain(|x| x.id != m.id);
        self.closed.push(m);
        while self.closed.len() > CLOSED_MOST {
            self.closed.remove(0);
        }
    }

    /// Looks again at what is under post `id` after its switches or the roster changed: what is now closed is taken
    /// out of sight (deepest and latest first, so no placeholder is left), and what is now open is taken again. Tells
    /// of a change from `was`.
    fn look_again_under(&mut self, id: &str, was: bool, ev: &broadcast::Sender<ChatEvent>) {
        let Some(post) = self.get(id).cloned() else {
            return;
        };
        let mut shut: Vec<Message> = self
            .messages
            .values()
            .chain(self.held.values().map(|(_, h)| &h.message))
            .filter(|x| x.thread.as_deref() == Some(id) && !self.open_at(&post, x.at))
            .cloned()
            .collect();
        shut.sort_by(|a, b| (b.depth, b.at, &b.id).cmp(&(a.depth, a.at, &a.id)));
        for mut x in shut {
            self.drop_id(&x.id, ev);
            x.automod = None;
            self.set_aside(x);
        }
        let (mut back, keep): (Vec<Message>, Vec<Message>) = std::mem::take(&mut self.closed)
            .into_iter()
            .partition(|x| x.thread.as_deref() == Some(id) && self.open_at(&post, x.at));
        self.closed = keep;
        back.sort_by(|a, b| (a.depth, a.at, &a.id).cmp(&(b.depth, b.at, &b.id)));
        for x in back {
            self.take(x, ev);
        }
        let open = self.comments_open(id);
        if open != was {
            let _ = ev.send(ChatEvent::Comments {
                id: id.into(),
                open,
            });
        }
    }

    /// The pin list that counts, a group's channels and profile, and the switches on the messages `ids`: to hand on
    /// with a history.
    fn mark_packets<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> Vec<Value> {
        let mut out: Vec<Value> = vec![];
        if let Some(l) = self.pin_book.current(&self.roster) {
            out.push(l.packet.clone().into());
        }
        if let Some(l) = &self.group_list {
            out.push(l.packet.clone().into());
        }
        if let Some(p) = &self.profile {
            out.push(p.packet.clone().into());
        }
        for id in ids {
            out.extend(
                self.switches
                    .of(id)
                    .iter()
                    .map(|s| Value::from(s.packet.clone())),
            );
            // Hide switches on what was handed on.
            out.extend(
                self.hides
                    .of(id)
                    .iter()
                    .map(|s| Value::from(s.packet.clone())),
            );
        }
        // And, in the group's room, timeouts, bans and where reports go.
        if self.group.is_none() {
            let b = self.mods.lock().unwrap();
            out.extend(
                b.timeouts
                    .all()
                    .iter()
                    .map(|t| Value::from(t.packet.clone())),
            );
            out.extend(b.bans.all().iter().map(|x| Value::from(x.packet.clone())));
            if let Some(l) = b.report_keys.current(&self.roster) {
                out.push(l.packet.clone().into());
            }
        }
        out
    }

    // --- moderation (moderation.rs) ------------------------------------------------------------------------------

    /// The switch that hides `m` now, where one does.
    fn hidden_by(&self, m: &Message) -> Option<&HideSwitch> {
        self.hides
            .current(&self.roster, &m.id, &m.from)
            .filter(|s| s.on)
    }

    fn take_hide(&mut self, s: HideSwitch, ev: &broadcast::Sender<ChatEvent>) {
        let id = s.id.clone();
        if self.hides.take(s) {
            self.look_again_hidden(&id, ev);
        }
    }

    /// Looks again at whether message `id` is hidden: taken out of sight (what is under it waiting for it), or shown
    /// again.
    fn look_again_hidden(&mut self, id: &str, ev: &broadcast::Sender<ChatEvent>) {
        let shown = self.get(id).cloned();
        let held = self.held.get(id).map(|(_, h)| h.clone());
        let Some(m) = shown
            .clone()
            .or_else(|| held.as_ref().map(|h| h.message.clone()))
        else {
            return;
        };
        let h = self.hidden_by(&m).cloned();
        let by = h
            .as_ref()
            .map_or_else(|| last_by(self.hides.of(id)), |h| h.by.clone());
        let told = ChatEvent::Hidden {
            id: id.into(),
            from: m.from.clone(),
            on: h.is_some(),
            by: by.clone(),
        };
        if m.from == self.me {
            // The writer's own: still shown to them, marked.
            let mark = h.as_ref().map(|h| Hidden {
                by: h.by.clone(),
                at: h.at,
            });
            let was = m.hidden.is_some();
            if let Some(k) = self.by_id.get(id).cloned() {
                self.messages.get_mut(&k).unwrap().hidden = mark;
            } else if let Some((_, x)) = self.held.get_mut(id) {
                x.message.hidden = mark;
            }
            if was != h.is_some() {
                let _ = ev.send(told);
            }
            return;
        }
        if let (Some(_), Some(h)) = (&shown, &h) {
            // Replies under it wait for it, as under a held message: deepest first, so no placeholder is left.
            let mut under: Vec<Message> = self
                .messages
                .values()
                .filter(|x| self.hangs_from(x, id))
                .cloned()
                .collect();
            under.sort_by(|a, b| (b.depth, b.at, &b.id).cmp(&(a.depth, a.at, &a.id)));
            for x in under {
                self.drop_id(&x.id, ev);
                let parent = x
                    .parent
                    .clone()
                    .or_else(|| x.thread.clone())
                    .unwrap_or_default();
                self.wait(parent, x);
            }
            self.drop_id(id, ev);
            let from = m.from.clone();
            let mut m = m;
            let v = hidden_verdict();
            m.automod = Some(v.clone());
            self.hold(m.clone(), v.clone());
            let _ = ev.send(ChatEvent::Held {
                message: m,
                verdict: v,
            });
            let _ = ev.send(ChatEvent::Hidden {
                id: id.into(),
                from,
                on: true,
                by: h.by.clone(),
            });
        } else if let Some(held) = held {
            let was = is_hidden_verdict(&held.verdict);
            match self.verdict(&m) {
                None => self.release(id, &by, ev),
                Some(v) => {
                    let x = &mut self.held.get_mut(id).unwrap().1;
                    x.message.automod = Some(v.clone());
                    x.verdict = v;
                }
            }
            if was != h.is_some() {
                let _ = ev.send(told);
            }
        }
    }

    /// Whether `x` is under message `id` in its thread, at any depth.
    fn hangs_from(&self, x: &Message, id: &str) -> bool {
        let mut p = x.parent.clone().or_else(|| x.thread.clone());
        for _ in 0..=THREAD_DEPTH_MOST {
            let Some(at) = p else { return false };
            if at == id {
                return true;
            }
            p = match (self.get(&at), self.gone.get(&at)) {
                (Some(up), _) => up.parent.clone().or_else(|| up.thread.clone()),
                (None, Some((_, g))) => g.parent.clone().or_else(|| g.thread.clone()),
                _ => None,
            };
        }
        false
    }

    /// The channel this chat is, where it is one.
    fn channel_id(&self) -> Option<String> {
        self.space.channel_of.as_ref().map(|c| c.id.clone())
    }

    /// The timeout that held `who` at time `at` here, where one did.
    fn timed_out_at(&self, who: &str, at: u64) -> Option<Timeout> {
        let ch = self.channel_id();
        let b = self.mods.lock().unwrap();
        b.timeouts.at(&self.roster, who, ch.as_deref(), at).cloned()
    }

    /// Refuses where this install is timed out now.
    fn must_not_be_timed_out(&self) -> Result<(), Error> {
        let Some(t) = self.timed_out_at(&self.me, now_ms()) else {
            return Ok(());
        };
        let until = if t.until >= TIMEOUT_FOREVER || t.until > 8_640_000_000_000_000 {
            "it is lifted".to_string()
        } else {
            text::iso_time(t.until)
        };
        Err(Error::Other(format!(
            "not allowed: you are timed out until {until}"
        )))
    }

    /// In the group: keeps timeout `t`, and looks again at what its member wrote, here and in every channel open.
    fn take_timeout(&mut self, t: Timeout, ev: &broadcast::Sender<ChatEvent>) {
        if !self.mods.lock().unwrap().timeouts.take(t.clone()) {
            return;
        }
        self.timeout_changed(&t, ev);
        for link in self.channels.clone() {
            let Some(state) = link.state.upgrade() else {
                continue;
            };
            state.lock().unwrap().timeout_changed(&t, &link.events);
        }
    }

    /// Looks again at what `t`'s member wrote here, and tells of their timeout now where `t` is about this chat.
    fn timeout_changed(&mut self, t: &Timeout, ev: &broadcast::Sender<ChatEvent>) {
        self.look_again_timed_out(&t.to, ev);
        let ch = self.channel_id();
        if t.ch.is_some() && t.ch != ch {
            return;
        }
        let now = self.timed_out_at(&t.to, now_ms());
        let _ = ev.send(ChatEvent::Timeout {
            member: t.to.clone(),
            until: now.map(|n| n.until),
            channel: ch,
        });
    }

    fn aside_timed_out(&mut self, m: Message) {
        let id = m.id.clone();
        self.timed_aside.put(&id, m, TIMED_OUT_ASIDE_MOST);
    }

    /// Takes out of sight what `to` wrote while timed out, deepest and latest first, and takes again what no timeout
    /// holds now.
    fn look_again_timed_out(&mut self, to: &str, ev: &broadcast::Sender<ChatEvent>) {
        let mut out: Vec<Message> = self
            .messages
            .values()
            .chain(self.held.values().map(|(_, h)| &h.message))
            .filter(|x| x.from == to && self.timed_out_at(to, x.at).is_some())
            .cloned()
            .collect();
        out.sort_by(|a, b| (b.depth, b.at, &b.id).cmp(&(a.depth, a.at, &a.id)));
        for mut x in out {
            self.drop_id(&x.id, ev);
            x.automod = None;
            self.aside_timed_out(x);
        }
        let mut back: Vec<Message> = self
            .timed_aside
            .values()
            .filter(|x| x.from == to && self.timed_out_at(to, x.at).is_none())
            .cloned()
            .collect();
        back.sort_by(|a, b| (a.depth, a.at, &a.id).cmp(&(b.depth, b.at, &b.id)));
        for x in back {
            self.timed_aside.remove(&x.id);
            self.take(x, ev);
        }
    }

    /// In the group: keeps `ban` packet `b`, and bans by it whoever it bans now.
    fn take_ban(&mut self, b: BanSwitch, ev: &broadcast::Sender<ChatEvent>) {
        if self.mods.lock().unwrap().bans.take(b) {
            self.apply_bans(ev);
        }
    }

    /// In the group: who the `ban` packets ban by the roster held, here and in every channel open.
    fn apply_bans(&mut self, ev: &broadcast::Sender<ChatEvent>) {
        let now = self.mods.lock().unwrap().bans.banned(&self.roster);
        let was = std::mem::replace(&mut self.roster.also_banned, now.clone());
        for link in self.channels.clone() {
            if let Some(state) = link.state.upgrade() {
                state.lock().unwrap().roster.also_banned = now.clone();
            }
        }
        self.banned_changed(&was, &now, ev);
    }

    /// Tells of who is banned by a `ban` packet now, and no longer, from `was` to `now`.
    fn banned_changed(
        &self,
        was: &BTreeSet<String>,
        now: &BTreeSet<String>,
        ev: &broadcast::Sender<ChatEvent>,
    ) {
        for id in now.difference(was) {
            let _ = ev.send(ChatEvent::Banned {
                member: id.clone(),
                on: true,
            });
        }
        for id in was.difference(now) {
            let _ = ev.send(ChatEvent::Banned {
                member: id.clone(),
                on: false,
            });
        }
    }

    /// A report that reached this install about this room: kept, one for each reporter and target.
    fn take_report(&mut self, r: Report, ev: &broadcast::Sender<ChatEvent>) {
        let key = report_dedupe_key(&r);
        if self.reports_heard.contains(&key) {
            return;
        }
        self.reports_heard.put(&key, r.clone(), REPORTS_KEPT_MOST);
        let _ = ev.send(ChatEvent::Report(r));
    }

    /// The keys reports here go to: the newest list that counts, else the owner's key; none in a space with no owner.
    fn report_keys(&self) -> Vec<String> {
        let b = self.mods.lock().unwrap();
        match b.report_keys.current(&self.roster) {
            Some(l) => l.keys.clone(),
            None if !self.space.owner.is_empty() => vec![self.space.owner.clone()],
            None => vec![],
        }
    }

    // --- groups and channels (groups.rs) --------------------------------------------------------------------------

    fn take_group_list(&mut self, l: GroupList, ev: &broadcast::Sender<ChatEvent>) {
        let held = self
            .group_list
            .as_ref()
            .map(|h| (h.v, h.at, h.packet.as_str()));
        if !newer_signed(l.v, l.at, &l.packet, held) {
            return;
        }
        let channels = l.channels.clone();
        self.group_list = Some(l);
        let _ = ev.send(ChatEvent::Channels(channels.clone()));
        // Each channel open from it is handed its entry; where its comments were turned off or on, every post in it is
        // looked at again.
        for link in self.channels.clone() {
            let Some(state) = link.state.upgrade() else {
                continue;
            };
            let mut c = state.lock().unwrap();
            let Some(id) = c.space.channel_of.as_ref().map(|x| x.id.clone()) else {
                continue;
            };
            let was = c.channel.as_ref().is_some_and(|x| x.no_comments);
            c.channel = channels.iter().find(|x| x.id == id).cloned();
            if c.channel.as_ref().is_some_and(|x| x.no_comments) == was {
                continue;
            }
            let posts: Vec<Message> = c
                .messages
                .values()
                .filter(|m| m.thread.is_none())
                .cloned()
                .collect();
            for post in posts {
                let open = c.open_at_in(&post, u64::MAX, was);
                c.look_again_under(&post.id, open, &link.events);
            }
        }
    }

    fn take_profile(&mut self, p: HeldProfile, ev: &broadcast::Sender<ChatEvent>) {
        let held = self
            .profile
            .as_ref()
            .map(|h| (h.v, h.at, h.packet.as_str()));
        if !newer_signed(p.v, p.at, &p.packet, held) {
            return;
        }
        let profile = p.profile.clone();
        self.profile = Some(p);
        let _ = ev.send(ChatEvent::Profile(profile));
    }

    /// Takes a message away, held or shown.
    fn drop_id(&mut self, id: &str, ev: &broadcast::Sender<ChatEvent>) {
        let gone = match self.held.remove(id) {
            Some((_, h)) => Some(h.message),
            None => {
                let m = self.by_id.remove(id).and_then(|k| self.messages.remove(&k));
                // Replies under it stay, under a placeholder.
                if let Some(m) = &m {
                    let under = |x: &Message| x.parent.as_deref() == Some(id);
                    if self.messages.values().any(under)
                        || self.held.values().any(|(_, h)| under(&h.message))
                    {
                        let g = Gone {
                            thread: m.thread.clone(),
                            parent: m.parent.clone(),
                            depth: m.depth,
                            at: m.at,
                        };
                        self.gone_count += 1;
                        let n = self.gone.get(id).map_or(self.gone_count, |(n, _)| *n);
                        self.gone.insert(id.to_string(), (n, g));
                        while self.gone.len() > GONE_MOST {
                            let oldest = self
                                .gone
                                .iter()
                                .min_by_key(|(_, (n, _))| *n)
                                .map(|(id, _)| id.clone());
                            let Some(oldest) = oldest else { break };
                            self.gone.remove(&oldest);
                        }
                    }
                }
                m
            }
        };
        if let Some(m) = gone {
            let _ = ev.send(ChatEvent::Deleted {
                id: id.into(),
                from: m.from,
            });
        }
    }

    // --- threads ------------------------------------------------------------------------------------------------

    /// Where a message sent in `thread` goes: the post it hangs from and its depth. `thread` may be a post, a comment
    /// or a reply here, down to [THREAD_DEPTH_MOST]; one not here is taken to be a post, as ever.
    fn thread_for(&self, thread: Option<&str>) -> Result<(Option<String>, usize), Error> {
        let Some(t) = thread else {
            return Ok((None, 0));
        };
        let under = self
            .get(t)
            .or_else(|| self.held.get(t).map(|(_, h)| &h.message))
            .map(|m| (m.thread.clone(), m.depth))
            .or_else(|| self.gone.get(t).map(|(_, g)| (g.thread.clone(), g.depth)));
        match under {
            Some((_, d)) if d >= THREAD_DEPTH_MOST => Err(Error::Other(format!(
                "too deep: replies nest {THREAD_DEPTH_MOST} levels at most"
            ))),
            Some((post, d)) => Ok((Some(post.unwrap_or_else(|| t.to_string())), d + 1)),
            // Not here: a comment on it, as ever.
            None => Ok((Some(t.to_string()), 1)),
        }
    }

    /// The post `id` (or a comment or reply) and everything under it, oldest first at each level by when written and
    /// then id. A deleted message with replies under it is a node with no message; one with none is left out.
    fn tree(&self, id: &str) -> Option<ThreadNode> {
        type Under<'a> = HashMap<&'a str, Vec<(u64, &'a str, Option<&'a Message>, usize)>>;
        let mut under: Under = HashMap::new();
        for m in self.messages.values() {
            if let Some(p) = &m.parent {
                under
                    .entry(p)
                    .or_default()
                    .push((m.at, &m.id, Some(m), m.depth));
            }
        }
        for (gid, (_, g)) in &self.gone {
            if let Some(p) = &g.parent {
                under.entry(p).or_default().push((g.at, gid, None, g.depth));
            }
        }
        for lot in under.values_mut() {
            lot.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        }
        fn node(
            under: &Under,
            id: &str,
            message: Option<&Message>,
            depth: usize,
            seen: usize,
        ) -> Option<ThreadNode> {
            // No deeper than a thread goes, whatever was kept.
            let children: Vec<ThreadNode> = if seen >= THREAD_DEPTH_MOST {
                vec![]
            } else {
                under
                    .get(id)
                    .into_iter()
                    .flatten()
                    .filter_map(|(_, c, m, d)| node(under, c, *m, *d, seen + 1))
                    .collect()
            };
            (message.is_some() || !children.is_empty()).then(|| ThreadNode {
                id: id.to_string(),
                depth,
                message: message.cloned(),
                children,
            })
        }
        if let Some(m) = self.get(id) {
            return node(&under, id, Some(m), m.depth, m.depth);
        }
        let (_, g) = self.gone.get(id)?;
        node(&under, id, None, g.depth, g.depth)
    }

    /// The messages shown right under `id` (a post, comment or reply), oldest first.
    fn children(&self, id: &str) -> Vec<Message> {
        self.messages
            .values()
            .filter(|m| m.parent.as_deref() == Some(id))
            .cloned()
            .collect()
    }

    /// How many messages are shown right under `id`.
    fn child_count(&self, id: &str) -> usize {
        self.messages
            .values()
            .filter(|m| m.parent.as_deref() == Some(id))
            .count()
    }

    /// How many messages are shown under `id`, at every depth.
    fn reply_count(&self, id: &str) -> usize {
        fn count(t: &ThreadNode) -> usize {
            t.children
                .iter()
                .map(|c| usize::from(c.message.is_some()) + count(c))
                .sum()
        }
        self.tree(id).map_or(0, |t| count(&t))
    }

    // --- reactions ----------------------------------------------------------------------------------------------

    /// The reactions on message `id`: each emoji, most first, then the one first used first.
    fn reactions(&self, id: &str) -> Vec<ReactionCount> {
        let mut by: BTreeMap<&str, Vec<&Reaction>> = BTreeMap::new();
        for (who, emoji) in self.reactions_of.get(id).into_iter().flatten() {
            let key = (id.to_string(), who.clone(), emoji.clone());
            let Some((_, r)) = self.reactions.get(&key) else {
                continue;
            };
            if !r.on || self.roster.is_banned(&r.by) {
                continue;
            }
            by.entry(emoji).or_default().push(r);
        }
        let mut all: Vec<(&str, Vec<&Reaction>)> = by
            .into_iter()
            .map(|(e, mut lot)| {
                lot.sort_by(|a, b| (a.at, &a.by).cmp(&(b.at, &b.by)));
                (e, lot)
            })
            .collect();
        // Emoji by their Unicode scalar values, as `str` compares them.
        all.sort_by(|(ea, a), (eb, b)| {
            b.len()
                .cmp(&a.len())
                .then(a[0].at.cmp(&b[0].at))
                .then(ea.cmp(eb))
        });
        all.into_iter()
            .map(|(emoji, lot)| ReactionCount {
                emoji: emoji.to_string(),
                count: lot.len(),
                by: lot.iter().map(|r| r.by.clone()).collect(),
                mine: lot.iter().any(|r| r.by == self.me),
            })
            .collect()
    }

    /// `by`'s reaction with `emoji` on message `id`, as last heard.
    fn reaction(&self, id: &str, by: &str, emoji: &str) -> Option<&Reaction> {
        let key = (id.to_string(), by.to_string(), emoji.to_string());
        self.reactions.get(&key).map(|(_, r)| r)
    }

    /// How many emoji `by` has on message `id`.
    fn reacted_with(&self, id: &str, by: &str) -> usize {
        self.reactions_of
            .get(id)
            .into_iter()
            .flatten()
            .filter(|(who, e)| who == by && self.reaction(id, who, e).is_some_and(|r| r.on))
            .count()
    }

    /// Keeps a signed reaction where it is the newest of its writer's with its emoji on its message (of two as new, the
    /// packet that sorts last), and its writer may comment. It may come before its message, so it is kept for it.
    fn take_reaction(&mut self, r: Reaction, ev: &broadcast::Sender<ChatEvent>) {
        if !self.roster.can(&r.by, Perm::Comment) || self.timed_out_at(&r.by, r.at).is_some() {
            return;
        }
        let key = (r.id.clone(), r.by.clone(), r.emoji.clone());
        let had = self.reactions.get(&key).map(|(n, h)| (*n, h.on, h.at));
        if let Some((_, _, at)) = had {
            let h = &self.reactions[&key].1;
            if at > r.at || (at == r.at && h.packet >= r.packet) {
                return;
            }
        }
        let was_on = had.is_some_and(|(_, on, _)| on);
        if r.on && !was_on && self.reacted_with(&r.id, &r.by) >= REACTIONS_PER_PERSON {
            return;
        }
        // At the back: the one heard longest ago goes first.
        if let Some((n, _, _)) = had {
            self.reaction_order.remove(&n);
        }
        self.reaction_count += 1;
        self.reaction_order.insert(self.reaction_count, key.clone());
        let event = (was_on != r.on).then(|| ChatEvent::Reaction {
            id: r.id.clone(),
            from: r.by.clone(),
            emoji: r.emoji.clone(),
            on: r.on,
        });
        self.reactions_of
            .entry(r.id.clone())
            .or_default()
            .insert((r.by.clone(), r.emoji.clone()));
        self.reactions.insert(key, (self.reaction_count, r));
        while self.reactions.len() > REACTIONS_MOST {
            let Some((_, k)) = self.reaction_order.pop_first() else {
                break;
            };
            self.reactions.remove(&k);
            if let Some(lot) = self.reactions_of.get_mut(&k.0) {
                lot.remove(&(k.1.clone(), k.2.clone()));
                if lot.is_empty() {
                    self.reactions_of.remove(&k.0);
                }
            }
        }
        if let Some(e) = event {
            let _ = ev.send(e);
        }
    }

    /// The latest packet of each reaction on the messages `ids`, to hand on with a history.
    fn reaction_packets<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> Vec<Value> {
        let mut out = vec![];
        for id in ids {
            for (who, e) in self.reactions_of.get(id).into_iter().flatten() {
                if let Some(r) = self.reaction(id, who, e) {
                    out.push(r.packet.clone().into());
                }
            }
        }
        out
    }

    // --- reading ------------------------------------------------------------------------------------------------

    /// Opens one packet (`m`, whose text is `clear`) that `from` sent: where it is signed, its writer is who signed it
    /// and its fields are the signed ones; where not, its writer is `from`. `None` where its signature doesn't check
    /// out, or its signer is banned.
    fn open(&self, m: &Value, clear: &str, from: &str) -> Option<(Value, String, bool)> {
        let kind = m["t"].as_str().unwrap_or("");
        let (fields, writer, signed) = if m.get("sg").is_some() {
            let (f, id) = open_signed(clear, kind, &self.room)?;
            (f, id, true)
        } else {
            (m.clone(), from.to_string(), false)
        };
        // Banned, whoever hands on what they signed.
        if signed && self.roster.is_banned(&writer) {
            return None;
        }
        Some((fields, writer, signed))
    }

    /// Reads one packet (`m`, whose text is `clear`) that `from` sent ([State::open]), of the kinds that change only
    /// what is held here: messages, edits, deletions, rosters, the automod and reactions. Answers the others (their
    /// fields, writer and whether signed), for [SpaceChat] to answer on the hub. `sender` is who the hub says sent it.
    fn read(
        &mut self,
        m: &Value,
        clear: &str,
        from: &str,
        sender: &str,
        ev: &broadcast::Sender<ChatEvent>,
    ) -> Option<(Value, String, bool)> {
        let kind = m["t"].as_str().unwrap_or("").to_string();
        let (fields, writer, signed) = self.open(m, clear, from)?;
        let m = &fields;
        match kind.as_str() {
            "msg" => {
                if let Some(mut msg) = Message::from_json(m, &writer) {
                    msg.signed = signed;
                    msg.packet = signed.then(|| clear.to_string());
                    self.take(msg, ev);
                }
            }
            "hist" => {
                for j in m["m"].as_array().into_iter().flatten() {
                    if let Some(p) = j["p"].as_str() {
                        // Signed: read as it would be said live, by its own signature.
                        let Some(inner) = text::read_json(p) else {
                            continue;
                        };
                        if inner.get("sg").is_some()
                            && matches!(inner["t"].as_str(), Some("msg" | "edit"))
                        {
                            self.read(&inner, p, from, sender, ev);
                        }
                        continue;
                    }
                    // Unsigned: only the answerer's own, as if they said it now. Whoever else it names (the owner)
                    // would be theirs to make up, an admin's too.
                    if j["f"] != sender {
                        continue;
                    }
                    if let Some(msg) = Message::from_json(j, sender) {
                        self.take(msg, ev);
                    }
                }
            }
            "edit" => self.read_edit(m, clear, &writer, signed, ev),
            "del" => {
                let id = m["id"].as_str()?;
                let held = self.held.get(id).map(|(_, h)| &h.message);
                let msg = self.get(id).or(held)?;
                let may = may_delete(&self.roster, &writer, signed, msg);
                let later = writer != msg.from && !above(&self.roster, &writer, &msg.from);
                if may {
                    self.drop_id(id, ev);
                } else if later {
                    // Perhaps a moderator's, heard before the roster that says so.
                    let f = Refusal {
                        by: writer,
                        id: id.into(),
                        signed,
                    };
                    self.refused.add(sender, f);
                }
            }
            "roster" => {
                if let Some(r) = Roster::from_json(&m["r"]) {
                    if r.trusted_in(&self.space.owner, &self.space.roster_room()) {
                        // In a channel, the group's: handed to the group once this chat's lock is let go.
                        if self.group.is_some() {
                            self.roster_out.push(r);
                        } else if r.replaces(&self.roster) {
                            self.take_roster(r, ev);
                        }
                    }
                }
            }
            "group" => {
                // A group's channels: the owner's, signed, in the group's own room.
                let (v, at) = version_of(m)?;
                let channels = channels_of(&m["ch"])?;
                if !signed
                    || self.space.channel_of.is_some()
                    || !self.roster.is_owner(&writer)
                    || at > now_ms() + AHEAD_MOST_MS
                {
                    return None;
                }
                let l = GroupList {
                    v,
                    at,
                    channels,
                    packet: clear.into(),
                };
                self.take_group_list(l, ev);
            }
            "gprof" => {
                let (v, at) = version_of(m)?;
                if !signed
                    || self.space.channel_of.is_some()
                    || !self.roster.is_owner(&writer)
                    || at > now_ms() + AHEAD_MOST_MS
                {
                    return None;
                }
                let p = HeldProfile {
                    v,
                    at,
                    profile: profile_of(m),
                    packet: clear.into(),
                };
                self.take_profile(p, ev);
            }
            "automod" => {
                if let Some(a) = SpaceAutomod::from_json(&m["a"]) {
                    self.heard_automod(a, ev);
                }
            }
            "amok" => {
                if let Some(a) = AutomodApproval::from_json(&m["a"]) {
                    if a.by == writer && a.signed_in(&self.room) {
                        self.take_approval(a, ev);
                    }
                }
            }
            "amoks" => {
                // Approvals handed on with a history: each signed by its moderator, whoever passes it.
                for j in m["a"].as_array().into_iter().flatten().take(ANSWER_MOST) {
                    if let Some(a) = AutomodApproval::from_json(j) {
                        if a.signed_in(&self.room) {
                            self.take_approval(a, ev);
                        }
                    }
                }
            }
            "react" => {
                // Signed only: who reacted is never the relay's word.
                let id = m["id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.chars().count() <= 64)?;
                let emoji = m["e"].as_str().filter(|e| is_emoji(e))?;
                let on = m["on"].as_bool()?;
                let at = time_of(m.get("at"))?;
                if !signed || at > now_ms() + AHEAD_MOST_MS {
                    return None;
                }
                let r = Reaction {
                    id: id.into(),
                    by: writer,
                    emoji: emoji.into(),
                    on,
                    at,
                    packet: clear.into(),
                };
                self.take_reaction(r, ev);
            }
            "pins" => {
                // Signed only, as reactions: who pinned is never the relay's word.
                let ids = pin_ids_of(&m["ids"])?;
                let at = time_of(m.get("at"))?;
                if !signed || at > now_ms() + AHEAD_MOST_MS {
                    return None;
                }
                let l = PinList {
                    by: writer,
                    ids,
                    at,
                    packet: clear.into(),
                };
                self.take_pins(l, ev);
            }
            "cmts" => {
                let on = m["on"].as_bool()?;
                let at = time_of(m.get("at"))?;
                if !signed || !is_message_id(&m["id"]) || at > now_ms() + AHEAD_MOST_MS {
                    return None;
                }
                let s = CommentSwitch {
                    id: m["id"].as_str()?.into(),
                    by: writer,
                    on,
                    at,
                    packet: clear.into(),
                };
                self.take_switch(s, ev);
            }
            "hide" => {
                // Signed only, as pins: who hid a message is never the relay's word.
                let on = m["on"].as_bool()?;
                let at = time_of(m.get("at"))?;
                if !signed || !is_message_id(&m["id"]) || at > now_ms() + AHEAD_MOST_MS {
                    return None;
                }
                let s = HideSwitch {
                    id: m["id"].as_str()?.into(),
                    by: writer,
                    on,
                    at,
                    packet: clear.into(),
                };
                self.take_hide(s, ev);
            }
            "tmo" => {
                let at = time_of(m.get("at"))?;
                let until = time_of(m.get("u"))?;
                let to = m["mb"].as_str().filter(|x| text::is_id(x))?;
                if !signed || at > now_ms() + AHEAD_MOST_MS || (until != 0 && until <= at) {
                    return None;
                }
                let ch = match m.get("ch") {
                    None => None,
                    Some(c) => Some(c.as_str().filter(|c| is_channel_id(c))?.to_string()),
                };
                let t = Timeout {
                    to: to.into(),
                    ch,
                    until,
                    at,
                    by: writer,
                    reason: reason_of(m.get("rs"), REASON_MOST),
                    packet: clear.into(),
                };
                // Said in the group's room, for every channel: one heard in a channel is the group's.
                if self.group.is_some() {
                    self.mods_out.push(ModOut::Timeout(t));
                } else {
                    self.take_timeout(t, ev);
                }
            }
            "ban" => {
                let at = time_of(m.get("at"))?;
                let to = m["mb"].as_str().filter(|x| text::is_id(x))?;
                let on = m["on"].as_bool()?;
                if !signed || at > now_ms() + AHEAD_MOST_MS {
                    return None;
                }
                let b = BanSwitch {
                    to: to.into(),
                    on,
                    at,
                    by: writer,
                    reason: reason_of(m.get("rs"), REASON_MOST),
                    packet: clear.into(),
                };
                if self.group.is_some() {
                    self.mods_out.push(ModOut::Ban(b));
                } else {
                    self.take_ban(b, ev);
                }
            }
            "rkeys" => {
                let at = time_of(m.get("at"))?;
                let keys = report_keys_of(&m["ks"])?;
                if !signed || at > now_ms() + AHEAD_MOST_MS {
                    return None;
                }
                let l = ReportKeys {
                    keys,
                    at,
                    by: writer,
                    packet: clear.into(),
                };
                self.mods.lock().unwrap().report_keys.take(l);
            }
            "marks" => {
                // Pin lists and comment switches handed on with a history: each read by its own signature, whoever
                // passes it.
                for p in m["p"].as_array().into_iter().flatten().take(ANSWER_MOST) {
                    let Some(p) = p.as_str() else { continue };
                    let Some(inner) = text::read_json(p).filter(Value::is_object) else {
                        continue;
                    };
                    if MARK_KINDS.contains(&inner["t"].as_str().unwrap_or(""))
                        && inner.get("sg").is_some()
                    {
                        self.read(&inner, p, from, sender, ev);
                    }
                }
            }
            "reacts" => {
                // Reactions handed on with a history: each read by its own signature, whoever passes it.
                for p in m["r"].as_array().into_iter().flatten().take(ANSWER_MOST) {
                    let Some(p) = p.as_str() else { continue };
                    let Some(inner) = text::read_json(p).filter(Value::is_object) else {
                        continue;
                    };
                    if inner["t"] == "react" && inner.get("sg").is_some() {
                        self.read(&inner, p, from, sender, ev);
                    }
                }
            }
            _ => return Some((fields, writer, signed)),
        }
        None
    }

    /// An edit: only a later one by its writer, of words, and only a signed one of a signed message.
    fn read_edit(
        &mut self,
        m: &Value,
        clear: &str,
        writer: &str,
        signed: bool,
        ev: &broadcast::Sender<ChatEvent>,
    ) {
        let (Some(id), Some(x), Some(at)) =
            (m["id"].as_str(), m["x"].as_str(), time_of(m.get("ed")))
        else {
            return;
        };
        if at > now_ms() + AHEAD_MOST_MS || self.timed_out_at(writer, at).is_some() {
            return;
        }
        let text = text::cut(x, WORDS_MOST);
        let change = |msg: &mut Message| {
            let ok = msg.from == writer
                && msg.editable()
                && (signed || !msg.signed)
                && at > msg.edited.unwrap_or(0);
            if ok {
                msg.text = text.clone();
                msg.edited = Some(at);
                msg.edit_packet = signed.then(|| clear.to_string());
            }
            ok
        };
        if let Some((_, h)) = self.held.get_mut(id) {
            if !change(&mut h.message) {
                return;
            }
            // Held, and changed: let through where it is fine now.
            let msg = h.message.clone();
            match self.verdict(&msg) {
                None => self.release(id, writer, ev),
                Some(v) => {
                    let h = &mut self.held.get_mut(id).unwrap().1;
                    h.message.automod = Some(v.clone());
                    h.verdict = v;
                }
            }
            return;
        }
        let Some(k) = self.by_id.get(id).cloned() else {
            return;
        };
        let msg = self.messages.get_mut(&k).unwrap();
        if !change(msg) {
            return;
        }
        let mut msg = msg.clone();
        if let Some(v) = self.verdict(&msg) {
            // Changed into what the automod holds: taken out of sight until a moderator lets it through.
            self.drop_id(id, ev);
            msg.automod = Some(v.clone());
            self.hold(msg.clone(), v.clone());
            let _ = ev.send(ChatEvent::Held {
                message: msg,
                verdict: v,
            });
        } else {
            let _ = ev.send(ChatEvent::Edited {
                id: id.into(),
                from: msg.from,
                text,
            });
        }
    }
}

/// What [SpaceChat::send_options] sends besides the words.
#[derive(Clone, Debug, Default)]
pub struct SendOptions {
    /// Cards under the words ([Embed]); with them the words may be empty.
    pub embeds: Vec<Embed>,
    /// The message it replies to.
    pub reply_to: Option<String>,
    /// What it answers in a thread: a post (a comment), a comment or a reply, down to [THREAD_DEPTH_MOST].
    pub thread: Option<String>,
    /// A post sent with comments off (`nc`). Passed over in a thread.
    pub comments_off: bool,
}

/// What [SpaceChat::timeout] times someone out for: until when (ms since 1970, or [TIMEOUT_FOREVER]; 0 ends it), in one
/// channel of a group or everywhere (`None`), and why.
#[derive(Clone, Debug, Default)]
pub struct TimeoutOptions {
    pub until: u64,
    pub channel: Option<String>,
    pub reason: Option<String>,
}

/// Which of a member's messages [SpaceChat::messages_by] answers.
#[derive(Clone, Debug)]
pub struct MessagesByOptions {
    /// The most answered (50).
    pub limit: usize,
    /// With what is held for review.
    pub include_held: bool,
    /// In a group, across its room and its channels open here.
    pub across_channels: bool,
}

impl Default for MessagesByOptions {
    fn default() -> Self {
        MessagesByOptions {
            limit: 50,
            include_held: false,
            across_channels: false,
        }
    }
}

/// What [SpaceChat::ban_member] did: whether they are off the member list now (`None` in a space with none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BanResult {
    pub removed_from_list: Option<bool>,
}

/// What [SpaceChat::kick] did: whether they are off the member list (false in a space with none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KickResult {
    pub removed_from_list: bool,
}

/// A space's chat, open: joined on the hub, hearing and saying.
#[derive(Clone)]
pub struct SpaceChat {
    hub: Hub,
    state: Arc<Mutex<State>>,
    events: broadcast::Sender<ChatEvent>,
}

fn space_members_only(chat: &SpaceChat) -> bool {
    chat.state.lock().unwrap().mo.is_some()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl SpaceChat {
    /// Joins `space`'s chat on `hub`, as `name`, and asks for what was missed.
    pub async fn open(hub: &Hub, space: Space, name: &str) -> Result<SpaceChat, Error> {
        Self::open_with_roster(hub, space, name, None).await
    }

    /// [SpaceChat::open], starting from a roster held from before (kept from a [ChatEvent::Roster], say), believed
    /// where it is signed for the space's owner: the hub keeps only a room's newest packets, so a roster said long ago
    /// may no longer be among them.
    pub async fn open_with_roster(
        hub: &Hub,
        space: Space,
        name: &str,
        held: Option<Roster>,
    ) -> Result<SpaceChat, Error> {
        Self::open_with(hub, space, name, held, None).await
    }

    /// [SpaceChat::open_with_roster], and for a members-only space, starting from what was kept of it
    /// ([SpaceChat::members_state], or an [Invite]'s `members`).
    pub async fn open_with(
        hub: &Hub,
        space: Space,
        name: &str,
        held: Option<Roster>,
        members: Option<MembersState>,
    ) -> Result<SpaceChat, Error> {
        if space.channel_of.is_some() {
            return Err(Error::Other(
                "a channel is opened from its group's chat: group.open_channel(id)".into(),
            ));
        }
        Self::start(hub, space, name, held, members, None).await
    }

    /// Opens a chat: of a space, or of a channel of `group`'s (its chat, and the channel as its list says it).
    async fn start(
        hub: &Hub,
        space: Space,
        name: &str,
        held: Option<Roster>,
        members: Option<MembersState>,
        group: Option<(SpaceChat, Channel)>,
    ) -> Result<SpaceChat, Error> {
        let room = space.chat_room();
        let roster_room = space.roster_room();
        let first = if space.owner.is_empty() {
            Roster::first("", space.kind)
        } else {
            Roster::first_in(&space.owner, space.kind, &roster_room)
        };
        let roster = match held {
            Some(r) if r.replaces(&first) && r.trusted_in(&space.owner, &roster_room) => r,
            _ => first,
        };
        let mut state = State::new(hub.id(), name, space.clone(), roster);
        if space.members_only {
            // A channel holds a copy of its group's list and keys, its own keys made from them.
            let (st_room, channel) = match &space.channel_of {
                Some(c) => (c.group.clone(), Some(c.id.clone())),
                None => (room.clone(), None),
            };
            let st = members
                .filter(|m| m.room == st_room && m.owner == space.owner)
                .unwrap_or_else(|| MembersState::new(&space.owner, &st_room));
            state.mo = Some(members_chat::ChatMembers::new(st, channel));
            state.push_scope = Some(PushKeys::of(&state.push_key()).scope);
        }
        if let Some((g, entry)) = &group {
            state.group = Some(g.clone());
            state.channel = Some(entry.clone());
            // The group's timeouts, bans and where reports go: one book for the group and its channels.
            state.mods = g.state.lock().unwrap().mods.clone();
        }
        let (events, _) = broadcast::channel(4096);
        let chat = SpaceChat {
            hub: hub.clone(),
            state: Arc::new(Mutex::new(state)),
            events,
        };
        if let Some((g, _)) = &group {
            g.state.lock().unwrap().channels.push(ChannelLink {
                hub: hub.clone(),
                state: Arc::downgrade(&chat.state),
                events: chat.events.clone(),
            });
        }

        // Listen before joining: the room's kept packets come right after the join's answer.
        let mut rx = hub.events();
        let weak = Arc::downgrade(&chat.state);
        let (hub2, events2) = (hub.clone(), chat.events.clone());
        tokio::spawn(async move {
            loop {
                let e = match rx.recv().await {
                    Ok(e) => e,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                let Some(state) = weak.upgrade() else { break };
                let chat = SpaceChat {
                    hub: hub2.clone(),
                    state,
                    events: events2.clone(),
                };
                match e {
                    HubEvent::RoomPacket {
                        room,
                        from,
                        payload,
                    } if room == chat.room() => chat.heard(&from, &payload),
                    HubEvent::RoomWent { room, id } if room == chat.room() => {
                        chat.state.lock().unwrap().present.remove(&id);
                        let _ = chat.events.send(ChatEvent::Left { id });
                    }
                    HubEvent::RoomCame { room, id } if room == chat.room() => {
                        // A newcomer is told who is here: once, to them alone.
                        chat.greet(Some(&id), false);
                    }
                    HubEvent::Closed { code } => {
                        let _ = chat.events.send(ChatEvent::Closed { code });
                        break;
                    }
                    // A report sealed to this install, about this room.
                    HubEvent::Packet { from, payload } => {
                        if let Some(r) = open_report(chat.hub.keys(), &from, &payload) {
                            let mut s = chat.state.lock().unwrap();
                            if r.room == s.room {
                                s.take_report(r, &chat.events);
                            }
                        }
                    }
                    // The hub put this install out of a members-only room: it is no longer on the list.
                    HubEvent::Text(v)
                        if v["room"] == chat.room().as_str()
                            && v["out"] == "members"
                            && space_members_only(&chat) =>
                    {
                        chat.removed_from_list();
                    }
                    _ => {}
                }
            }
        });

        let joined = match space.members_join() {
            Some(mo) => {
                let mut fields = Map::new();
                fields.insert("mo".into(), mo);
                hub.join_with(&room, &space.chat_token(), fields)
                    .await
                    .map(|answer| {
                        if let Some(m) = chat.state.lock().unwrap().mo.as_mut() {
                            m.relay_checks = answer["mo"] == true;
                        }
                    })
            }
            None => hub.join(&room, &space.chat_token(), None).await.map(|_| ()),
        };
        if let Err(e) = joined {
            if let Some((g, _)) = &group {
                let me = Arc::as_ptr(&chat.state);
                g.state
                    .lock()
                    .unwrap()
                    .channels
                    .retain(|l| !std::ptr::eq(l.state.as_ptr(), me));
            }
            return Err(e);
        }
        chat.greet(None, true);
        chat.ask_sync();
        chat.ask_members();
        Ok(chat)
    }

    /// Everything that happens from now on.
    pub fn events(&self) -> broadcast::Receiver<ChatEvent> {
        self.events.subscribe()
    }

    /// The space.
    pub fn space(&self) -> Space {
        self.state.lock().unwrap().space.clone()
    }

    fn room(&self) -> String {
        self.state.lock().unwrap().room.clone()
    }

    /// The messages held, oldest first.
    pub fn messages(&self) -> Vec<Message> {
        self.state
            .lock()
            .unwrap()
            .messages
            .values()
            .cloned()
            .collect()
    }

    /// Who has said they are here.
    pub fn people(&self) -> Vec<Person> {
        self.state
            .lock()
            .unwrap()
            .present
            .values()
            .cloned()
            .collect()
    }

    /// The roster believed now.
    pub fn roster(&self) -> Roster {
        self.state.lock().unwrap().roster.clone()
    }

    /// The space's automod rules: as its owner or an admin set them, else the default (on, standard).
    pub fn automod(&self) -> AutomodRules {
        self.state.lock().unwrap().rules().clone()
    }

    /// The messages the automod held or blocked, oldest first, with why: for a moderator to let through or take away.
    pub fn held(&self) -> Vec<HeldMessage> {
        let mut all: Vec<HeldMessage> = self
            .state
            .lock()
            .unwrap()
            .held
            .values()
            .map(|(_, h)| h.clone())
            .collect();
        all.sort_by(|a, b| (a.message.at, &a.message.id).cmp(&(b.message.at, &b.message.id)));
        all
    }

    /// Whether this install may review what the automod holds: the owner, and whoever may manage messages.
    pub fn may_review(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.exempt(&s.me)
    }

    /// Sets the space's automod rules for everyone in it, signed. Only the owner and admins can. The rules are signed
    /// as every reader will read them ([SpaceAutomod::sign]): trimmed, cut, and empty words left out.
    pub fn set_automod(&self, rules: AutomodRules) -> Result<SpaceAutomod, Error> {
        let keys = self.hub.keys().clone();
        let next = {
            let s = self.state.lock().unwrap();
            if !s.roster.can_manage(&s.me) {
                return Err(Error::NotAllowed(
                    "only the owner and admins set the automod",
                ));
            }
            let before = s.automod.as_ref().or(s.automod_gone.as_ref());
            let owner = s.roster.is_owner(&s.me);
            SpaceAutomod::next(&s.room, rules, before, owner, &keys, now_ms()).ok_or(
                Error::NotAllowed(
                    "the automod rules' version is at its ceiling; only the owner can set them",
                ),
            )?
        };
        self.say(json!({"t": "automod", "a": next.to_json()}), true, None)?;
        self.state
            .lock()
            .unwrap()
            .take_automod(next.clone(), &self.events);
        Ok(next)
    }

    /// Lets a held or blocked message through, for everyone: the owner, or one who manages messages above its writer.
    /// One a moderator hid is shown again first ([SpaceChat::unhide]).
    pub fn approve(&self, id: &str) -> Result<(), Error> {
        let hidden = {
            let s = self.state.lock().unwrap();
            let Some((_, h)) = s.held.get(id) else {
                return Err(Error::Other("no such held message".into()));
            };
            s.hidden_by(&h.message).is_some()
        };
        if !self.may_approve(id) {
            return Err(Error::NotAllowed("you can't let their messages through"));
        }
        // Hidden by a moderator: shown again first, so the approval lets it through.
        if hidden {
            self.say_hide(id, false)?;
        }
        let keys = self.hub.keys().clone();
        let a = {
            let s = self.state.lock().unwrap();
            let Some((_, h)) = s.held.get(id) else {
                return Ok(());
            };
            let (edited, text) = (h.message.edited.unwrap_or(0), automod_text(&h.message));
            AutomodApproval::sign(&s.room, id, edited, &text, &keys)
        };
        self.say(json!({"t": "amok", "a": a.to_json()}), true, None)?;
        self.state.lock().unwrap().take_approval(a, &self.events);
        Ok(())
    }

    fn say(&self, what: Value, keep: bool, to: Option<&str>) -> Result<(), Error> {
        let about = members_chat::about_members(what["t"].as_str().unwrap_or(""));
        self.say_text_about(&what.to_string(), keep, to, about)
    }

    /// Signs `fields` as a packet of `kind` and says it. Answers the packet's text, to hand on in a history.
    fn say_signed(
        &self,
        kind: &str,
        fields: Value,
        keep: bool,
        to: Option<&str>,
    ) -> Result<String, Error> {
        let fields = fields.as_object().cloned().unwrap_or_default();
        let packet = sign_packet(self.hub.keys(), &self.room(), kind, fields);
        self.say_text(&packet, keep, to)?;
        Ok(packet)
    }

    fn say_text(&self, text: &str, keep: bool, to: Option<&str>) -> Result<(), Error> {
        self.say_text_about(text, keep, to, false)
    }

    /// Says `text` sealed for the room: in a members-only space under the newest epoch's key, or, where `about` (the
    /// list, its pages and keys), the seed's.
    fn say_text_about(
        &self,
        text: &str,
        keep: bool,
        to: Option<&str>,
        about: bool,
    ) -> Result<(), Error> {
        let (room, sealed) = {
            let s = self.state.lock().unwrap();
            let key = s.space.key();
            let sealed = match &s.mo {
                Some(mo) => mo.seal(&key, text.as_bytes(), about)?,
                None => crypto::seal(&key, text.as_bytes())?,
            };
            (s.room.clone(), sealed)
        };
        match to {
            Some(to) if !keep => self.hub.send_room_to(&room, to, &sealed),
            _ => self.hub.send_room(&room, &sealed, keep),
        }
    }

    fn greet(&self, to: Option<&str>, ask: bool) {
        let name = self.state.lock().unwrap().name.clone();
        let mut hi = json!({"t": "hi", "n": name, "a": false});
        if ask {
            hi["q"] = true.into();
        }
        let _ = self.say(hi, false, to);
    }

    fn ask_sync(&self) {
        let (since, version, epoch, amv, ame) = {
            let s = self.state.lock().unwrap();
            (
                s.messages.values().last().map(|m| m.at).unwrap_or(0),
                s.roster.version,
                s.roster.epoch,
                s.automod.as_ref().map_or(0, |a| a.version),
                s.automod.as_ref().map_or(0, |a| a.epoch),
            )
        };
        let _ = self.say(
            json!({"t": "sync?", "since": since, "v": version, "e": epoch, "av": 0, "pv": 0, "amv": amv, "ame": ame}),
            false,
            None,
        );
    }

    /// The name this install writes under.
    pub fn name(&self) -> String {
        self.state.lock().unwrap().name.clone()
    }

    /// Writes under `name` from now on, and tells everyone here.
    pub fn rename(&self, name: &str) {
        self.state.lock().unwrap().name = text::cut(name, NAME_MOST);
        self.greet(None, false);
    }

    /// Writes `text` in the chat. Answers the message as sent.
    pub async fn send(&self, text: &str) -> Result<Message, Error> {
        self.send_with(text, None, None).await
    }

    /// Writes `text` with cards ([Embed]) under it; `text` may be empty where there are cards. Refuses a card a reader
    /// would leave off, and a message too big for one of the hub's packets.
    pub async fn send_embeds(&self, text: &str, embeds: &[Embed]) -> Result<Message, Error> {
        self.send_full(text, embeds, None, None).await
    }

    /// Writes `text` as a reply to `reply_to`, or in a thread: `thread` is what it answers, a post (a comment), a
    /// comment or a reply (a reply under it), down to [THREAD_DEPTH_MOST]. Under a message that deep it is refused.
    pub async fn send_with(
        &self,
        text: &str,
        reply_to: Option<&str>,
        thread: Option<&str>,
    ) -> Result<Message, Error> {
        self.send_full(text, &[], reply_to, thread).await
    }

    /// Writes `text`, with cards, as a reply or in a thread: any of them.
    pub async fn send_full(
        &self,
        text: &str,
        embeds: &[Embed],
        reply_to: Option<&str>,
        thread: Option<&str>,
    ) -> Result<Message, Error> {
        let o = SendOptions {
            embeds: embeds.to_vec(),
            reply_to: reply_to.map(String::from),
            thread: thread.map(String::from),
            ..SendOptions::default()
        };
        self.send_options(text, &o).await
    }

    /// Writes `text` with any of [SendOptions]: cards, a reply, a thread, or a post with comments off. A comment under a
    /// post whose comments are off is refused.
    pub async fn send_options(&self, text: &str, o: &SendOptions) -> Result<Message, Error> {
        let (embeds, reply_to, thread, comments_off) = (
            o.embeds.as_slice(),
            o.reply_to.as_deref(),
            o.thread.as_deref(),
            o.comments_off,
        );
        let text = text.trim();
        if text.is_empty() && embeds.is_empty() {
            return Err(Error::Other("nothing to send".into()));
        }
        if embeds.len() > embed::MOST {
            return Err(Error::Other(format!(
                "a message has {} embeds at most",
                embed::MOST
            )));
        }
        for e in embeds {
            e.check().map_err(Error::Other)?;
        }
        // As every reader will read them: trimmed and cut.
        let embeds: Vec<Embed> = embeds
            .iter()
            .filter_map(|e| Embed::from_json(&e.to_json()))
            .collect();
        let (me, name, may, comments, exempt, rules, (post, deep), floor) = {
            let s = self.state.lock().unwrap();
            let place = s.thread_for(thread)?;
            // A comment is never stamped before a switch it has seen: readers judge it by the switches no later than its
            // time, and a switch may be stamped ahead of this clock (a post's time + 1, or a faster clock).
            let floor = place.0.as_deref().map_or(0, |p| {
                s.switches.of(p).iter().map(|w| w.at).max().unwrap_or(0)
            });
            if let Some(p) = &place.0 {
                if !s.comments_open(p) {
                    return Err(Error::NotAllowed("comments are turned off on this post"));
                }
            } else if s.roster.can(&s.me, Perm::Chat) && !s.may_post(&s.me) {
                return Err(Error::NotAllowed(
                    "only hosts of the group post in this channel",
                ));
            }
            s.must_not_be_timed_out()?;
            (
                s.me.clone(),
                s.name.clone(),
                s.roster.can(&s.me, Perm::to_write(thread.is_some())),
                s.roster.can(&s.me, Perm::Comment),
                s.exempt(&s.me),
                s.rules().clone(),
                place,
                floor,
            )
        };
        if !may {
            return Err(Error::NotAllowed(if comments {
                "this space's roles let you comment, not post"
            } else {
                "this space's roles don't let you write"
            }));
        }
        // What the automod would block isn't sent at all; what it would hold goes, and waits for a moderator.
        let verdict = if exempt {
            None
        } else {
            let draft = Message {
                id: String::new(),
                from: me.clone(),
                name: name.clone(),
                text: text.to_string(),
                at: 0,
                edited: None,
                reply_to: None,
                thread: None,
                parent: None,
                depth: 0,
                embeds: embeds.clone(),
                no_comments: false,
                raw: Value::Null,
                signed: true,
                packet: None,
                edit_packet: None,
                automod: None,
                hidden: None,
            };
            Some(automod::check(&automod_text(&draft), &rules))
        };
        if let Some(v) = verdict
            .as_ref()
            .filter(|v| v.action == AutomodAction::Block)
        {
            let why = v.reasons.first().map(|r| r.category.clone());
            return Err(Error::Blocked(why.unwrap_or_default()));
        }
        let mut m = Message {
            id: hex::encode(crypto::random_bytes(8)),
            from: me,
            name: text::cut(&name, NAME_MOST),
            text: text.chars().take(WORDS_MOST).collect(),
            at: now_ms().max(floor),
            edited: None,
            reply_to: reply_to.map(String::from),
            thread: post,
            parent: thread.map(String::from),
            depth: deep,
            embeds,
            no_comments: thread.is_none() && comments_off,
            raw: Value::Null,
            signed: true,
            packet: None,
            edit_packet: None,
            automod: None,
            hidden: None,
        };
        m.automod = verdict.filter(|v| v.action == AutomodAction::Hold);
        let fields = m.to_json();
        if fields.to_string().len() > MESSAGE_MOST {
            return Err(Error::Other(format!(
                "too big: a message is {MESSAGE_MOST} bytes at most"
            )));
        }
        // With its signer's key, which nests nothing.
        if text::depth(&fields) > text::MESSAGE_DEPTH_MOST {
            return Err(Error::Other(format!(
                "too deep: a message nests {} objects and lists at most",
                text::MESSAGE_DEPTH_MOST
            )));
        }
        let packet = self.say_signed("msg", fields, true, None)?;
        m.raw = serde_json::from_str(&packet).unwrap_or(Value::Null);
        m.packet = Some(packet);
        // Pushes: not of what the automod holds, which nobody sees yet. A hint that doesn't go never fails the send.
        if m.automod.is_none() {
            let _ = self.hint(&m);
        }
        self.state.lock().unwrap().take(m.clone(), &self.events);
        Ok(m)
    }

    /// Hands the relay the hint for `m`, just sent, where the relay takes hints and `m` may wake anyone
    /// ([push::hint_for]).
    fn hint(&self, m: &Message) -> Result<(), Error> {
        if !self.hub.info().push {
            return Ok(());
        }
        let (keys, hint) = {
            let s = self.state.lock().unwrap();
            let parent = push::parent_of(m)
                .and_then(|p| s.writer_of(p))
                .map(String::from);
            let Some(hint) = push::hint_for(m, &s.me, &s.roster, parent.as_deref()) else {
                return Ok(());
            };
            (PushKeys::of(&s.push_key()), hint)
        };
        let sealed = push::seal_hint(&keys, self.hub.keys(), &hint);
        self.hub.send_json(push::hint_frame(&keys, &hint, &sealed))
    }

    /// What this space's pushes are named and sealed with: for opening a pushed hint ([push::open_hint]).
    pub fn push_keys(&self) -> PushKeys {
        PushKeys::of(&self.state.lock().unwrap().push_key())
    }

    /// Registers this device for the space's pushes, and waits for the relay to take it. [Error::Refused] where the
    /// relay sends no pushes or refuses. Register again whenever the token changes.
    pub async fn register_push(&self, reg: &PushRegistration) -> Result<(), Error> {
        let keys = self.push_keys();
        let frame = push::reg_frame(&keys, reg, self.hub.id())?;
        push::ask(&self.hub, frame).await?;
        self.state.lock().unwrap().push_reg = Some((reg.clone(), keys.scope));
        Ok(())
    }

    /// Where a members-only space's key turned: tells of the new push keys ([ChatEvent::PushKeys]) and, where this
    /// device registered for the space's pushes, registers it in the new scope and takes it out of the old, where
    /// nobody hints any more.
    pub(crate) fn follow_push_key(&self) {
        let keys = self.push_keys();
        let (turned, reg) = {
            let mut s = self.state.lock().unwrap();
            let turned = match &s.push_scope {
                Some(was) if *was != keys.scope => {
                    s.push_scope = Some(keys.scope.clone());
                    true
                }
                _ => false,
            };
            (turned, s.push_reg.clone())
        };
        if turned {
            let _ = self.events.send(ChatEvent::PushKeys(keys.clone()));
        }
        let Some((reg, scope)) = reg else {
            return;
        };
        if scope == keys.scope || !self.hub.info().push {
            return;
        }
        if let Ok(frame) = push::reg_frame(&keys, &reg, self.hub.id()) {
            let _ = self.hub.send_json(push::unreg_frame(Some(&scope)));
            let _ = self.hub.send_json(frame);
            self.state.lock().unwrap().push_reg = Some((reg, keys.scope));
        }
    }

    /// Takes this device off the space's pushes. [push::unregister_all] takes it off every space's, for signing out.
    pub async fn unregister_push(&self) -> Result<(), Error> {
        self.state.lock().unwrap().push_reg = None;
        push::ask(&self.hub, push::unreg_frame(Some(&self.push_keys().scope))).await
    }

    /// Edits one of this install's own messages. Where the automod would block the new words it is refused
    /// ([Error::Blocked]) and the message left as it was; where it would hold them, the message is marked held, as
    /// the others will hold it until a moderator lets it through.
    pub fn edit(&self, id: &str, text: &str) -> Result<(), Error> {
        let text = text::cut(text, WORDS_MOST);
        let (at, held) = {
            let s = self.state.lock().unwrap();
            let m = s.get(id).ok_or(Error::Other("no such message".into()))?;
            if m.from != s.me {
                return Err(Error::NotAllowed("only its writer edits a message"));
            }
            if !m.editable() {
                return Err(Error::NotAllowed("only a message's words can be edited"));
            }
            s.must_not_be_timed_out()?;
            let verdict = if s.exempt(&s.me) {
                None
            } else {
                let mut draft = m.clone();
                draft.text = text.clone();
                Some(automod::check(&automod_text(&draft), s.rules()))
            };
            if let Some(v) = verdict
                .as_ref()
                .filter(|v| v.action == AutomodAction::Block)
            {
                let why = v.reasons.first().map(|r| r.category.clone());
                return Err(Error::Blocked(why.unwrap_or_default()));
            }
            (
                // Later than the last edit, or no reader would take it.
                now_ms().max(m.edited.map_or(0, |e| e + 1)),
                verdict.filter(|v| v.action == AutomodAction::Hold),
            )
        };
        let packet = self.say_signed("edit", json!({"id": id, "x": text, "ed": at}), true, None)?;
        let mut s = self.state.lock().unwrap();
        if let Some(k) = s.by_id.get(id).cloned() {
            let m = s.messages.get_mut(&k).unwrap();
            m.text = text;
            m.edited = Some(at);
            m.edit_packet = Some(packet);
            m.automod = held;
        }
        Ok(())
    }

    /// Takes a message away: one's own, or anyone's below one with the right to manage messages.
    pub fn delete(&self, id: &str) -> Result<(), Error> {
        if self.writer(id).is_some() && !self.may_delete(id) {
            return Err(Error::NotAllowed("you can't delete that message"));
        }
        self.say_signed("del", json!({"id": id}), true, None)?;
        self.drop_message(id);
        Ok(())
    }

    /// Says this install is typing, or stopped.
    pub fn typing(&self, on: bool) -> Result<(), Error> {
        self.say(json!({"t": "typing", "on": on}), false, None)
    }

    /// Signs and says a new roster, made by `change` from the one held. Only the owner and admins can; the owner's
    /// always replaces whatever an admin signed before it (it starts a new epoch: [Roster::next_by]).
    pub fn update_roster(&self, change: impl FnOnce(&mut Roster)) -> Result<Roster, Error> {
        // A channel's roster is its group's: changed there, and handed to every channel open from it.
        if let Some(g) = self.group() {
            return g.update_roster(change);
        }
        let keys = self.hub.keys().clone();
        let (next, owner, room, held) = {
            let s = self.state.lock().unwrap();
            if !s.roster.can_manage(&s.me) {
                return Err(Error::NotAllowed(
                    "only the owner and admins change the roles",
                ));
            }
            let mut n = s.roster.next_by(&s.me).map_err(Error::NotAllowed)?;
            let (epoch, version) = (n.epoch, n.version);
            change(&mut n);
            (n.epoch, n.version) = (epoch, version);
            (
                n.signed_by(&keys),
                s.space.owner.clone(),
                s.space.roster_room(),
                s.roster.clone(),
            )
        };
        if !next.trusted_in(&owner, &room) || !next.replaces(&held) {
            return Err(Error::NotAllowed("that roster would not be believed"));
        }
        self.say(json!({"t": "roster", "r": next.to_json()}), true, None)?;
        self.take_roster(next.clone());
        Ok(next)
    }

    /// Bans `id` for good and puts them out now: [SpaceChat::ban_member] with no reason.
    pub fn ban(&self, id: &str) -> Result<(), Error> {
        self.ban_member(id, None).map(|_| ())
    }

    /// Bans `id` for good and puts them out now. An admin is one no longer, also once the ban is lifted. Where this
    /// install may change the roster the ban is written in it; where not (a moderator), it goes as a signed `ban`
    /// packet, which every library takes as the roster's own. Answers whether they are off the member list now (`None`
    /// in a space that has none): a ban takes them off it only where this install may change it, or a backend that may
    /// does.
    pub fn ban_member(&self, id: &str, reason: Option<&str>) -> Result<BanResult, Error> {
        if !self.may_ban(id) {
            return Err(Error::NotAllowed("you can't ban them"));
        }
        if self.roster().can_manage(self.hub.id()) {
            let id2 = id.to_string();
            self.update_roster(move |r| {
                r.drop_admin(&id2);
                r.banned.insert(id2);
            })?;
        } else {
            self.say_ban(id, true, reason)?;
        }
        self.say_signed("kick", json!({"to": id}), false, None)?;
        Ok(BanResult {
            removed_from_list: self.off_the_list(id)?,
        })
    }

    /// Takes `id` off the member list where this install may; answers whether they are off it now (`None`: no list).
    fn off_the_list(&self, id: &str) -> Result<Option<bool>, Error> {
        let (on, known, may) = {
            let s = self.state.lock().unwrap();
            let Some(mo) = &s.mo else { return Ok(None) };
            (
                mo.st.members.as_ref().is_some_and(|m| m.contains_key(id)),
                mo.st.members.is_some(),
                mo.st.may_manage(&s.me),
            )
        };
        if !on {
            return Ok(Some(known));
        }
        if !may {
            return Ok(Some(false));
        }
        self.remove_member(id)?;
        Ok(Some(true))
    }

    /// Lets `id` back in, as an admin only where the owner lifts a ban that left them one. A ban in the roster is lifted
    /// by those who may change it; a `ban` packet's, by anyone who may ban them.
    pub fn unban(&self, id: &str) -> Result<(), Error> {
        let (by_packet, manage, may) = {
            let s = self.state.lock().unwrap();
            let by_packet = s.mods.lock().unwrap().bans.current(&s.roster, id).is_some();
            (
                by_packet,
                s.roster.can_manage(&s.me),
                !s.roster.banned.contains(id) && by_packet && may_ban_by(&s.roster, &s.me, id),
            )
        };
        if manage {
            let (id2, me) = (id.to_string(), self.hub.keys().id());
            self.update_roster(move |r| {
                r.banned.remove(&id2);
                if !r.is_owner(&me) {
                    r.drop_admin(&id2);
                }
            })?;
            if by_packet {
                self.say_ban(id, false, None)?;
            }
            return Ok(());
        }
        if !may {
            return Err(Error::NotAllowed("you can't lift that ban"));
        }
        self.say_ban(id, false, None)
    }

    /// Mutes `id` in the space's calls, for everyone (`on` false lifts it). Written in the roster, so only the owner
    /// and admins can. It mutes calls only: [SpaceChat::timeout] stops someone writing.
    pub fn mute(&self, id: &str, on: bool) -> Result<(), Error> {
        {
            let s = self.state.lock().unwrap();
            if !s.roster.can(&s.me, Perm::MuteOthers) || !s.roster.outranks(&s.me, id) {
                return Err(Error::NotAllowed("you can't mute them"));
            }
        }
        let id2 = id.to_string();
        self.update_roster(move |r| {
            if on {
                r.muted.insert(id2);
            } else {
                r.muted.remove(&id2);
            }
        })
        .map(|_| ())
    }

    /// Says the roster held again, kept, so the hub keeps it among the room's newest packets for whoever joins
    /// later. The hub keeps only so many (300 by default); in a busy space a keeper says it again now and then. It is
    /// the same signed roster, so nobody holding it changes anything. Does nothing where no one has signed one yet.
    pub fn announce_roster(&self) -> Result<(), Error> {
        if let Some(g) = self.group() {
            return g.announce_roster();
        }
        let r = self.roster();
        if r.sig.is_none() {
            return Ok(());
        }
        self.say(json!({"t": "roster", "r": r.to_json()}), true, None)
    }

    /// Gives `id` a role (`moderator`, `member`, or one of the space's own). Admin is [SpaceChat::grant_admin].
    pub fn set_role(&self, id: &str, role: &str) -> Result<(), Error> {
        if !self.may_set_role(id, role) {
            return Err(Error::NotAllowed("you can't give them that role"));
        }
        if role == Role::ADMIN {
            return self.grant_admin(id);
        }
        let (id2, role2) = (id.to_string(), role.to_string());
        self.update_roster(move |r| {
            r.assigned.insert(id2.clone(), role2);
            r.admin_grants.remove(&id2);
        })
        .map(|_| ())
    }

    /// Names `id` an admin: only the owner can.
    pub fn grant_admin(&self, id: &str) -> Result<(), Error> {
        let keys = self.hub.keys().clone();
        let id2 = id.to_string();
        if !self.state.lock().unwrap().roster.is_owner(&keys.id()) {
            return Err(Error::NotAllowed("only the owner names admins"));
        }
        self.update_roster(move |r| r.grant_admin(&keys, &id2))
            .map(|_| ())
    }

    /// Deprecated: [SpaceChat::kick], which in a members-only space takes them off the list too. Puts `id` out now;
    /// they can come back.
    pub fn remove(&self, id: &str) -> Result<(), Error> {
        {
            let s = self.state.lock().unwrap();
            if !may_remove_by(&s.roster, &s.me, id) {
                return Err(Error::NotAllowed("you can't remove them"));
            }
        }
        self.say_signed("kick", json!({"to": id}), false, None)
            .map(|_| ())
    }

    // --- moderation (moderation.rs) ------------------------------------------------------------------------------

    /// The group this is a channel of, or this chat: where timeouts, bans and where reports go are said.
    fn root(&self) -> SpaceChat {
        self.group().unwrap_or_else(|| self.clone())
    }

    /// The writer of message `id`, shown or held here.
    fn writer(&self, id: &str) -> Option<String> {
        self.state.lock().unwrap().writer_of(id).map(String::from)
    }

    /// The role `member_id` holds, by the roster held: for a badge.
    pub fn role_of(&self, member_id: &str) -> Role {
        self.state.lock().unwrap().roster.role_of(member_id)
    }

    /// Whether this install may delete message `id`: its own, or the owner, or one who manages messages above its writer.
    pub fn may_delete(&self, id: &str) -> bool {
        let s = self.state.lock().unwrap();
        s.writer_of(id)
            .is_some_and(|w| may_delete_by(&s.roster, &s.me, w))
    }

    /// Whether this install may hide message `id` for review: as [SpaceChat::may_delete], never its own.
    pub fn may_hide(&self, id: &str) -> bool {
        let s = self.state.lock().unwrap();
        s.writer_of(id)
            .is_some_and(|w| may_hide_by(&s.roster, &s.me, w))
    }

    /// Whether this install may let held message `id` through: the owner, or one who manages messages above its writer.
    pub fn may_approve(&self, id: &str) -> bool {
        let s = self.state.lock().unwrap();
        let r = &s.roster;
        s.held.get(id).is_some_and(|(_, h)| {
            r.is_owner(&s.me)
                || (r.can(&s.me, Perm::ManageMessages) && r.outranks(&s.me, &h.message.from))
        })
    }

    /// Whether this install may time `member_id` out: the owner, or one above them who may mute others.
    pub fn may_timeout(&self, member_id: &str) -> bool {
        let s = self.state.lock().unwrap();
        may_timeout_by(&s.roster, &s.me, member_id)
    }

    /// Whether this install may put `member_id` out ([SpaceChat::kick]): one above them who may remove members, and in a
    /// members-only space one who may change the member list too.
    pub fn may_remove(&self, member_id: &str) -> bool {
        let s = self.state.lock().unwrap();
        may_remove_by(&s.roster, &s.me, member_id)
            && s.mo.as_ref().is_none_or(|mo| mo.st.may_manage(&s.me))
    }

    /// Whether this install may ban `member_id`: the owner, or one above them who may ban.
    pub fn may_ban(&self, member_id: &str) -> bool {
        let s = self.state.lock().unwrap();
        let r = &s.roster;
        may_ban_by(r, &s.me, member_id) && (r.is_owner(&s.me) || !r.is_banned(&s.me))
    }

    /// Whether this install may give `member_id` role `role` ([SpaceChat::set_role]): the owner, or an admin; admin only
    /// the owner gives. Nobody changes the owner's.
    pub fn may_set_role(&self, member_id: &str, role: &str) -> bool {
        let s = self.state.lock().unwrap();
        may_set_role_by(&s.roster, &s.me, member_id, role)
    }

    /// The roles this install may give `member_id`, highest first.
    pub fn assignable_roles(&self, member_id: &str) -> Vec<Role> {
        let s = self.state.lock().unwrap();
        let all = if s.roster.roles.is_empty() {
            Role::defaults_for(s.space.kind)
        } else {
            s.roster.roles.clone()
        };
        let mut out: Vec<Role> = all
            .into_iter()
            .filter(|x| may_set_role_by(&s.roster, &s.me, member_id, &x.id))
            .collect();
        out.sort_by(|a, b| b.rank.cmp(&a.rank));
        out
    }

    /// Puts `member_id` out now; they may be invited again, or ask again. In a space open to anyone with its link they
    /// are put out of the room; in a members-only space they are taken off the member list too, so only the owner and
    /// the list's admins may. Answers whether they are off the list (false in a space with none).
    pub fn kick(&self, member_id: &str) -> Result<KickResult, Error> {
        {
            let s = self.state.lock().unwrap();
            if !may_remove_by(&s.roster, &s.me, member_id) {
                return Err(Error::NotAllowed("you can't remove them"));
            }
            if s.mo.as_ref().is_some_and(|mo| !mo.st.may_manage(&s.me)) {
                return Err(Error::NotAllowed(
                    "only the owner and the list's admins remove members",
                ));
            }
        }
        let off = self.off_the_list(member_id)?;
        self.say_signed("kick", json!({"to": member_id}), false, None)?;
        Ok(KickResult {
            removed_from_list: off == Some(true),
        })
    }

    /// Everyone banned here, sorted: by the roster, and by `ban` packets that count.
    pub fn banned(&self) -> Vec<String> {
        let s = self.state.lock().unwrap();
        let all: BTreeSet<&String> = s
            .roster
            .banned
            .iter()
            .chain(&s.roster.also_banned)
            .collect();
        all.into_iter().cloned().collect()
    }

    /// How many messages are held for review here: for a badge.
    pub fn held_count(&self) -> usize {
        self.state.lock().unwrap().held.len()
    }

    /// Takes held message `id` away, for everyone: [SpaceChat::delete] of a held message.
    pub fn reject(&self, id: &str) -> Result<(), Error> {
        if !self.state.lock().unwrap().held.contains_key(id) {
            return Err(Error::Other("no such held message".into()));
        }
        self.delete(id)
    }

    /// Hides message `id` for review, for everyone but its writer, until it is shown again ([SpaceChat::unhide]).
    pub fn hide(&self, id: &str) -> Result<(), Error> {
        self.switch_hidden(id, true)
    }

    /// Shows message `id` again after [SpaceChat::hide]. The automod may still hold it.
    pub fn unhide(&self, id: &str) -> Result<(), Error> {
        self.switch_hidden(id, false)
    }

    fn switch_hidden(&self, id: &str, on: bool) -> Result<(), Error> {
        let Some(writer) = self.writer(id) else {
            return Err(Error::Other("no such message".into()));
        };
        {
            let s = self.state.lock().unwrap();
            if !may_hide_by(&s.roster, &s.me, &writer) {
                return Err(Error::NotAllowed("you can't hide that message"));
            }
        }
        self.say_hide(id, on)
    }

    fn say_hide(&self, id: &str, on: bool) -> Result<(), Error> {
        // Later than every switch on it, so this one is the newest.
        let (me, at) = {
            let s = self.state.lock().unwrap();
            let mut at = now_ms();
            for x in s.hides.of(id) {
                at = at.max(x.at + 1);
            }
            (s.me.clone(), at)
        };
        let packet = self.say_signed("hide", json!({"id": id, "on": on, "at": at}), true, None)?;
        let h = HideSwitch {
            id: id.into(),
            by: me,
            on,
            at,
            packet,
        };
        self.state.lock().unwrap().take_hide(h, &self.events);
        Ok(())
    }

    /// Times `member_id` out until `o.until` (milliseconds since 1970, or [TIMEOUT_FOREVER]): what they write, react or
    /// edit from now until then isn't taken, everywhere in the group or in one `o.channel` of it. In a channel, said
    /// through its group. Only the owner, and those above them who may mute others, can.
    pub fn timeout(&self, member_id: &str, o: &TimeoutOptions) -> Result<(), Error> {
        if !self.may_timeout(member_id) {
            return Err(Error::NotAllowed("you can't time them out"));
        }
        self.say_timeout(
            member_id,
            o.until,
            o.channel.as_deref(),
            o.reason.as_deref(),
        )
    }

    /// Ends `member_id`'s timeout, everywhere or in `channel`. What they wrote while it lasted stays out.
    pub fn end_timeout(&self, member_id: &str, channel: Option<&str>) -> Result<(), Error> {
        if !self.may_timeout(member_id) {
            return Err(Error::NotAllowed("you can't time them out"));
        }
        self.say_timeout(member_id, 0, channel, None)
    }

    /// `member_id`'s timeout now, where they have one: until when, and who said it. In `channel` (in a channel chat, its
    /// own where `None`), one of the whole group or of that channel.
    pub fn timed_out(&self, member_id: &str, channel: Option<&str>) -> Option<Timeout> {
        let s = self.state.lock().unwrap();
        let ch = channel.map(String::from).or_else(|| s.channel_id());
        let b = s.mods.lock().unwrap();
        b.timeouts
            .at(&s.roster, member_id, ch.as_deref(), now_ms())
            .cloned()
    }

    fn say_timeout(
        &self,
        to: &str,
        until: u64,
        ch: Option<&str>,
        reason: Option<&str>,
    ) -> Result<(), Error> {
        let root = self.root();
        let at = {
            let s = root.state.lock().unwrap();
            if let Some(ch) = ch {
                let known = s.group_list.as_ref();
                if !known.is_some_and(|l| l.channels.iter().any(|c| c.id == ch)) {
                    return Err(Error::Other("no such channel".into()));
                }
            }
            let b = s.mods.lock().unwrap();
            now_ms().max(b.timeouts.newest(to, ch).map_or(0, |t| t.at + 1))
        };
        if until != 0 && (until > text::TIME_MOST || until <= at) {
            return Err(Error::Other(
                "not a timeout: it ends after it starts".into(),
            ));
        }
        let rs = reason_of(reason.map(Value::from).as_ref(), REASON_MOST);
        // `mb`, not `to`: a packet with a `to` is for that one reader alone.
        let mut fields = json!({"mb": to, "u": until, "at": at});
        if let Some(ch) = ch {
            fields["ch"] = ch.into();
        }
        if let Some(rs) = &rs {
            fields["rs"] = rs.clone().into();
        }
        let packet = root.say_signed("tmo", fields, true, None)?;
        let t = Timeout {
            to: to.into(),
            ch: ch.map(String::from),
            until,
            at,
            by: self.hub.id().into(),
            reason: rs,
            packet,
        };
        root.state.lock().unwrap().take_timeout(t, &root.events);
        Ok(())
    }

    fn say_ban(&self, to: &str, on: bool, reason: Option<&str>) -> Result<(), Error> {
        let root = self.root();
        let at = {
            let s = root.state.lock().unwrap();
            let b = s.mods.lock().unwrap();
            now_ms().max(b.bans.newest(to).map_or(0, |x| x.at + 1))
        };
        let rs = reason_of(reason.map(Value::from).as_ref(), REASON_MOST);
        let mut fields = json!({"mb": to, "on": on, "at": at});
        if let Some(rs) = &rs {
            fields["rs"] = rs.clone().into();
        }
        let packet = root.say_signed("ban", fields, true, None)?;
        let b = BanSwitch {
            to: to.into(),
            on,
            at,
            by: self.hub.id().into(),
            reason: rs,
            packet,
        };
        root.state.lock().unwrap().take_ban(b, &root.events);
        Ok(())
    }

    /// In the group: takes the timeouts and bans heard in a channel.
    fn take_mods(&self, mods: Vec<ModOut>) {
        if mods.is_empty() {
            return;
        }
        let mut s = self.state.lock().unwrap();
        for m in mods {
            match m {
                ModOut::Timeout(t) => s.take_timeout(t, &self.events),
                ModOut::Ban(b) => s.take_ban(b, &self.events),
            }
        }
    }

    /// The keys (66 hex) reports here go to: the newest list the owner or an admin said ([SpaceChat::set_report_keys]),
    /// else the owner's key. Empty in a space with no owner.
    pub fn report_keys(&self) -> Vec<String> {
        self.state.lock().unwrap().report_keys()
    }

    /// Says, signed, where reports here go: [REPORT_KEYS_MOST] keys at most. Only the owner and admins can.
    pub fn set_report_keys(&self, keys: &[String]) -> Result<(), Error> {
        let root = self.root();
        let (me, at) = {
            let s = self.state.lock().unwrap();
            if !may_set_report_keys_by(&s.roster, &s.me) {
                return Err(Error::NotAllowed(
                    "only the owner and admins say where reports go",
                ));
            }
            let b = s.mods.lock().unwrap();
            let held = b.report_keys.current(&s.roster).map_or(0, |l| l.at + 1);
            (s.me.clone(), now_ms().max(held))
        };
        let list = report_keys_of(&json!(keys)).ok_or_else(|| {
            Error::Other(format!(
                "not a list of report keys: {REPORT_KEYS_MOST} public keys at most, each once"
            ))
        })?;
        let packet = root.say_signed("rkeys", json!({"ks": list, "at": at}), true, None)?;
        let l = ReportKeys {
            keys: list,
            at,
            by: me,
            packet,
        };
        self.state
            .lock()
            .unwrap()
            .mods
            .lock()
            .unwrap()
            .report_keys
            .take(l);
        Ok(())
    }

    /// Reports a message or a member to those reports here go to ([SpaceChat::report_keys]), sealed to each, so nobody
    /// else reads it: `reason` one of [REPORT_REASONS], with a note where there is one. A message's report carries what
    /// it said, signed by its writer ([SpaceChat::report_evidence]). [REPORTS_PER_MINUTE] a minute at most.
    pub fn report(
        &self,
        target: &ReportTarget,
        reason: &str,
        note: Option<&str>,
    ) -> Result<(), Error> {
        let mine = self.hub.keys().public_hex();
        let json = {
            let mut s = self.state.lock().unwrap();
            if s.report_keys().iter().all(|k| *k == mine) {
                return Err(Error::Other("no one takes reports here".into()));
            }
            if !REPORT_REASONS.contains(&reason) {
                return Err(Error::Other(format!(
                    "not a reason: one of {}",
                    REPORT_REASONS.join(", ")
                )));
            }
            let (tg, ev) = match target {
                ReportTarget::Message(id) => {
                    let m = s
                        .get(id)
                        .or_else(|| s.held.get(id).map(|(_, h)| &h.message))
                        .ok_or(Error::Other("no such message".into()))?;
                    (json!({"m": id}), evidence_of(m))
                }
                ReportTarget::Member(u) => {
                    if !text::is_id(u) {
                        return Err(Error::Other("no such member".into()));
                    }
                    (json!({"u": u}), None)
                }
            };
            let now = now_ms();
            s.reports_sent.retain(|t| now.saturating_sub(*t) < 60_000);
            if s.reports_sent.len() >= REPORTS_PER_MINUTE {
                return Err(Error::Other("too many reports".into()));
            }
            s.reports_sent.push(now);
            let mut j = json!({"t": "report", "rm": s.room});
            if let Some(ch) = s.channel_id() {
                j["ch"] = ch.into();
            }
            j["tg"] = tg;
            j["r"] = reason.into();
            if let Some(nt) = reason_of(note.map(Value::from).as_ref(), NOTE_MOST) {
                j["nt"] = nt.into();
            }
            if let Some(ev) = ev {
                j["ev"] = ev.into();
            }
            j["at"] = now.into();
            j
        };
        for k in self.report_keys().into_iter().filter(|k| *k != mine) {
            let to = crypto::id_of(&hex::decode(&k).map_err(|_| Error::BadKey)?);
            self.hub
                .send_to(&to, &seal_report(self.hub.keys(), &k, &json)?)?;
        }
        Ok(())
    }

    /// What message `id` said, signed by its writer: its packet and latest edit, as a report carries it. `None` where
    /// unsigned or not held.
    pub fn report_evidence(&self, id: &str) -> Option<String> {
        let s = self.state.lock().unwrap();
        let m = s
            .get(id)
            .or_else(|| s.held.get(id).map(|(_, h)| &h.message))?;
        evidence_of(m)
    }

    /// Checks a report's evidence for room `room`: who wrote the message, its id and its words. `None` where it doesn't
    /// check out.
    pub fn verify_evidence(text: &str, room: &str) -> Option<Evidence> {
        verify_evidence(text, room)
    }

    /// The reports that reached this install about this room, newest first: one for each reporter and target.
    pub fn reports(&self) -> Vec<Report> {
        let s = self.state.lock().unwrap();
        let mut all: Vec<Report> = s.reports_heard.values().cloned().collect();
        all.sort_by(|a, b| b.at.cmp(&a.at));
        all
    }

    /// The report in a packet the hub handed `keys` from `from` (a [HubEvent::Packet]); `None` where it isn't one.
    pub fn read_report(keys: &crypto::Keys, from: &str, payload: &[u8]) -> Option<Report> {
        open_report(keys, from, payload)
    }

    /// Calls `f` with every report `hub` hands over from now on, whichever room it is about: for a backend that takes
    /// the reports of many spaces. One for each reporter, room and target. Runs until the hub closes or the task is
    /// aborted.
    pub fn on_report(
        hub: &Hub,
        f: impl Fn(Report) + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let mut rx = hub.events();
        let keys = hub.keys().clone();
        tokio::spawn(async move {
            let mut seen: Recent<()> = Recent::default();
            loop {
                match rx.recv().await {
                    Ok(HubEvent::Packet { from, payload }) => {
                        let Some(r) = open_report(&keys, &from, &payload) else {
                            continue;
                        };
                        let key = report_dedupe_key(&r);
                        if seen.contains(&key) {
                            continue;
                        }
                        seen.put(&key, (), REPORTS_KEPT_MOST);
                        f(r);
                    }
                    Ok(HubEvent::Closed { .. }) | Err(broadcast::error::RecvError::Closed) => break,
                    _ => {}
                }
            }
        })
    }

    /// `member_id`'s messages held here, newest first: `o.limit` at most, with what is held for review where
    /// `o.include_held`, and in a group, across the group's room and its channels open here where `o.across_channels`.
    /// Only what this device holds: the hub keeps a room's newest packets.
    pub fn messages_by(&self, member_id: &str, o: &MessagesByOptions) -> Vec<Message> {
        let chats = if o.across_channels {
            let root = self.root();
            let mut all = vec![root.clone()];
            all.extend(root.channel_chats());
            all
        } else {
            vec![self.clone()]
        };
        let mut out: Vec<Message> = vec![];
        for c in chats {
            let s = c.state.lock().unwrap();
            out.extend(s.messages.values().filter(|m| m.from == member_id).cloned());
            if o.include_held {
                out.extend(
                    s.held
                        .values()
                        .map(|(_, h)| &h.message)
                        .filter(|m| m.from == member_id)
                        .cloned(),
                );
            }
        }
        out.sort_by(|a, b| (b.at, &b.id).cmp(&(a.at, &a.id)));
        out.truncate(o.limit);
        out
    }

    // --- threads ------------------------------------------------------------------------------------------------

    /// The post `id` (or a comment or reply) and everything under it, oldest first at each level by when written and
    /// then id, as in every library. A deleted message with replies under it is a node with no message; one with none
    /// is left out. `None` where `id` isn't here.
    pub fn tree(&self, id: &str) -> Option<ThreadNode> {
        self.state.lock().unwrap().tree(id)
    }

    /// The messages shown right under `id` (a post, comment or reply), oldest first.
    pub fn children(&self, id: &str) -> Vec<Message> {
        self.state.lock().unwrap().children(id)
    }

    /// How many messages are shown right under `id`. Where `id` was deleted and this isn't 0, show a placeholder.
    pub fn child_count(&self, id: &str) -> usize {
        self.state.lock().unwrap().child_count(id)
    }

    /// How many messages are shown under `id`, at every depth.
    pub fn reply_count(&self, id: &str) -> usize {
        self.state.lock().unwrap().reply_count(id)
    }

    // --- reactions ----------------------------------------------------------------------------------------------

    /// The reactions on message `id`: each emoji, most first, then the one first used first.
    pub fn reactions(&self, id: &str) -> Vec<ReactionCount> {
        self.state.lock().unwrap().reactions(id)
    }

    /// Reacts to message `id` (a post, comment or reply) with `emoji`, signed; once a person an emoji.
    pub fn react(&self, id: &str, emoji: &str) -> Result<(), Error> {
        self.say_reaction(id, emoji, true)
    }

    /// Takes back this install's reaction with `emoji` on message `id`.
    pub fn unreact(&self, id: &str, emoji: &str) -> Result<(), Error> {
        self.say_reaction(id, emoji, false)
    }

    fn say_reaction(&self, id: &str, emoji: &str, on: bool) -> Result<(), Error> {
        if !is_emoji(emoji) {
            return Err(Error::Other(format!(
                "not a reaction: an emoji is 1 to {EMOJI_MOST} characters, with no spaces"
            )));
        }
        let (me, at) = {
            let s = self.state.lock().unwrap();
            if !s.by_id.contains_key(id) && !s.held.contains_key(id) {
                return Err(Error::Other("no such message".into()));
            }
            if !s.roster.can(&s.me, Perm::Comment) {
                return Err(Error::NotAllowed("this space's roles don't let you react"));
            }
            s.must_not_be_timed_out()?;
            let had = s.reaction(id, &s.me, emoji);
            if had.is_some_and(|r| r.on) == on {
                return Ok(());
            }
            if on && s.reacted_with(id, &s.me) >= REACTIONS_PER_PERSON {
                return Err(Error::Other(format!(
                    "too many: {REACTIONS_PER_PERSON} reactions on a message at most"
                )));
            }
            // Later than the last, or no reader would take it.
            (s.me.clone(), now_ms().max(had.map_or(0, |r| r.at + 1)))
        };
        let packet = self.say_signed(
            "react",
            json!({"id": id, "e": emoji, "on": on, "at": at}),
            true,
            None,
        )?;
        let r = Reaction {
            id: id.into(),
            by: me,
            emoji: emoji.into(),
            on,
            at,
            packet,
        };
        self.state.lock().unwrap().take_reaction(r, &self.events);
        Ok(())
    }

    // --- pinned messages and comments turned off (pins.rs) -----------------------------------------------------

    /// The ids of the pinned messages, pinned message #1 first: the newest list from someone who may pin.
    pub fn pins(&self) -> Vec<String> {
        self.state.lock().unwrap().pins()
    }

    /// The pinned messages held here, in order: an id whose message isn't held (yet) is left out.
    pub fn pinned(&self) -> Vec<Message> {
        let s = self.state.lock().unwrap();
        s.pins()
            .iter()
            .filter_map(|id| s.get(id).cloned())
            .collect()
    }

    /// Whether this install may pin: the owner, or someone who may manage messages.
    pub fn may_pin(&self) -> bool {
        let s = self.state.lock().unwrap();
        may_pin(&s.roster, &s.me)
    }

    /// Pins message `id` as pinned message #1; the rest move down, the last going past [PINS_MOST].
    pub fn pin(&self, id: &str) -> Result<(), Error> {
        let ids = {
            let s = self.state.lock().unwrap();
            if s.get(id).is_none() {
                return Err(Error::Other("no such message".into()));
            }
            let mut ids = vec![id.to_string()];
            ids.extend(s.pins().into_iter().filter(|x| x != id));
            ids.truncate(PINS_MOST);
            ids
        };
        self.set_pins(&ids)
    }

    /// Unpins message `id`.
    pub fn unpin(&self, id: &str) -> Result<(), Error> {
        let ids: Vec<String> = self.pins().into_iter().filter(|x| x != id).collect();
        self.set_pins(&ids)
    }

    /// Sets the whole list of pinned messages, #1 first, signed: [PINS_MOST] at most, each once.
    pub fn set_pins(&self, ids: &[String]) -> Result<(), Error> {
        let (me, at) = {
            let s = self.state.lock().unwrap();
            if !may_pin(&s.roster, &s.me) {
                return Err(Error::NotAllowed(
                    "only the owner and those who manage messages pin",
                ));
            }
            // Later than the list that counts, or no reader would take it in its place.
            let held = s.pin_book.current(&s.roster).map_or(0, |l| l.at + 1);
            (s.me.clone(), now_ms().max(held))
        };
        let list = pin_ids_of(&json!(ids)).ok_or_else(|| {
            Error::Other(format!(
                "not a pin list: {PINS_MOST} message ids at most, each once"
            ))
        })?;
        let packet = self.say_signed("pins", json!({"ids": list, "at": at}), true, None)?;
        let l = PinList {
            by: me,
            ids: list,
            at,
            packet,
        };
        self.state.lock().unwrap().take_pins(l, &self.events);
        Ok(())
    }

    /// Whether comments on post `id` are on, by the newest switch that counts. True for a post not held.
    pub fn comments_open(&self, id: &str) -> bool {
        self.state.lock().unwrap().comments_open(id)
    }

    /// Whether this install may turn comments on post `id` on or off: its writer, the owner, or a moderator above them.
    pub fn may_turn_comments(&self, id: &str) -> bool {
        let s = self.state.lock().unwrap();
        s.get(id)
            .is_some_and(|p| p.thread.is_none() && may_turn_comments(&s.roster, &s.me, &p.from))
    }

    /// Turns comments on post `id` on (`open`) or off, for everyone, signed.
    pub fn set_comments(&self, id: &str, open: bool) -> Result<(), Error> {
        let (me, at) = {
            let s = self.state.lock().unwrap();
            let Some(post) = s.get(id).filter(|p| p.thread.is_none()) else {
                return Err(Error::Other("no such post".into()));
            };
            if !may_turn_comments(&s.roster, &s.me, &post.from) {
                return Err(Error::NotAllowed(
                    "only its writer and those above them who manage messages turn a post's comments on or off",
                ));
            }
            // Later than every switch on it, so this one is the newest.
            let mut at = now_ms().max(if post.no_comments { post.at + 1 } else { 0 });
            for sw in s.switches.of(id) {
                at = at.max(sw.at + 1);
            }
            // And later than every comment shown under it: one as late would be judged by this switch, and turned away.
            for m in s.messages.values() {
                if m.thread.as_deref() == Some(id) {
                    at = at.max(m.at + 1);
                }
            }
            (s.me.clone(), at)
        };
        let packet =
            self.say_signed("cmts", json!({"id": id, "on": open, "at": at}), true, None)?;
        let sw = CommentSwitch {
            id: id.into(),
            by: me,
            on: open,
            at,
            packet,
        };
        self.state.lock().unwrap().take_switch(sw, &self.events);
        Ok(())
    }

    /// Leaves the chat's room; a group's closes its channels open from it too.
    pub fn close(&self) {
        let (group, links) = {
            let mut s = self.state.lock().unwrap();
            (s.group.clone(), std::mem::take(&mut s.channels))
        };
        for c in links.iter().filter_map(ChannelLink::chat) {
            c.close();
        }
        if let Some(g) = group {
            g.state
                .lock()
                .unwrap()
                .channels
                .retain(|l| !std::ptr::eq(l.state.as_ptr(), Arc::as_ptr(&self.state)));
        }
        let _ = self.hub.leave(&self.room());
    }

    fn drop_message(&self, id: &str) {
        self.state.lock().unwrap().drop_id(id, &self.events);
    }

    fn take_roster(&self, r: Roster) {
        self.state.lock().unwrap().take_roster(r, &self.events);
    }

    /// Takes a roster believed in this space (checked as it came) where it replaces the one held.
    fn offer_roster(&self, r: Roster) {
        let mut s = self.state.lock().unwrap();
        if r.replaces(&s.roster) {
            s.take_roster(r, &self.events);
        }
    }

    // --- groups and channels (groups.rs) --------------------------------------------------------------------------

    /// A group's channels, by place and then id: as its owner listed them. Empty in a space that lists none.
    pub fn channels(&self) -> Vec<Channel> {
        let s = self.state.lock().unwrap();
        s.group_list
            .as_ref()
            .filter(|_| s.group.is_none())
            .map(|l| l.channels.clone())
            .unwrap_or_default()
    }

    /// In a channel, its group's chat; `None` in any other.
    pub fn group(&self) -> Option<SpaceChat> {
        self.state.lock().unwrap().group.clone()
    }

    /// In a channel, the channel as its group's list says it now (`None` where the list no longer names it); `None` in
    /// any other.
    pub fn channel(&self) -> Option<Channel> {
        self.state.lock().unwrap().channel.clone()
    }

    /// Sets the group's whole list of channels, signed: only its owner can. A channel's room is made from its id, so
    /// an id names the same channel for good; its name, kind, place and the rest can change.
    pub fn set_channels(&self, channels: &[Channel]) -> Result<Vec<Channel>, Error> {
        let (v, at) = {
            let s = self.state.lock().unwrap();
            if s.space.channel_of.is_some() {
                return Err(Error::Other(
                    "a channel has no channels: set them on its group".into(),
                ));
            }
            if !s.roster.is_owner(&s.me) {
                return Err(Error::NotAllowed("only the owner sets a group's channels"));
            }
            let held = s.group_list.as_ref();
            (
                held.map_or(0, |l| l.v) + 1,
                now_ms().max(held.map_or(0, |l| l.at + 1)),
            )
        };
        check_channels(channels)?;
        let ch: Vec<Value> = channels.iter().map(channel_json).collect();
        let packet = self.say_signed("group", json!({"v": v, "ch": ch, "at": at}), true, None)?;
        let read = text::read_json(&packet).unwrap_or_default();
        let l = GroupList {
            v,
            at,
            channels: channels_of(&read["ch"]).unwrap_or_default(),
            packet,
        };
        self.state.lock().unwrap().take_group_list(l, &self.events);
        Ok(self.channels())
    }

    /// Opens channel `id` of this group, as this install (and under its name): it shares the group's roster and, in a
    /// members-only group, its member list and keys. Closed with the group, or on its own.
    pub async fn open_channel(&self, id: &str) -> Result<SpaceChat, Error> {
        let (space, name, entry, roster, members) = {
            let s = self.state.lock().unwrap();
            if s.space.channel_of.is_some() {
                return Err(Error::Other(
                    "a channel has no channels: open them from its group".into(),
                ));
            }
            let Some(c) = s
                .group_list
                .as_ref()
                .and_then(|l| l.channels.iter().find(|c| c.id == id))
            else {
                return Err(Error::Other(format!("no such channel: {id}")));
            };
            (
                Space::channel(&s.space, id, &c.name)?,
                s.name.clone(),
                c.clone(),
                s.roster.clone(),
                s.mo.as_ref().map(|mo| mo.st.clone()),
            )
        };
        Self::start(
            &self.hub,
            space,
            &name,
            Some(roster),
            members,
            Some((self.clone(), entry)),
        )
        .await
    }

    /// A group's profile: what is shown of it to anyone. `None` where its owner has set none.
    pub fn profile(&self) -> Option<GroupProfile> {
        self.state
            .lock()
            .unwrap()
            .profile
            .as_ref()
            .map(|p| p.profile.clone())
    }

    /// The signed packet of the group's profile, to hand to anyone who isn't a member (a directory, a page to join
    /// from): [crate::groups::open_group_profile] checks it with the group's chat room and its owner's key.
    pub fn profile_packet(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .profile
            .as_ref()
            .map(|p| p.packet.clone())
    }

    /// Sets the group's profile, signed, in place of the last: only its owner can. Fields left out are none.
    pub fn set_profile(&self, p: &GroupProfile) -> Result<GroupProfile, Error> {
        let (v, at) = {
            let s = self.state.lock().unwrap();
            if s.space.channel_of.is_some() {
                return Err(Error::Other("a channel's profile is its group's".into()));
            }
            if !s.roster.is_owner(&s.me) {
                return Err(Error::NotAllowed("only the owner sets a group's profile"));
            }
            let held = s.profile.as_ref();
            (
                held.map_or(0, |h| h.v) + 1,
                now_ms().max(held.map_or(0, |h| h.at + 1)),
            )
        };
        let mut fields = Map::new();
        fields.insert("v".into(), v.into());
        fields.extend(profile_json(p)?);
        fields.insert("at".into(), at.into());
        let fields = Value::Object(fields);
        let packet = self.say_signed("gprof", fields.clone(), true, None)?;
        let held = HeldProfile {
            v,
            at,
            profile: profile_of(&fields),
            packet,
        };
        let out = held.profile.clone();
        self.state.lock().unwrap().take_profile(held, &self.events);
        Ok(out)
    }

    /// Hands a members-only group's list and keys to its channels open from it (each holds a copy, so it never waits on
    /// the group's lock), and reads what waited there for new keys.
    pub(crate) fn share_members(&self) {
        let (st, links) = {
            let s = self.state.lock().unwrap();
            let Some(mo) = &s.mo else { return };
            if s.channels.is_empty() {
                return;
            }
            (mo.st.clone(), s.channels.clone())
        };
        for c in links.iter().filter_map(ChannelLink::chat) {
            let (lot, first, turned) = {
                let mut cs = c.state.lock().unwrap();
                let Some(mo) = cs.mo.as_mut() else { continue };
                let was = mo.st.newest_key();
                let took = st.keys.len() != mo.st.keys.len() || st.newest_key() != was;
                mo.st = st.clone();
                let lot: Vec<(String, Vec<u8>)> = if took { mo.take_stalled() } else { vec![] };
                (lot, took && was == 0, took)
            };
            if turned {
                c.follow_push_key();
            }
            for (from, payload) in lot {
                c.heard(&from, &payload);
            }
            if first {
                c.greet(None, true);
                c.ask_sync();
            }
        }
    }

    /// A group's channels open from it, put out with it.
    pub(crate) fn channel_chats(&self) -> Vec<SpaceChat> {
        let s = self.state.lock().unwrap();
        s.channels.iter().filter_map(ChannelLink::chat).collect()
    }

    /// Whether this install answers `asker`'s catching up: the lowest name of those here besides them.
    fn answers(&self, asker: &str) -> bool {
        let s = self.state.lock().unwrap();
        let lowest = s.present.keys().filter(|id| *id != asker).min();
        lowest.is_none_or(|l| s.me.as_str() <= l.as_str())
    }

    fn heard(&self, from: &str, payload: &[u8]) {
        let (me, members_only, epoch, clear, stalled) = {
            let mut s = self.state.lock().unwrap();
            let key = s.space.key();
            let me = s.me.clone();
            match s.mo.as_mut() {
                Some(mo) => {
                    let (e, clear, stalled) = mo.open(&key, from, payload);
                    (me, true, e, clear, stalled)
                }
                None => (me, false, -1, crypto::open(&key, payload), false),
            }
        };
        if stalled {
            self.ask_keys(false);
        }
        let Some(clear) = clear else {
            return;
        };
        let Ok(clear) = String::from_utf8(clear) else {
            return;
        };
        let Some(m) = text::read_json(&clear) else {
            return;
        };
        if let Some(to) = m["to"].as_str() {
            if to != me {
                return;
            }
        }
        if members_only {
            // Under the seed's key, only what is about the list; under an epoch's, nothing about it, and nothing from
            // anyone off it.
            let about = members_chat::about_members(m["t"].as_str().unwrap_or(""));
            if epoch == 0 {
                if about {
                    self.read_members(&m, from);
                }
                return;
            }
            if about || self.admits(from) == Some(false) {
                return;
            }
        }
        if self.roster().is_banned(from) {
            return;
        }
        self.read(&m, &clear, from, &me, from);
    }

    /// Reads one packet (`m`, whose text is `clear`) that `from` sent: where it is signed, its writer is who signed it
    /// and its fields are the signed ones; where not, its writer is `from` (or, in a history, who it names). What
    /// changes only the chat's state is read there ([State::read]); what is answered on the hub, here.
    fn read(&self, m: &Value, clear: &str, from: &str, me: &str, sender: &str) {
        let kind = m["t"].as_str().unwrap_or("");
        let (read, rosters, mods, group) = {
            let mut s = self.state.lock().unwrap();
            let read = s.read(m, clear, from, sender, &self.events);
            (
                read,
                std::mem::take(&mut s.roster_out),
                std::mem::take(&mut s.mods_out),
                s.group.clone(),
            )
        };
        // A roster heard in a channel is the group's: the group takes it and hands it to its channels. So are timeouts
        // and bans.
        if let Some(g) = group {
            for r in rosters {
                g.offer_roster(r);
            }
            g.take_mods(mods);
        }
        let Some((fields, writer, _)) = read else {
            return;
        };
        let m = &fields;
        let roster = self.roster();
        match kind {
            "typing" if writer != me => {
                let _ = self.events.send(ChatEvent::Typing {
                    id: writer,
                    on: m["on"] == true,
                });
            }
            "hi" if writer != me => {
                let mut s = self.state.lock().unwrap();
                if s.present.len() >= PRESENT_MOST && !s.present.contains_key(&writer) {
                    return;
                }
                let p = Person {
                    id: writer.clone(),
                    name: s.shown_name(
                        &writer,
                        &text::cut(m["n"].as_str().unwrap_or(""), NAME_MOST),
                    ),
                    username: m["u"].as_str().map(|u| text::cut(u, NAME_MOST)),
                };
                s.present.insert(writer.clone(), p.clone());
                drop(s);
                let _ = self.events.send(ChatEvent::Hello(p));
                if m["q"] == true {
                    self.greet(Some(&writer), false);
                }
            }
            // Only from whoever signed it, as the hub says: nobody hands a kick on, so one that comes from anyone else is
            // an old one said again.
            "kick" if m["to"] == me && writer == sender => {
                if roster.can(&writer, Perm::RemoveMembers) && roster.outranks(&writer, me) {
                    // Put out: no more pushes of the space to this device.
                    if self.hub.info().push {
                        let _ = self
                            .hub
                            .send_json(push::unreg_frame(Some(&self.push_keys().scope)));
                    }
                    let _ = self.events.send(ChatEvent::Removed {
                        banned: roster.is_banned(me),
                    });
                    self.close();
                }
            }
            "sync?" if writer != me => {
                if !self.may_answer(&writer) {
                    return;
                }
                if self.answers(&writer) {
                    let since = time_of(m.get("since")).unwrap_or(0);
                    let have: Option<std::collections::HashSet<String>> =
                        m["have"].as_array().map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect()
                        });
                    let from_at = time_of(m.get("from")).unwrap_or(0);
                    // In a members-only space, only what was said in the epochs the asker is owed.
                    let cutoff = self.history_from(&writer);
                    let (missed, approvals, reactions, marks): (
                        Vec<Value>,
                        Vec<Value>,
                        Vec<Value>,
                        Vec<Value>,
                    ) = {
                        let s = self.state.lock().unwrap();
                        // What the automod held is handed on with the rest: the asker's own automod decides.
                        let mut known: Vec<&Message> = s
                            .messages
                            .values()
                            .chain(s.held.values().map(|(_, h)| &h.message))
                            .collect();
                        known.sort_by(|a, b| (a.at, &a.id).cmp(&(b.at, &b.id)));
                        let all: Vec<&Message> = known
                            .into_iter()
                            .filter(|x| x.at >= cutoff)
                            .filter(|x| match &have {
                                None => x.at > since,
                                Some(h) => {
                                    (x.at >= from_at || x.at > since)
                                        && !h.contains(&x.id.chars().take(12).collect::<String>())
                                }
                            })
                            .collect();
                        let start = all.len().saturating_sub(ANSWER_MOST);
                        let missed = &all[start..];
                        let ids: std::collections::HashSet<&str> =
                            missed.iter().map(|x| x.id.as_str()).collect();
                        let approvals = s
                            .approval_order
                            .iter()
                            .filter(|id| ids.contains(id.as_str()))
                            .filter_map(|id| s.approvals.get(id))
                            .flatten()
                            .map(AutomodApproval::to_json)
                            .collect();
                        let reactions = s.reaction_packets(missed.iter().map(|x| x.id.as_str()));
                        let marks = s.mark_packets(missed.iter().map(|x| x.id.as_str()));
                        (
                            missed.iter().flat_map(|x| x.stored()).collect(),
                            approvals,
                            reactions,
                            marks,
                        )
                    };
                    // In lots that fit one packet of the relay's 64 KB.
                    let mut lot: Vec<Value> = vec![];
                    let mut size = 0;
                    for x in missed {
                        let n = x.to_string().len();
                        if size + n > 48_000 && !lot.is_empty() {
                            let _ = self.say(
                                json!({"t": "hist", "to": writer, "m": lot}),
                                false,
                                Some(&writer),
                            );
                            lot = vec![];
                            size = 0;
                        }
                        size += n;
                        lot.push(x);
                    }
                    if !lot.is_empty() {
                        let _ = self.say(
                            json!({"t": "hist", "to": writer, "m": lot}),
                            false,
                            Some(&writer),
                        );
                    }
                    // The approvals of what was handed on, after it: an older build passes over `amoks`.
                    for chunk in approvals.chunks(AMOKS_LOT) {
                        let _ = self.say(
                            json!({"t": "amoks", "to": writer, "a": chunk}),
                            false,
                            Some(&writer),
                        );
                    }
                    // And their reactions, each its latest packet: an older build passes over `reacts` too.
                    for chunk in reactions.chunks(REACTS_LOT) {
                        let _ = self.say(
                            json!({"t": "reacts", "to": writer, "r": chunk}),
                            false,
                            Some(&writer),
                        );
                    }
                    // And the pin list that counts, and the comment switches on what was handed on: `marks`, passed
                    // over by older builds.
                    for chunk in marks.chunks(MARKS_LOT) {
                        let _ = self.say(
                            json!({"t": "marks", "to": writer, "p": chunk}),
                            false,
                            Some(&writer),
                        );
                    }
                }
                let am = self.state.lock().unwrap().automod.clone();
                if let Some(am) = am {
                    let theirs = |k| time_of(m.get(k)).unwrap_or(0) as i64;
                    if (am.epoch, am.version) > (theirs("ame"), theirs("amv")) {
                        let _ = self.say(
                            json!({"t": "automod", "to": writer, "a": am.to_json()}),
                            false,
                            Some(&writer),
                        );
                    }
                }
                let theirs = (
                    text::int_in(m.get("e"), 0, text::VERSION_MOST).unwrap_or(0),
                    text::int_in(m.get("v"), 0, text::VERSION_MOST).unwrap_or(-1),
                );
                if roster.sig.is_some() && (roster.epoch, roster.version) > theirs {
                    let _ = self.say(
                        json!({"t": "roster", "to": writer, "r": roster.to_json()}),
                        false,
                        Some(&writer),
                    );
                }
            }
            _ => {}
        }
    }

    /// Whether `asker`'s catching up may be answered now: [ANSWERS_MOST] times in [ANSWERS_IN].
    fn may_answer(&self, asker: &str) -> bool {
        let mut s = self.state.lock().unwrap();
        let now = Instant::now();
        if !s.answered.contains_key(asker) && s.answered.len() >= PRESENT_MOST {
            s.answered
                .retain(|_, t| t.iter().any(|t| now - *t < ANSWERS_IN));
            if s.answered.len() >= PRESENT_MOST {
                return false;
            }
        }
        let times = s.answered.entry(asker.into()).or_default();
        times.retain(|t| now - *t < ANSWERS_IN);
        if times.len() >= ANSWERS_MOST {
            return false;
        }
        times.push(now);
        true
    }
}

/// Whether `by` may take `m` away: its writer, the owner, or one above them with the right to manage messages. The app
/// signs no deletion yet, so an unsigned one, whose sender is only the relay's word, counts of a signed message too, but
/// never from its writer, and never of one by whoever runs the chat ([runs_chat]).
fn may_delete(r: &Roster, by: &str, signed: bool, m: &Message) -> bool {
    if by == m.from {
        return signed || !m.signed;
    }
    above(r, by, &m.from) && (signed || !m.signed || !runs_chat(r, &m.from))
}

/// Whether `by` may take away what `writer` wrote: the owner, or one above them with the right to manage messages.
fn above(r: &Roster, by: &str, writer: &str) -> bool {
    r.is_owner(by) || (r.can(by, Perm::ManageMessages) && r.outranks(by, writer))
}

/// The owner, and who isn't banned and may manage messages, changes the roster or ranks with a moderator or above.
fn runs_chat(r: &Roster, id: &str) -> bool {
    r.is_owner(id)
        || (!r.is_banned(id)
            && (r.can(id, Perm::ManageMessages) || r.can_manage(id) || r.role_of(id).rank >= 20))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Keys, Role, SpaceKind};

    #[test]
    fn an_unsigned_deletion_counts_only_from_above_and_never_of_what_whoever_runs_the_chat_signed()
    {
        let owner = Keys::generate();
        let me = owner.id();
        let mut r = Roster::first_in(&owner.public_hex(), SpaceKind::Text, "room");
        for id in ["admin", "admin2", "banned"] {
            r.grant_admin(&owner, id);
        }
        for id in ["mod", "mod2"] {
            r.assigned.insert(id.into(), Role::MODERATOR.into());
        }
        r.banned.insert("banned".into());
        let mut m =
            Message::from_json(&json!({"id": "a1", "x": "x", "at": 1, "n": "N"}), "v").unwrap();
        let mut may = |by: &str, of: &str, by_signed: bool, m_signed: bool| {
            (m.from, m.signed) = (of.into(), m_signed);
            may_delete(&r, by, by_signed, &m)
        };
        for by in [me.as_str(), "admin", "mod"] {
            assert!(may(by, "v", false, true), "a visitor's, by {by}");
            assert!(!may(by, &me, false, true), "the owner's, by {by}");
        }
        for by in ["v", "v2", "banned"] {
            assert!(!may(by, "v", false, true), "a visitor's, by {by}");
        }
        for of in ["admin", "mod"] {
            for by in [me.as_str(), "admin2", "mod2", of] {
                assert!(!may(by, of, false, true), "{of}'s, by {by}");
            }
            assert!(may(&me, of, true, true) && may(&me, of, false, false));
        }
        assert!(may(&me, "banned", false, true) && may("v", "v", true, true));
        assert!(!may("v2", "v", true, true) && !may("mod", "mod2", true, true));
    }

    #[test]
    fn a_history_says_the_words_as_last_edited() {
        let said = json!({"t": "msg", "id": "a1", "x": "first", "at": 1, "n": "N"});
        let mut m = Message::from_json(&said, "w").unwrap();
        m.text = "second".into();
        m.edited = Some(5);
        let j = m.stored();
        let back = Message::from_json(&j[0], "w").unwrap();
        assert_eq!((back.text.as_str(), back.edited), ("second", Some(5)));
        // Words under a file are in `w`.
        let file = json!({"id": "a2", "x": "a photo", "w": "old", "a": [{}], "at": 1, "n": "N"});
        let mut f = Message::from_json(&file, "w").unwrap();
        f.text = "new".into();
        f.edited = Some(5);
        assert_eq!(Message::from_json(&f.stored()[0], "w").unwrap().text, "new");
        m.signed = true;
        m.packet = Some("P".into());
        m.edit_packet = Some("E".into());
        let j = m.stored();
        assert_eq!(
            (j.len(), &j[0]["p"], &j[1]["p"]),
            (2, &json!("P"), &json!("E"))
        );
        assert_eq!((&j[0]["x"], &j[0]["sg"]), (&json!("second"), &Value::Null));
    }

    #[test]
    fn what_is_too_big_to_hand_on_is_left_out_of_a_history() {
        let keys = crypto::Keys::generate();
        let room = "ab".repeat(16);
        let fields = json!({"id": "a1", "x": "\"".repeat(20_000), "at": 1, "n": "N"});
        let packet = sign_packet(&keys, &room, "msg", fields.as_object().unwrap().clone());
        assert!(packet.len() < MESSAGE_MOST, "it was said all the same");
        let mut m = Message::from_json(&fields, "w").unwrap();
        m.signed = true;
        m.packet = Some(packet);
        assert!(m.stored().is_empty());
        m.packet = Some("P".into());
        assert_eq!(m.stored().len(), 1);
    }

    #[test]
    fn a_message_nests_no_deeper_than_a_history_can_carry() {
        let deep = |n: usize| (0..n).fold(json!(1), |v, _| json!([v]));
        let said = |n| json!({"id": "a1", "x": "x", "at": 1, "new": deep(n)});
        assert!(Message::from_json(&said(47), "w").is_some());
        assert!(Message::from_json(&said(48), "w").is_none());
    }
}

#[cfg(test)]
mod automod_tests {
    use super::*;
    use crate::automod::AutomodLevel;
    use crate::crypto::Keys;

    /// A chat's state as `me` sees it in `owner`'s space, and what it says happened.
    fn state(owner: &Keys, me: &str) -> (State, broadcast::Sender<ChatEvent>) {
        let space = Space::create("Automod", Some(owner));
        let roster = Roster::first(&space.owner, space.kind);
        (
            State::new(me, "Viewer", space, roster),
            broadcast::channel(64).0,
        )
    }

    #[test]
    fn reads_of_a_message_what_the_vectors_say() {
        let v: Value = serde_json::from_str(include_str!("../../vectors/automod.json")).unwrap();
        for c in v["texts"].as_array().unwrap() {
            let m = Message::from_json(&c["message"], "someone").unwrap();
            let text = automod_text(&m);
            assert_eq!(text, c["text"].as_str().unwrap(), "{}", c["about"]);
            assert_eq!(automod::automod_words(&text), c["h"].as_str().unwrap());
        }
    }

    fn message(id: &str, from: &str, text: &str) -> Message {
        let j = json!({"id": id, "x": text, "at": 1, "n": "Writer"});
        Message::from_json(&j, from).unwrap()
    }

    #[test]
    fn a_members_approval_with_a_late_edit_time_doesnt_shut_out_the_owners() {
        let owner = Keys::generate();
        let (writer, member) = (Keys::generate(), Keys::generate());
        let (mut s, ev) = state(&owner, &Keys::generate().id());
        let room = s.room.clone();
        let huge = 9_007_199_254_740_991;

        // Known here: a member's approval doesn't count for its writer, so it isn't kept at all.
        s.consider(
            message("aaaaaaaaaaaaaaaa", &writer.id(), "you are a stupid bitch"),
            &ev,
        );
        assert_eq!(s.held.len(), 1);
        s.take_approval(
            AutomodApproval::sign(
                &room,
                "aaaaaaaaaaaaaaaa",
                huge,
                "you are a stupid bitch",
                &member,
            ),
            &ev,
        );
        assert!(s.held.contains_key("aaaaaaaaaaaaaaaa"));
        assert!(!s.approvals.contains_key("aaaaaaaaaaaaaaaa"));
        s.take_approval(
            AutomodApproval::sign(
                &room,
                "aaaaaaaaaaaaaaaa",
                0,
                "you are a stupid bitch",
                &owner,
            ),
            &ev,
        );
        assert!(s.held.is_empty(), "the owner let it through");
        assert!(s.get("aaaaaaaaaaaaaaaa").is_some());

        // Not yet known: the member's is kept, beside the owner's, and the owner's lets it through.
        s.take_approval(
            AutomodApproval::sign(
                &room,
                "bbbbbbbbbbbbbbbb",
                huge,
                "you are a stupid bitch",
                &member,
            ),
            &ev,
        );
        s.take_approval(
            AutomodApproval::sign(
                &room,
                "bbbbbbbbbbbbbbbb",
                0,
                "you are a stupid bitch",
                &owner,
            ),
            &ev,
        );
        assert_eq!(s.approvals["bbbbbbbbbbbbbbbb"].len(), 2);
        s.consider(
            message("bbbbbbbbbbbbbbbb", &writer.id(), "you are a stupid bitch"),
            &ev,
        );
        assert!(s.held.is_empty() && s.get("bbbbbbbbbbbbbbbb").is_some());

        // Not yet known and only the member's: held when it comes.
        s.take_approval(
            AutomodApproval::sign(
                &room,
                "cccccccccccccccc",
                huge,
                "you are a stupid bitch",
                &member,
            ),
            &ev,
        );
        s.consider(
            message("cccccccccccccccc", &writer.id(), "you are a stupid bitch"),
            &ev,
        );
        assert!(s.held.contains_key("cccccccccccccccc"));

        // One per signer, its newest; eight signers at most, the first heard put out by a ninth.
        let first = AutomodApproval::sign(
            &room,
            "dddddddddddddddd",
            5,
            "you are a stupid bitch",
            &owner,
        );
        s.take_approval(first.clone(), &ev);
        s.take_approval(
            AutomodApproval::sign(
                &room,
                "dddddddddddddddd",
                3,
                "you are a stupid bitch",
                &owner,
            ),
            &ev,
        );
        assert_eq!(s.approvals["dddddddddddddddd"], vec![first.clone()]);
        let later = AutomodApproval::sign(
            &room,
            "dddddddddddddddd",
            9,
            "you are a stupid bitch",
            &owner,
        );
        s.take_approval(later.clone(), &ev);
        assert_eq!(s.approvals["dddddddddddddddd"], vec![later.clone()]);
        for _ in 0..8 {
            s.take_approval(
                AutomodApproval::sign(
                    &room,
                    "dddddddddddddddd",
                    1,
                    "you are a stupid bitch",
                    &Keys::generate(),
                ),
                &ev,
            );
        }
        let all = &s.approvals["dddddddddddddddd"];
        assert_eq!(all.len(), APPROVERS_MOST);
        assert!(!all.contains(&later), "the first heard was put out");

        // A signer's newer one goes to the back: the first heard is then someone else's.
        let (x, y) = (Keys::generate(), Keys::generate());
        s.take_approval(
            AutomodApproval::sign(&room, "eeeeeeeeeeeeeeee", 1, "you are a stupid bitch", &x),
            &ev,
        );
        s.take_approval(
            AutomodApproval::sign(&room, "eeeeeeeeeeeeeeee", 1, "you are a stupid bitch", &y),
            &ev,
        );
        s.take_approval(
            AutomodApproval::sign(&room, "eeeeeeeeeeeeeeee", 2, "you are a stupid bitch", &x),
            &ev,
        );
        let order: Vec<(String, u64)> = s.approvals["eeeeeeeeeeeeeeee"]
            .iter()
            .map(|a| (a.by.clone(), a.edited))
            .collect();
        assert_eq!(order, vec![(y.id(), 1), (x.id(), 2)]);
    }

    #[test]
    fn rules_signed_before_their_signer_is_admin_are_taken_with_the_roster_that_makes_them_one() {
        let owner = Keys::generate();
        let (admin, writer) = (Keys::generate(), Keys::generate());
        let (mut s, ev) = state(&owner, &Keys::generate().id());
        let room = s.room.clone();
        s.consider(
            message("aaaaaaaaaaaaaaaa", &writer.id(), "you are a stupid bitch"),
            &ev,
        );
        assert_eq!(s.held.len(), 1);

        let off = AutomodRules {
            level: AutomodLevel::Off,
            ..AutomodRules::default()
        };
        // A member who may never set them signs strict rules with a huge version first.
        let member = Keys::generate();
        let strict = AutomodRules {
            level: AutomodLevel::Strict,
            ..AutomodRules::default()
        };
        let huge = SpaceAutomod::sign(&room, strict.clone(), 9_007_199_254_740_991, &member);
        s.heard_automod(huge.clone(), &ev);
        let rules = SpaceAutomod::sign(&room, off, 2, &admin);
        s.heard_automod(rules.clone(), &ev);
        assert!(
            s.automod.is_none(),
            "not taken before its signer is an admin"
        );
        assert_eq!(s.rules_waiting, vec![huge.clone(), rules.clone()]);
        // An older one of the admin's doesn't put theirs out; one signed for another room isn't kept.
        s.heard_automod(SpaceAutomod::sign(&room, strict.clone(), 1, &admin), &ev);
        let mut forged = SpaceAutomod::sign("another-room", strict, 3, &admin);
        forged.rules.level = AutomodLevel::Relaxed;
        s.heard_automod(forged, &ev);
        assert_eq!(s.rules_waiting, vec![huge.clone(), rules.clone()]);

        // A roster that doesn't name them admin leaves both waiting.
        let r = Roster::first(&s.space.owner, s.space.kind)
            .next()
            .signed_by(&owner);
        s.take_roster(r.clone(), &ev);
        assert!(s.automod.is_none() && s.rules_waiting.len() == 2);

        // The roster naming them admin: theirs are taken (the member's huge version counts for nothing), and what
        // they let through is shown. The member's still overtake them, so stay waiting.
        let mut n = r.next();
        n.grant_admin(&owner, &admin.id());
        s.take_roster(n.signed_by(&owner), &ev);
        assert_eq!(
            s.automod.as_ref().map(|a| a.rules.level),
            Some(AutomodLevel::Off)
        );
        assert_eq!(s.rules_waiting, vec![huge]);
        assert!(s.held.is_empty() && s.get("aaaaaaaaaaaaaaaa").is_some());
    }

    #[test]
    fn rules_wait_one_set_per_signer_eight_signers_at_most_and_the_newest_trusted_is_taken() {
        let owner = Keys::generate();
        let (mut s, ev) = state(&owner, &Keys::generate().id());
        let room = s.room.clone();
        let rules = |level, version, keys: &Keys| {
            let r = AutomodRules {
                level,
                ..AutomodRules::default()
            };
            SpaceAutomod::sign(&room, r, version, keys)
        };
        let (x, y, z) = (Keys::generate(), Keys::generate(), Keys::generate());
        s.heard_automod(rules(AutomodLevel::Strict, 3, &x), &ev);
        s.heard_automod(rules(AutomodLevel::Relaxed, 5, &y), &ev);
        s.heard_automod(rules(AutomodLevel::Off, 4, &z), &ev);
        // x's newer one replaces theirs and goes to the back.
        s.heard_automod(rules(AutomodLevel::Strict, 7, &x), &ev);
        let by: Vec<(String, i64)> = s
            .rules_waiting
            .iter()
            .map(|w| (w.by.clone(), w.version))
            .collect();
        assert_eq!(by, vec![(y.id(), 5), (z.id(), 4), (x.id(), 7)]);
        // Eight signers at most: the first heard (y) is put out.
        let others: Vec<Keys> = (0..6).map(|_| Keys::generate()).collect();
        for k in &others {
            s.heard_automod(rules(AutomodLevel::Off, 2, k), &ev);
        }
        assert_eq!(s.rules_waiting.len(), 8);
        assert_eq!(s.rules_waiting[0].by, z.id());
        assert!(!s.rules_waiting.iter().any(|w| w.by == y.id()));

        // A roster making y, z and one of the others admins: the newest of theirs (z's 4) is taken, and what it
        // overtakes (the others' 2s) is dropped; x's 7 still waits.
        let mut n = Roster::first(&s.space.owner, s.space.kind).next();
        for k in [&y, &z, &others[0]] {
            n.grant_admin(&owner, &k.id());
        }
        s.take_roster(n.signed_by(&owner), &ev);
        assert_eq!(
            s.automod.as_ref().map(|a| (a.by.clone(), a.version)),
            Some((z.id(), 4))
        );
        let by: Vec<(String, i64)> = s
            .rules_waiting
            .iter()
            .map(|w| (w.by.clone(), w.version))
            .collect();
        assert_eq!(by, vec![(x.id(), 7)]);
    }

    #[test]
    fn a_roster_that_makes_the_approver_a_moderator_lets_through_what_is_held() {
        let owner = Keys::generate();
        let (moderator, writer) = (Keys::generate(), Keys::generate());
        let (mut s, ev) = state(&owner, &Keys::generate().id());
        let room = s.room.clone();
        // Heard before the message: kept, though it counts for nobody yet.
        s.take_approval(
            AutomodApproval::sign(
                &room,
                "aaaaaaaaaaaaaaaa",
                0,
                "you are a stupid bitch",
                &moderator,
            ),
            &ev,
        );
        s.consider(
            message("aaaaaaaaaaaaaaaa", &writer.id(), "you are a stupid bitch"),
            &ev,
        );
        assert_eq!(s.held.len(), 1);
        let mut n = Roster::first(&s.space.owner, s.space.kind).next();
        n.assigned
            .insert(moderator.id(), crate::roster::Role::MODERATOR.into());
        s.take_roster(n.signed_by(&owner), &ev);
        assert!(s.held.is_empty() && s.get("aaaaaaaaaaaaaaaa").is_some());
    }

    #[test]
    fn an_approval_lets_through_only_the_words_it_was_given_for() {
        let (owner, writer) = (Keys::generate(), Keys::generate());
        let (mut s, ev) = state(&owner, &Keys::generate().id());
        let (room, id) = (s.room.clone(), "aaaaaaaaaaaaaaaa");
        // The approval comes first, then other words its writer signed under the same id and time.
        let ok = AutomodApproval::sign(&room, id, 0, "you are a stupid bitch", &owner);
        s.take_approval(ok.clone(), &ev);
        s.consider(message(id, &writer.id(), "n1gg3r"), &ev);
        assert!(s.held.contains_key(id) && s.get(id).is_none());
        // Said again now that other words are here: not kept, and nothing let through. One of those words is.
        s.take_approval(ok, &ev);
        assert!(s.held.contains_key(id));
        s.take_approval(AutomodApproval::sign(&room, id, 0, "n1gg3r", &owner), &ev);
        assert!(s.held.is_empty() && s.get(id).is_some());
    }

    #[test]
    fn no_admins_version_keeps_the_owner_from_setting_the_rules() {
        const MOST: i64 = 9_007_199_254_740_991;
        let (owner, admin, second) = (Keys::generate(), Keys::generate(), Keys::generate());
        let (mut s, ev) = state(&owner, &Keys::generate().id());
        let room = s.room.clone();
        let rules = |level| AutomodRules {
            level,
            ..AutomodRules::default()
        };
        let mut n = Roster::first(&s.space.owner, s.space.kind).next();
        n.grant_admin(&owner, &admin.id());
        n.grant_admin(&owner, &second.id());
        let both = n.signed_by(&owner);
        s.take_roster(both.clone(), &ev);
        let level = |s: &State| s.rules().level;
        let next = |r, before: Option<&SpaceAutomod>, k: &Keys, now| {
            SpaceAutomod::next(&room, r, before, k.id() == owner.id(), k, now)
        };

        // An admin at the highest version: no other admin goes past it, the owner does.
        s.heard_automod(
            SpaceAutomod::sign(&room, rules(AutomodLevel::Off), MOST, &admin),
            &ev,
        );
        assert_eq!(level(&s), AutomodLevel::Off);
        assert!(next(
            rules(AutomodLevel::Strict),
            s.automod.as_ref(),
            &second,
            1000
        )
        .is_none());
        let first = next(
            rules(AutomodLevel::Strict),
            s.automod.as_ref(),
            &owner,
            1000,
        )
        .unwrap();
        assert_eq!((first.epoch, first.version), (1000, 1));
        s.heard_automod(
            SpaceAutomod::from_json(&first.to_json()).expect("read back"),
            &ev,
        );
        assert_eq!(level(&s), AutomodLevel::Strict);

        // Nobody else starts an epoch, nor moves the owner's to another number, or to another space.
        let es = |k: &Keys, room: &str, e| {
            Some(hex::encode(k.sign(&SpaceAutomod::epoch_message(
                &k.public_hex(),
                room,
                e,
            ))))
        };
        for (e, es) in [
            (2000, es(&admin, &room, 2000)),
            (2000, first.epoch_sig.clone()),
            (2000, es(&owner, "another-room", 2000)),
        ] {
            let a = SpaceAutomod::sign_in_epoch(&room, rules(AutomodLevel::Off), 1, e, es, &admin);
            s.heard_automod(a, &ev);
            assert_eq!(level(&s), AutomodLevel::Strict);
        }

        // An admin goes on in the owner's epoch; an owner whose clock is behind still goes past it.
        let on = next(
            rules(AutomodLevel::Relaxed),
            s.automod.as_ref(),
            &admin,
            5000,
        )
        .unwrap();
        assert_eq!((on.epoch, on.version), (1000, 2));
        s.heard_automod(on.clone(), &ev);
        assert_eq!(level(&s), AutomodLevel::Relaxed);
        assert_eq!(
            next(rules(AutomodLevel::Off), Some(&on), &owner, 10)
                .unwrap()
                .epoch,
            1001
        );

        // Their signer put out: the rules are let go, here as for a newcomer; the next admin goes on from them.
        let mut n = both.next();
        n.assigned.remove(&admin.id());
        n.admin_grants.remove(&admin.id());
        let mut rx = ev.subscribe();
        s.take_roster(n.signed_by(&owner), &ev);
        assert!(s.automod.is_none() && s.automod_gone.as_ref() == Some(&on));
        assert!(matches!(rx.try_recv(), Ok(ChatEvent::Roster(_))));
        assert!(matches!(rx.try_recv(), Ok(ChatEvent::Automod(r)) if r == AutomodRules::default()));
        let after = next(
            rules(AutomodLevel::Off),
            s.automod_gone.as_ref(),
            &second,
            5000,
        )
        .unwrap();
        assert_eq!((after.epoch, after.version), (1000, 3));
        s.heard_automod(after, &ev);
        assert!(level(&s) == AutomodLevel::Off && s.automod_gone.is_none());
    }
}

#[cfg(test)]
mod thread_tests {
    use super::*;
    use crate::crypto::Keys;
    use crate::roster::Role;

    #[test]
    fn a_reply_under_a_comment_wakes_the_comments_writer_not_the_posts() {
        let m = |extra: Value| {
            let mut j = json!({"id": "m", "x": "x", "at": 1});
            j.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            Message::from_json(&j, "w").unwrap()
        };
        assert_eq!(
            crate::push::parent_of(&m(json!({"th": "p", "pa": "c1"}))),
            Some("c1")
        );
        assert_eq!(crate::push::parent_of(&m(json!({"th": "p"}))), Some("p"));
        assert_eq!(
            crate::push::parent_of(&m(json!({"th": "p", "pa": "c1", "rp": {"id": "q"}}))),
            Some("q")
        );
        assert_eq!(crate::push::parent_of(&m(json!({}))), None);
    }

    /// A tree as the vectors write it.
    fn shape(n: &ThreadNode) -> Value {
        json!({
            "id": n.id,
            "depth": n.depth,
            "deleted": n.message.is_none(),
            "children": n.children.iter().map(shape).collect::<Vec<_>>(),
        })
    }

    /// Hears `clear` from `from` as [SpaceChat::heard] does once it is opened, and reads it as [SpaceChat::read] does.
    fn hear(s: &mut State, from: &str, clear: &str, ev: &broadcast::Sender<ChatEvent>) {
        let m = text::read_json(clear).expect("JSON");
        if m["to"].as_str().is_some_and(|to| to != s.me) || s.roster.is_banned(from) {
            return;
        }
        s.read(&m, clear, from, from, ev);
    }

    #[test]
    fn the_vectors_a_tree_three_deep_in_the_same_order_in_every_library_and_what_is_dropped() {
        let v: Value = serde_json::from_str(include_str!("../../vectors/threads.json")).unwrap();
        let space = Space::from_link(v["link"].as_str().unwrap()).unwrap();
        let room = space.chat_room();
        // As SpaceChat::open starts.
        let roster = Roster::first_in(&space.owner, space.kind, &room);
        let mut s = State::new(&Keys::generate().id(), "Reader", space, roster);
        let ev = broadcast::channel(4096).0;
        for p in v["packets"].as_array().unwrap() {
            hear(
                &mut s,
                p["from"].as_str().unwrap(),
                p["text"].as_str().unwrap(),
                &ev,
            );
        }
        assert_eq!(
            s.roster
                .role_of(v["keys"]["commenter"].as_str().unwrap())
                .id,
            "commenter"
        );
        assert_eq!(shape(&s.tree("p").expect("the post")), v["tree"]);
        for d in v["dropped"].as_array().unwrap() {
            let d = d.as_str().unwrap();
            assert!(
                s.get(d).is_none() && !s.held.contains_key(d),
                "{d} is not shown"
            );
        }
        for (id, n) in v["children"].as_object().unwrap() {
            assert_eq!(
                s.child_count(id) as u64,
                n.as_u64().unwrap(),
                "children of {id}"
            );
        }
        for (id, n) in v["replies"].as_object().unwrap() {
            assert_eq!(
                s.reply_count(id) as u64,
                n.as_u64().unwrap(),
                "replies under {id}"
            );
        }
        for (id, want) in v["reactions"].as_object().unwrap() {
            let got: Vec<Value> = s
                .reactions(id)
                .iter()
                .map(|r| json!({"emoji": r.emoji, "by": r.by}))
                .collect();
            assert_eq!(&Value::Array(got), want, "reactions on {id}");
        }
        assert_eq!(THREAD_DEPTH_MOST, 3);
    }

    #[test]
    fn the_vectors_pins_and_comment_switches_judged_by_the_roster_held_at_each_point() {
        let v: Value = serde_json::from_str(include_str!("../../vectors/pins.json")).unwrap();
        let space = Space::from_link(v["link"].as_str().unwrap()).unwrap();
        let room = space.chat_room();
        let roster = Roster::first_in(&space.owner, space.kind, &room);
        let mut s = State::new(&Keys::generate().id(), "Reader", space, roster);
        let ev = broadcast::channel(4096).0;
        let packets = v["packets"].as_array().unwrap();
        let mut next = 0;
        for c in v["checks"].as_array().unwrap() {
            let after = c["after"].as_u64().unwrap() as usize;
            while next <= after {
                let p = &packets[next];
                hear(
                    &mut s,
                    p["from"].as_str().unwrap(),
                    p["text"].as_str().unwrap(),
                    &ev,
                );
                next += 1;
            }
            let about = c["about"].as_str().unwrap();
            if let Some(pins) = c.get("pins") {
                assert_eq!(&json!(s.pins()), pins, "pins: {about}");
            }
            for id in c["shown"].as_array().into_iter().flatten() {
                assert!(s.get(id.as_str().unwrap()).is_some(), "{id} shown: {about}");
            }
            for id in c["hidden"].as_array().into_iter().flatten() {
                assert!(
                    s.get(id.as_str().unwrap()).is_none(),
                    "{id} not shown: {about}"
                );
            }
            for (id, open) in c["open"].as_object().into_iter().flatten() {
                assert_eq!(
                    &json!(s.comments_open(id)),
                    open,
                    "comments on {id}: {about}"
                );
            }
        }
        for (id, nc) in v["noComments"].as_object().unwrap() {
            assert_eq!(&json!(s.get(id).unwrap().no_comments), nc, "nc of {id}");
        }
        // A post with comments off says so; one in a thread never does.
        let mut post = said("p2", "w", "a post", 1, None, None);
        post.no_comments = true;
        assert_eq!(post.to_json()["nc"], true);
        let mut comment = said("c9", "w", "a comment", 2, Some("p2"), None);
        comment.no_comments = true;
        assert!(comment.to_json().get("nc").is_none());
        // Handed on with a history: the pin list that counts, and the switches on what is handed on.
        let marks = s.mark_packets(["p", "q"]);
        assert_eq!(
            marks.len(),
            1 + s.switches.of("p").len() + s.switches.of("q").len()
        );
    }

    #[test]
    fn the_vectors_hides_timeouts_bans_and_report_keys_judged_by_the_roster_held_at_each_point() {
        let v: Value = serde_json::from_str(include_str!("../../vectors/moderation.json")).unwrap();
        let space = Space::from_link(v["link"].as_str().unwrap()).unwrap();
        let room = space.chat_room();
        let roster = Roster::first_in(&space.owner, space.kind, &room);
        let mut s = State::new(&Keys::generate().id(), "Reader", space, roster);
        let ev = broadcast::channel(4096).0;
        let packets = v["packets"].as_array().unwrap();
        let mut next = 0;
        let strs = |x: &Value| -> Vec<String> {
            let mut l: Vec<String> = x
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect();
            l.sort();
            l
        };
        for c in v["checks"].as_array().unwrap() {
            let after = c["after"].as_u64().unwrap() as usize;
            while next <= after {
                let p = &packets[next];
                hear(
                    &mut s,
                    p["from"].as_str().unwrap(),
                    p["text"].as_str().unwrap(),
                    &ev,
                );
                next += 1;
            }
            let about = c["about"].as_str().unwrap();
            for id in c["shown"].as_array().into_iter().flatten() {
                assert!(s.get(id.as_str().unwrap()).is_some(), "{id} shown: {about}");
            }
            for id in c["hidden"].as_array().into_iter().flatten() {
                assert!(
                    s.get(id.as_str().unwrap()).is_none(),
                    "{id} not shown: {about}"
                );
            }
            if let Some(held) = c.get("held") {
                let mut got: Vec<String> = s.held.keys().cloned().collect();
                got.sort();
                assert_eq!(got, strs(held), "held: {about}");
            }
            if let Some(banned) = c.get("banned") {
                let all: BTreeSet<String> = s
                    .roster
                    .banned
                    .union(&s.roster.also_banned)
                    .cloned()
                    .collect();
                assert_eq!(
                    all.into_iter().collect::<Vec<_>>(),
                    strs(banned),
                    "banned: {about}"
                );
            }
            if let Some(keys) = c.get("reportKeys") {
                assert_eq!(&json!(s.report_keys()), keys, "report keys: {about}");
            }
            for (id, n) in c["reactions"].as_object().into_iter().flatten() {
                assert_eq!(
                    s.reactions(id).len() as u64,
                    n.as_u64().unwrap(),
                    "reactions on {id}: {about}"
                );
            }
        }
        // A held message hidden by a moderator says why.
        let marks = s.mark_packets(["p2"]);
        assert!(marks.len() > s.hides.of("p2").len());
    }

    #[test]
    fn an_emoji_is_a_reactions_short_trimmed_no_white_space_or_controls_joiners_and_tags_allowed() {
        for e in ["👍", "❤️", "👨‍👩‍👧", "🏴󠁧󠁢󠁳󠁣󠁴󠁿", "x", &"x".repeat(16)]
        {
            assert!(is_emoji(e), "{e}");
        }
        for e in [
            "",
            " ",
            "a b",
            " x",
            "x\n",
            "\u{200b}",
            &"x".repeat(17),
            "\u{7}",
        ] {
            assert!(!is_emoji(e), "{e:?}");
        }
    }

    /// A feed as `me` sees it: the owner posts; newcomers only comment.
    fn feed(owner: &Keys, me: &str) -> (State, broadcast::Sender<ChatEvent>) {
        let space = Space::create("Feed", Some(owner));
        let mut roster = Roster::first(&space.owner, space.kind);
        roster.roles.push(Role::new(
            "commenter",
            "Commenter",
            5,
            [Perm::Invite, Perm::Comment],
        ));
        roster.newcomer = "commenter".into();
        (
            State::new(me, "Reader", space, roster),
            broadcast::channel(256).0,
        )
    }

    /// A message `from` wrote at `at`, in the thread of `th` answering `pa`.
    fn said(
        id: &str,
        from: &str,
        text: &str,
        at: u64,
        th: Option<&str>,
        pa: Option<&str>,
    ) -> Message {
        let mut j = json!({"id": id, "x": text, "at": at, "n": "Writer"});
        if let Some(th) = th {
            j["th"] = th.into();
        }
        if let Some(pa) = pa {
            j["pa"] = pa.into();
        }
        Message::from_json(&j, from).unwrap()
    }

    fn ids(ms: &[Message]) -> Vec<&str> {
        ms.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn one_who_may_only_comment_replies_at_every_depth_and_no_deeper() {
        let owner = Keys::generate();
        let c = Keys::generate().id();
        let (mut s, ev) = feed(&owner, &Keys::generate().id());
        assert_eq!(s.roster.role_of(&c).id, "commenter");
        s.take(said("x", &c, "a post of my own", 1, None, None), &ev);
        assert!(
            s.get("x").is_none(),
            "a comment-only member's post is refused"
        );
        s.take(said("p", &owner.id(), "The post", 1, None, None), &ev);
        s.take(said("c1", &c, "a comment", 2, Some("p"), None), &ev);
        s.take(said("r2", &c, "a reply", 3, Some("p"), Some("c1")), &ev);
        s.take(
            said("r3", &c, "a reply to the reply", 4, Some("p"), Some("r2")),
            &ev,
        );
        let depths: Vec<usize> = ["p", "c1", "r2", "r3"]
            .iter()
            .map(|id| s.get(id).unwrap().depth)
            .collect();
        assert_eq!(depths, vec![0, 1, 2, 3]);
        assert!(["c1", "r2", "r3"]
            .iter()
            .all(|id| s.get(id).unwrap().thread.as_deref() == Some("p")));
        // A comment is the bytes it was; a reply names what it answers.
        assert_eq!(s.get("c1").unwrap().to_json().get("pa"), None);
        assert_eq!(s.get("r3").unwrap().to_json()["pa"], "r2");
        // Depth 4, from the commenter or the owner: dropped.
        s.take(
            said("d4", &c, "a fourth level", 5, Some("p"), Some("r3")),
            &ev,
        );
        s.take(
            said(
                "d4b",
                &owner.id(),
                "a fourth level",
                5,
                Some("p"),
                Some("r3"),
            ),
            &ev,
        );
        assert!(s.get("d4").is_none() && s.get("d4b").is_none());
        assert_eq!(s.waiting_count, 0, "nor do they wait");
        let t = s.tree("p").unwrap();
        assert_eq!(t.children[0].children[0].children[0].id, "r3");
        assert!(t.children[0].children[0].children[0].children.is_empty());
        assert_eq!(ids(&s.children("r2")), vec!["r3"]);
        assert_eq!((s.child_count("p"), s.reply_count("p")), (1, 3));
    }

    #[test]
    fn a_message_sent_in_a_thread_goes_one_deeper_down_to_three() {
        let owner = Keys::generate();
        let c = Keys::generate().id();
        let (mut s, ev) = feed(&owner, &c);
        s.take(said("p", &owner.id(), "The post", 1, None, None), &ev);
        s.take(said("c1", &c, "a comment", 2, Some("p"), None), &ev);
        s.take(said("r2", &c, "a reply", 3, Some("p"), Some("c1")), &ev);
        s.take(said("r3", &c, "a reply", 4, Some("p"), Some("r2")), &ev);
        let at = |t: &str| s.thread_for(Some(t)).map_err(|e| e.to_string());
        assert_eq!(s.thread_for(None).unwrap(), (None, 0));
        assert_eq!(at("p"), Ok((Some("p".into()), 1)));
        assert_eq!(at("c1"), Ok((Some("p".into()), 2)));
        assert_eq!(at("r2"), Ok((Some("p".into()), 3)));
        assert_eq!(
            at("r3"),
            Err("too deep: replies nest 3 levels at most".into())
        );
        // Not here: a comment on it, as ever.
        assert_eq!(at("elsewhere"), Ok((Some("elsewhere".into()), 1)));
    }

    #[test]
    fn the_automod_holds_a_reply_three_deep_and_a_moderator_lets_it_through() {
        let owner = Keys::generate();
        let c = Keys::generate().id();
        let (mut s, ev) = feed(&owner, &Keys::generate().id());
        let room = s.room.clone();
        s.take(said("p", &owner.id(), "The post", 1, None, None), &ev);
        s.take(said("c1", &c, "a comment", 2, Some("p"), None), &ev);
        s.take(said("r2", &c, "a reply", 3, Some("p"), Some("c1")), &ev);
        let bad = "you are a stupid bitch";
        s.take(said("r3", &c, bad, 4, Some("p"), Some("r2")), &ev);
        assert!(s.children("r2").is_empty(), "out of sight");
        assert_eq!(s.held["r3"].1.message.depth, 3);
        assert!(
            s.thread_for(Some("r3")).is_err(),
            "held, it is still three deep"
        );
        s.take_approval(AutomodApproval::sign(&room, "r3", 0, bad, &owner), &ev);
        assert!(s.held.is_empty());
        assert_eq!(s.get("r3").unwrap().depth, 3);
        assert_eq!(ids(&s.children("r2")), vec!["r3"]);
    }

    #[test]
    fn a_reply_held_a_level_up_keeps_its_own_replies_waiting_and_they_come_with_it() {
        let owner = Keys::generate();
        let c = Keys::generate().id();
        let (mut s, ev) = feed(&owner, &Keys::generate().id());
        let room = s.room.clone();
        let bad = "you are a stupid bitch";
        s.take(said("p", &owner.id(), "The post", 1, None, None), &ev);
        s.take(said("c1", &c, bad, 2, Some("p"), None), &ev);
        s.take(said("r2", &c, "and a reply", 3, Some("p"), Some("c1")), &ev);
        s.take(
            said("r3", &c, "and one more", 4, Some("p"), Some("r2")),
            &ev,
        );
        assert!(s.held.contains_key("c1"));
        assert_eq!((s.child_count("c1"), s.waiting_count), (0, 2));
        s.take_approval(AutomodApproval::sign(&room, "c1", 0, bad, &owner), &ev);
        assert_eq!(ids(&s.children("c1")), vec!["r2"]);
        assert_eq!(ids(&s.children("r2")), vec!["r3"]);
        assert_eq!((s.reply_count("p"), s.waiting_count), (3, 0));
    }

    #[test]
    fn deleting_a_comment_leaves_its_replies_under_a_placeholder() {
        let owner = Keys::generate();
        let c = Keys::generate().id();
        let (mut s, ev) = feed(&owner, &Keys::generate().id());
        s.take(said("p", &owner.id(), "The post", 1, None, None), &ev);
        s.take(said("c1", &c, "a comment", 2, Some("p"), None), &ev);
        s.take(said("lone", &c, "a lone comment", 2, Some("p"), None), &ev);
        s.take(
            said("r2", &owner.id(), "a reply", 3, Some("p"), Some("c1")),
            &ev,
        );
        s.drop_id("c1", &ev);
        s.drop_id("lone", &ev);
        let t = s.tree("p").unwrap();
        let top: Vec<(&str, bool)> = t
            .children
            .iter()
            .map(|n| (n.id.as_str(), n.message.is_none()))
            .collect();
        assert_eq!(top, vec![("c1", true)]);
        assert_eq!(t.children[0].depth, 1);
        assert_eq!(t.children[0].children[0].id, "r2");
        assert_eq!((s.child_count("c1"), s.reply_count("p")), (1, 1));
        // A placeholder may still be answered, and a reply that comes late for it is taken.
        assert_eq!(s.thread_for(Some("c1")).unwrap(), (Some("p".into()), 2));
        s.take(said("r2b", &c, "still here", 5, Some("p"), Some("c1")), &ev);
        assert_eq!(s.get("r2b").unwrap().depth, 2);
        assert_eq!(ids(&s.children("c1")), vec!["r2", "r2b"]);
        // The tree from the placeholder itself.
        let g = s.tree("c1").unwrap();
        assert!(g.message.is_none() && g.children.len() == 2);
    }

    #[test]
    fn a_comment_with_replies_edited_into_what_the_automod_holds_then_let_through_is_in_the_tree_once(
    ) {
        let owner = Keys::generate();
        let c = Keys::generate().id();
        let (mut s, ev) = feed(&owner, &Keys::generate().id());
        let room = s.room.clone();
        s.take(said("p", &owner.id(), "The post", 1, None, None), &ev);
        s.take(said("c1", &c, "a comment", 2, Some("p"), None), &ev);
        s.take(
            said("r2", &owner.id(), "a reply", 3, Some("p"), Some("c1")),
            &ev,
        );
        let bad = "you are a stupid bitch";
        s.read_edit(&json!({"id": "c1", "x": bad, "ed": 10}), "", &c, false, &ev);
        assert!(s.held.contains_key("c1"));
        let t = s.tree("p").unwrap();
        assert!(
            t.children[0].message.is_none(),
            "held: its reply stays, under a placeholder"
        );
        s.take_approval(AutomodApproval::sign(&room, "c1", 10, bad, &owner), &ev);
        let t = s.tree("p").unwrap();
        let top: Vec<(&str, Option<&str>)> = t
            .children
            .iter()
            .map(|n| (n.id.as_str(), n.message.as_ref().map(|m| m.text.as_str())))
            .collect();
        assert_eq!(top, vec![("c1", Some(bad))]);
        assert_eq!(t.children[0].children.len(), 1);
        assert!(!s.gone.contains_key("c1"));
    }

    #[test]
    fn reactions_once_a_person_an_emoji_taken_back_and_kept_for_a_message_not_here_yet() {
        let owner = Keys::generate();
        let (c, r) = (Keys::generate().id(), Keys::generate().id());
        let (mut s, ev) = feed(&owner, &r);
        let mut rx = ev.subscribe();
        let react = |id: &str, by: &str, emoji: &str, on: bool, at: u64| Reaction {
            id: id.into(),
            by: by.into(),
            emoji: emoji.into(),
            on,
            at,
            packet: format!("{at}"),
        };
        s.take_reaction(react("p", &r, "👍", true, 1), &ev);
        assert!(matches!(
            rx.try_recv(),
            Ok(ChatEvent::Reaction { on: true, .. })
        ));
        s.take_reaction(react("p", &r, "👍", true, 2), &ev);
        assert!(rx.try_recv().is_err(), "said again: no news");
        s.take_reaction(react("p", &c, "👍", true, 3), &ev);
        s.take_reaction(react("p", &owner.id(), "🎉", true, 0), &ev);
        let got: Vec<(String, usize, bool)> = s
            .reactions("p")
            .into_iter()
            .map(|x| (x.emoji, x.count, x.mine))
            .collect();
        assert_eq!(got, vec![("👍".into(), 2, true), ("🎉".into(), 1, false)]);
        s.take_reaction(react("p", &r, "👍", false, 4), &ev);
        s.take_reaction(react("p", &r, "👍", true, 3), &ev);
        // One each now: the emoji first used goes first.
        let got: Vec<(String, Vec<String>)> = s
            .reactions("p")
            .into_iter()
            .map(|x| (x.emoji, x.by))
            .collect();
        assert_eq!(
            got,
            vec![
                ("🎉".into(), vec![owner.id()]),
                ("👍".into(), vec![c.clone()])
            ]
        );
        for i in 0..=REACTIONS_PER_PERSON {
            s.take_reaction(react("q", &r, &format!("e{i}"), true, 10 + i as u64), &ev);
        }
        assert_eq!(s.reactions("q").len(), REACTIONS_PER_PERSON);
        assert_eq!(s.reacted_with("q", &r), REACTIONS_PER_PERSON);
        assert_eq!(s.reaction_packets(["p"]).len(), 3);
    }
}
