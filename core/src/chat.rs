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

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};
use tokio::sync::broadcast;

use crate::automod::{
    self, AutomodAction, AutomodApproval, AutomodRules, SpaceAutomod, Verdict, DEFAULT_RULES,
};
use crate::crypto;
use crate::embed::{self, Embed};
use crate::hub::{Hub, HubEvent};
use crate::refused::{Refusal, Refused};
use crate::roster::{Perm, Roster};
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
    /// The thread it is in: the id of the message the thread hangs from.
    pub thread: Option<String>,
    /// Its cards ([crate::embed]): what an app built on Uplink put in it.
    pub embeds: Vec<Embed>,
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
        let thread = j["th"]
            .as_str()
            .filter(|t| !t.is_empty() && t.chars().count() <= 64 && *t != id)
            .map(String::from);
        Some(Message {
            id: id.into(),
            from: from.into(),
            name: text::cut(j["n"].as_str().unwrap_or(""), NAME_MOST),
            text,
            at,
            edited: time_of(j.get("ed")),
            reply_to: j["rp"]["id"].as_str().map(String::from),
            thread,
            embeds,
            raw: j.clone(),
            signed: false,
            packet: None,
            edit_packet: None,
            automod: None,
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
    /// The automod held or blocked a message ([SpaceChat::held]); a moderator may let it through.
    Held { message: Message, verdict: Verdict },
    /// A moderator let a held message through: a [ChatEvent::Message] follows. For one's own, held as it went, the
    /// mark is gone ([Message::automod]) and nothing follows: it was shown here all along.
    Released { id: String, by: String },
    /// The space's automod rules changed.
    Automod(AutomodRules),
    /// A members-only space's member list changed ([SpaceChat::member_list]).
    Members(MemberList),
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
    /// Messages in a thread whose post isn't held yet, by that post's id.
    waiting: HashMap<String, Vec<Message>>,
    waiting_count: usize,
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
}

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
            answered: HashMap::new(),
            mo: None,
        }
    }

    fn add(&mut self, m: Message) -> bool {
        if self.by_id.contains_key(&m.id) {
            return false;
        }
        let key = (m.at, m.id.clone());
        self.by_id.insert(m.id.clone(), key.clone());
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
        if msg.from == self.me || self.exempt(&msg.from) {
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

    /// Takes `m`, heard or handed on, where the roster lets its writer write it and its thread's post is held (kept for
    /// later where the post isn't shown yet): shown, or held for review.
    fn take(&mut self, m: Message, ev: &broadcast::Sender<ChatEvent>) {
        if self.by_id.contains_key(&m.id)
            || self.held.contains_key(&m.id)
            || m.at > now_ms() + AHEAD_MOST_MS
        {
            return;
        }
        let Some(post) = &m.thread else {
            if self.roster.can(&m.from, Perm::Chat) {
                self.consider(m, ev);
            }
            return;
        };
        let held = self.held.get(post).map(|(_, h)| &h.message);
        let on_comment = self.get(post).or(held).map(|p| p.thread.is_some());
        match on_comment {
            // A thread hangs from a post, not from a comment.
            Some(true) => {}
            Some(false) if self.by_id.contains_key(post) => {
                if self.roster.can(&m.from, Perm::Comment) {
                    self.consider(m, ev);
                }
            }
            // Its post isn't here yet, or the automod holds it: the comment waits for it.
            _ => {
                if self.waiting_count < WAITING_MOST {
                    let lot = self.waiting.entry(post.clone()).or_default();
                    if lot.iter().all(|w| w.id != m.id) {
                        self.waiting_count += 1;
                        lot.push(m);
                    }
                }
            }
        }
    }

    fn unwait(&mut self, post: &str) -> Vec<Message> {
        let lot = self.waiting.remove(post).unwrap_or_default();
        self.waiting_count -= lot.len();
        lot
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

    /// Puts `m` in the timeline, and the comments that were waiting for it, each looked at in turn.
    fn show(&mut self, m: Message, ev: &broadcast::Sender<ChatEvent>) {
        if !self.add(m.clone()) {
            return;
        }
        let (id, is_post) = (m.id.clone(), m.thread.is_none());
        let _ = ev.send(ChatEvent::Message(m));
        if is_post {
            for c in self.unwait(&id) {
                // Another's may have come under its id while it waited.
                let here = self.by_id.contains_key(&c.id) || self.held.contains_key(&c.id);
                if !here && self.roster.can(&c.from, Perm::Comment) {
                    self.consider(c, ev);
                }
            }
        }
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
        self.roster = r.clone();
        let by = r.by.clone().unwrap_or_default();
        let _ = ev.send(ChatEvent::Roster(r));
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
            return;
        }
        if gone {
            let _ = ev.send(ChatEvent::Automod(self.rules().clone()));
        }
        if !self.held.is_empty() {
            self.look_again(&by, ev);
        }
    }

    /// Takes a message away, held or shown.
    fn drop_id(&mut self, id: &str, ev: &broadcast::Sender<ChatEvent>) {
        let gone = match self.held.remove(id) {
            Some((_, h)) => Some(h.message),
            None => self.by_id.remove(id).and_then(|k| self.messages.remove(&k)),
        };
        if let Some(m) = gone {
            let _ = ev.send(ChatEvent::Deleted {
                id: id.into(),
                from: m.from,
            });
        }
    }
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
        let room = space.chat_room();
        let first = if space.owner.is_empty() {
            Roster::first("", space.kind)
        } else {
            Roster::first_in(&space.owner, space.kind, &room)
        };
        let roster = match held {
            Some(r) if r.replaces(&first) && r.trusted_in(&space.owner, &room) => r,
            _ => first,
        };
        let mut state = State::new(hub.id(), name, space.clone(), roster);
        if space.members_only {
            let st = members
                .filter(|m| m.room == room && m.owner == space.owner)
                .unwrap_or_else(|| MembersState::new(&space.owner, &room));
            state.mo = Some(members_chat::ChatMembers::new(st));
        }
        let (events, _) = broadcast::channel(4096);
        let chat = SpaceChat {
            hub: hub.clone(),
            state: Arc::new(Mutex::new(state)),
            events,
        };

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

        if let Some(mo) = space.members_join() {
            let mut fields = Map::new();
            fields.insert("mo".into(), mo);
            let answer = hub.join_with(&room, &space.chat_token(), fields).await?;
            if let Some(m) = chat.state.lock().unwrap().mo.as_mut() {
                m.relay_checks = answer["mo"] == true;
            }
        } else {
            hub.join(&room, &space.chat_token(), None).await?;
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
    pub fn approve(&self, id: &str) -> Result<(), Error> {
        let keys = self.hub.keys().clone();
        let a = {
            let s = self.state.lock().unwrap();
            let Some((_, h)) = s.held.get(id) else {
                return Err(Error::Other("no such held message".into()));
            };
            let (edited, text) = (h.message.edited.unwrap_or(0), automod_text(&h.message));
            let a = AutomodApproval::sign(&s.room, id, edited, &text, &keys);
            if !a.counts_for(&h.message.from, &s.roster) {
                return Err(Error::NotAllowed("you can't let their messages through"));
            }
            a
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

    /// Writes `text` as a reply to `reply_to`, or in the thread hanging from `thread`.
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
        let (me, name, may, comments, exempt, rules) = {
            let s = self.state.lock().unwrap();
            if let Some(post) = thread.and_then(|t| s.get(t)) {
                if post.thread.is_some() {
                    return Err(Error::Other(
                        "a thread hangs from a post, not from a comment".into(),
                    ));
                }
            }
            (
                s.me.clone(),
                s.name.clone(),
                s.roster.can(&s.me, Perm::to_write(thread.is_some())),
                s.roster.can(&s.me, Perm::Comment),
                s.exempt(&s.me),
                s.rules().clone(),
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
                embeds: embeds.clone(),
                raw: Value::Null,
                signed: true,
                packet: None,
                edit_packet: None,
                automod: None,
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
            at: now_ms(),
            edited: None,
            reply_to: reply_to.map(String::from),
            thread: thread.map(String::from),
            embeds,
            raw: Value::Null,
            signed: true,
            packet: None,
            edit_packet: None,
            automod: None,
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
        self.state.lock().unwrap().take(m.clone(), &self.events);
        Ok(m)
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
        {
            let s = self.state.lock().unwrap();
            if let Some(m) = s
                .get(id)
                .or_else(|| s.held.get(id).map(|(_, h)| &h.message))
            {
                let r = &s.roster;
                if !(m.from == s.me
                    || r.is_owner(&s.me)
                    || (r.can(&s.me, Perm::ManageMessages) && r.outranks(&s.me, &m.from)))
                {
                    return Err(Error::NotAllowed("you can't delete that message"));
                }
            }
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
                s.room.clone(),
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

    /// Bans `id` for good and puts them out now. An admin is one no longer, also once the ban is lifted.
    pub fn ban(&self, id: &str) -> Result<(), Error> {
        {
            let s = self.state.lock().unwrap();
            if !s.roster.can(&s.me, Perm::Ban) || !s.roster.outranks(&s.me, id) {
                return Err(Error::NotAllowed("you can't ban them"));
            }
        }
        let id2 = id.to_string();
        self.update_roster(move |r| {
            r.drop_admin(&id2);
            r.banned.insert(id2);
        })?;
        self.say_signed("kick", json!({"to": id}), false, None)?;
        // In a members-only space a ban takes their keys away too, where this install may change the list.
        if self.may_remove(id) {
            self.remove_member(id)?;
        }
        Ok(())
    }

    /// Lets `id` back in, as an admin only where the owner lifts a ban that left them one.
    pub fn unban(&self, id: &str) -> Result<(), Error> {
        let (id2, me) = (id.to_string(), self.hub.keys().id());
        self.update_roster(move |r| {
            r.banned.remove(&id2);
            if !r.is_owner(&me) {
                r.drop_admin(&id2);
            }
        })
        .map(|_| ())
    }

    /// Mutes `id` in the space's calls, for everyone (`on` false lifts it). Written in the roster, so only the owner
    /// and admins can.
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
        let r = self.roster();
        if r.sig.is_none() {
            return Ok(());
        }
        self.say(json!({"t": "roster", "r": r.to_json()}), true, None)
    }

    /// Gives `id` a role (`moderator`, `member`, or one of the space's own). Admin is [SpaceChat::grant_admin].
    pub fn set_role(&self, id: &str, role: &str) -> Result<(), Error> {
        if role == crate::roster::Role::ADMIN {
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

    /// Puts `id` out now; they can come back.
    pub fn remove(&self, id: &str) -> Result<(), Error> {
        {
            let s = self.state.lock().unwrap();
            if !s.roster.can(&s.me, Perm::RemoveMembers) || !s.roster.outranks(&s.me, id) {
                return Err(Error::NotAllowed("you can't remove them"));
            }
        }
        self.say_signed("kick", json!({"to": id}), false, None)
            .map(|_| ())
    }

    /// Leaves the chat's room.
    pub fn close(&self) {
        let _ = self.hub.leave(&self.room());
    }

    fn drop_message(&self, id: &str) {
        self.state.lock().unwrap().drop_id(id, &self.events);
    }

    fn take_roster(&self, r: Roster) {
        self.state.lock().unwrap().take_roster(r, &self.events);
    }

    /// Whether this install answers `asker`'s catching up: the lowest name of those here besides them.
    fn answers(&self, asker: &str) -> bool {
        let s = self.state.lock().unwrap();
        let lowest = s.present.keys().filter(|id| *id != asker).min();
        lowest.is_none_or(|l| s.me.as_str() <= l.as_str())
    }

    fn heard(&self, from: &str, payload: &[u8]) {
        let (me, room, members_only, epoch, clear, stalled) = {
            let mut s = self.state.lock().unwrap();
            let key = s.space.key();
            let (me, room) = (s.me.clone(), s.room.clone());
            match s.mo.as_mut() {
                Some(mo) => {
                    let (e, clear, stalled) = mo.open(&key, from, payload);
                    (me, room, true, e, clear, stalled)
                }
                None => (me, room, false, -1, crypto::open(&key, payload), false),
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
        if self.roster().banned.contains(from) {
            return;
        }
        self.read(&m, &clear, from, &me, &room, from);
    }

    /// Reads one packet (`m`, whose text is `clear`) that `from` sent: where it is signed, its writer is who signed it
    /// and its fields are the signed ones; where not, its writer is `from` (or, in a history, who it names).
    fn read(&self, m: &Value, clear: &str, from: &str, me: &str, room: &str, sender: &str) {
        let kind = m["t"].as_str().unwrap_or("");
        let (fields, writer, signed) = if m.get("sg").is_some() {
            match open_signed(clear, kind, room) {
                Some((f, id)) => (f, id, true),
                None => return,
            }
        } else {
            (m.clone(), from.to_string(), false)
        };
        let m = &fields;
        let roster = self.roster();
        // Banned, whoever hands on what they signed.
        if signed && roster.banned.contains(&writer) {
            return;
        }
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
            "msg" => {
                if let Some(mut msg) = Message::from_json(m, &writer) {
                    msg.signed = signed;
                    msg.packet = signed.then(|| clear.to_string());
                    self.state.lock().unwrap().take(msg, &self.events);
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
                            self.read(&inner, p, from, me, room, sender);
                        }
                        continue;
                    }
                    // Unsigned: only the answerer's own, as if they said it now. Whoever else it names (the owner)
                    // would be theirs to make up, an admin's too.
                    if j["f"] != sender {
                        continue;
                    }
                    if let Some(msg) = Message::from_json(j, sender) {
                        self.state.lock().unwrap().take(msg, &self.events);
                    }
                }
            }
            "edit" => {
                let (Some(id), Some(x), Some(at)) =
                    (m["id"].as_str(), m["x"].as_str(), time_of(m.get("ed")))
                else {
                    return;
                };
                if at > now_ms() + AHEAD_MOST_MS {
                    return;
                }
                let text = text::cut(x, WORDS_MOST);
                let mut s = self.state.lock().unwrap();
                // Only a later edit by its writer, of words, and only a signed one of a signed message.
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
                if let Some((_, h)) = s.held.get_mut(id) {
                    if !change(&mut h.message) {
                        return;
                    }
                    // Held, and changed: let through where it is fine now.
                    let msg = h.message.clone();
                    match s.verdict(&msg) {
                        None => s.release(id, &writer, &self.events),
                        Some(v) => {
                            let h = &mut s.held.get_mut(id).unwrap().1;
                            h.message.automod = Some(v.clone());
                            h.verdict = v;
                        }
                    }
                    return;
                }
                let Some(k) = s.by_id.get(id).cloned() else {
                    return;
                };
                let msg = s.messages.get_mut(&k).unwrap();
                if !change(msg) {
                    return;
                }
                let mut msg = msg.clone();
                if let Some(v) = s.verdict(&msg) {
                    // Changed into what the automod holds: taken out of sight until a moderator lets it through.
                    s.drop_id(id, &self.events);
                    msg.automod = Some(v.clone());
                    s.hold(msg.clone(), v.clone());
                    let _ = self.events.send(ChatEvent::Held {
                        message: msg,
                        verdict: v,
                    });
                } else {
                    let _ = self.events.send(ChatEvent::Edited {
                        id: id.into(),
                        from: msg.from,
                        text,
                    });
                }
            }
            "del" => {
                let Some(id) = m["id"].as_str() else { return };
                let mut s = self.state.lock().unwrap();
                let held = s.held.get(id).map(|(_, h)| &h.message);
                let Some(msg) = s.get(id).or(held) else {
                    return;
                };
                if may_delete(&roster, &writer, signed, msg) {
                    s.drop_id(id, &self.events);
                } else if writer != msg.from && !above(&roster, &writer, &msg.from) {
                    // Perhaps a moderator's, heard before the roster that says so.
                    let f = Refusal {
                        by: writer,
                        id: id.into(),
                        signed,
                    };
                    s.refused.add(sender, f);
                }
            }
            "roster" => {
                let owner = self.state.lock().unwrap().space.owner.clone();
                if let Some(r) = Roster::from_json(&m["r"]) {
                    if r.replaces(&roster) && r.trusted_in(&owner, room) {
                        self.take_roster(r);
                    }
                }
            }
            // Only from whoever signed it, as the hub says: nobody hands a kick on, so one that comes from anyone else is
            // an old one said again.
            "kick" if m["to"] == me && writer == sender => {
                if roster.can(&writer, Perm::RemoveMembers) && roster.outranks(&writer, me) {
                    let _ = self.events.send(ChatEvent::Removed {
                        banned: roster.banned.contains(me),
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
                    let (missed, approvals): (Vec<Value>, Vec<Value>) = {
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
                        (missed.iter().flat_map(|x| x.stored()).collect(), approvals)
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
            "automod" => {
                if let Some(a) = SpaceAutomod::from_json(&m["a"]) {
                    self.state.lock().unwrap().heard_automod(a, &self.events);
                }
            }
            "amok" => {
                let room = self.room();
                if let Some(a) = AutomodApproval::from_json(&m["a"]) {
                    if a.by == writer && a.signed_in(&room) {
                        self.state.lock().unwrap().take_approval(a, &self.events);
                    }
                }
            }
            "amoks" => {
                // Approvals handed on with a history: each signed by its moderator, whoever passes it.
                let room = self.room();
                for j in m["a"].as_array().into_iter().flatten().take(ANSWER_MOST) {
                    if let Some(a) = AutomodApproval::from_json(j) {
                        if a.signed_in(&room) {
                            self.state.lock().unwrap().take_approval(a, &self.events);
                        }
                    }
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
        || (!r.banned.contains(id)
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
