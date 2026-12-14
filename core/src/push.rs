//! Push notifications that say nothing (`PROTOCOL.md`, "Push"): a device registers its APNs or FCM token with the relay
//! for a space, and whoever writes there hands the relay a **hint** with the message: what kind it is (a leader's post,
//! a reply) and, sealed so only the space's members can open it, the message's id and who wrote it. Never its words.
//!
//! The relay learns who registered and that something was said; of a reply, only a **bucket** (one byte of a keyed
//! hash) of whoever is answered, and wakes every device in it that wants replies. Each opens the hint ([open_hint])
//! and shows it only where [hint_shows] says so.
//!
//! Every name here comes from one key ([PushKeys::of]): the space's key today. A space whose members' key turns when
//! someone is put out (members-only spaces) moves its pushes with it, and the removed device is left registered where
//! nobody hints any more.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Map, Value};

use crate::chat::{open_signed, sign_packet, Message};
use crate::crypto::{self, Keys};
use crate::hub::{Hub, HubEvent};
use crate::roster::{Perm, Roster};
use crate::text::{self, time_of, AHEAD_MOST_MS, NAME_MOST};
use crate::Error;
use tokio::sync::broadcast;

/// The packet kind a hint is signed as.
pub const HINT_KIND: &str = "push";
/// The most people a reply hint names, and buckets it carries.
pub const HINT_TO_MOST: usize = 8;
/// A sealed hint's text is padded with spaces to a multiple of this many bytes, so its size says little.
pub const HINT_PAD: usize = 256;
/// The longest device token taken.
pub const TOKEN_MOST: usize = 4096;

/// What a device wants to be woken for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PushKind {
    /// A post by a leader ([is_leader]): `lp` on the wire.
    LeaderPost,
    /// An answer to something this install wrote: `rm` on the wire.
    ReplyToMe,
}

impl PushKind {
    /// Its word on the wire.
    pub fn wire(self) -> &'static str {
        match self {
            PushKind::LeaderPost => "lp",
            PushKind::ReplyToMe => "rm",
        }
    }

    /// Its name in the libraries' APIs (`leaderPost`, `replyToMe`).
    pub fn name(self) -> &'static str {
        match self {
            PushKind::LeaderPost => "leaderPost",
            PushKind::ReplyToMe => "replyToMe",
        }
    }

    /// The kind a wire word is.
    pub fn from_wire(s: &str) -> Option<PushKind> {
        match s {
            "lp" => Some(PushKind::LeaderPost),
            "rm" => Some(PushKind::ReplyToMe),
            _ => None,
        }
    }

    /// The kind a name is (`leaderPost`, `replyToMe`).
    pub fn from_name(s: &str) -> Option<PushKind> {
        match s {
            "leaderPost" => Some(PushKind::LeaderPost),
            "replyToMe" => Some(PushKind::ReplyToMe),
            _ => None,
        }
    }
}

/// Everything a space's pushes are named and sealed with, made from one key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushKeys {
    /// What the relay knows the registrations and hints of this key by (16 bytes as hex).
    pub scope: String,
    /// What lets one register or hint in the scope (32 bytes as hex): the relay keeps its hash, as a room's token.
    pub token: String,
    /// What a hint is sealed with.
    pub hint_key: [u8; 32],
    /// What a reply's bucket is a keyed hash under.
    pub reply_key: [u8; 32],
}

impl PushKeys {
    /// The names made from `key` (a space's key, or the members' key where a space has one).
    pub fn of(key: &[u8]) -> PushKeys {
        PushKeys {
            scope: hex::encode(&crypto::derive(key, "push scope")[..16]),
            token: hex::encode(crypto::derive(key, "push token")),
            hint_key: crypto::derive(key, "push hint"),
            reply_key: crypto::derive(key, "push reply"),
        }
    }

    /// The keys as an app keeps them, to open hints where the chat isn't open (a background push handler):
    /// `{"v":1,"s":scope,"t":token,"h":hint key,"r":reply key}`, all lowercase hex, in that order. Read back with
    /// [PushKeys::from_json].
    ///
    /// It holds no message key: the hint key opens only hints, and the token only registers. Keep it in place of the
    /// space's key, which opens every message; it is still a secret, so keep it in the device's secure store
    /// (Keychain, Keystore). In a members-only space it changes when the members' key turns
    /// ([crate::ChatEvent::PushKeys]): keep the newest.
    pub fn to_json(&self) -> Value {
        json!({
            "v": 1,
            "s": self.scope,
            "t": self.token,
            "h": hex::encode(self.hint_key),
            "r": hex::encode(self.reply_key),
        })
    }

    /// The keys [PushKeys::to_json] kept; `None` where `j` isn't exactly that: `v` 1, `s` 32 lowercase hex digits,
    /// `t`, `h` and `r` 64 each, and nothing else.
    pub fn from_json(j: &Value) -> Option<PushKeys> {
        let o = j.as_object()?;
        if o.len() != 5 || o.get("v")?.as_u64()? != 1 {
            return None;
        }
        let hex_of = |k: &str, n: usize| {
            o.get(k)
                .and_then(Value::as_str)
                .filter(|s| text::is_hex(s, n))
                .map(String::from)
        };
        let key =
            |k: &str| -> Option<[u8; 32]> { hex::decode(hex_of(k, 64)?).ok()?.try_into().ok() };
        Some(PushKeys {
            scope: hex_of("s", 32)?,
            token: hex_of("t", 64)?,
            hint_key: key("h")?,
            reply_key: key("r")?,
        })
    }

    /// The bucket `id`'s replies are pushed to: the first byte of HMAC-SHA256 of the id under the reply key.
    pub fn bucket(&self, id: &str) -> u8 {
        crypto::hmac(&self.reply_key, id.as_bytes())[0]
    }

    /// The buckets of `ids`: sorted, each once, [HINT_TO_MOST] at most.
    pub fn buckets(&self, ids: &[String]) -> Vec<u8> {
        let mut b: Vec<u8> = ids.iter().map(|id| self.bucket(id)).collect();
        b.sort_unstable();
        b.dedup();
        b.truncate(HINT_TO_MOST);
        b
    }
}

/// What a hint says, sealed: the message it is of, and why a device might be woken for it. No words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    /// The message's id.
    pub id: String,
    /// Who signed it (the message's writer). Ignored when sealing: the signer's.
    pub from: String,
    /// The name its writer wrote under.
    pub name: String,
    /// When the message was written.
    pub at: u64,
    /// Why it may wake someone, in the order said, each once.
    pub kinds: Vec<PushKind>,
    /// Whoever it answers ([PushKind::ReplyToMe]): sorted, each once, [HINT_TO_MOST] at most.
    pub to: Vec<String>,
    /// The message it replies to.
    pub reply_to: Option<String>,
    /// The post whose thread it is in.
    pub thread: Option<String>,
}

/// An id of a message as a hint names it: 1 to 64 characters.
fn message_id(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    (!s.is_empty() && s.chars().count() <= 64).then(|| s.to_string())
}

impl Hint {
    /// Its fields as signed, in this order: `id`, `at`, `n`, `w`, `to`, then `rp` and `th` where there are.
    pub fn fields(&self) -> Map<String, Value> {
        let mut to = self.to.clone();
        to.sort();
        to.dedup();
        to.truncate(HINT_TO_MOST);
        let mut kinds: Vec<&str> = Vec::new();
        for k in &self.kinds {
            if !kinds.contains(&k.wire()) {
                kinds.push(k.wire());
            }
        }
        let mut f = Map::new();
        f.insert("id".into(), self.id.clone().into());
        f.insert("at".into(), self.at.into());
        f.insert("n".into(), text::cut(&self.name, NAME_MOST).into());
        f.insert("w".into(), json!(kinds));
        f.insert("to".into(), json!(to));
        if let Some(rp) = &self.reply_to {
            f.insert("rp".into(), rp.clone().into());
        }
        if let Some(th) = &self.thread {
            f.insert("th".into(), th.clone().into());
        }
        f
    }

    /// A hint from its signed fields and signer; `None` where it isn't one.
    fn from_fields(f: &Value, from: String) -> Option<Hint> {
        let id = message_id(&f["id"])?;
        let at = time_of(f.get("at"))?;
        let name = text::cut(f["n"].as_str()?, NAME_MOST);
        let mut kinds = Vec::new();
        for w in f["w"].as_array()? {
            if let Some(k) = w.as_str().and_then(PushKind::from_wire) {
                if !kinds.contains(&k) {
                    kinds.push(k);
                }
            }
        }
        let to_list = f["to"].as_array()?;
        if kinds.is_empty() || to_list.len() > HINT_TO_MOST {
            return None;
        }
        let mut to = Vec::new();
        for t in to_list {
            to.push(t.as_str().filter(|t| text::is_id(t))?.to_string());
        }
        Some(Hint {
            id,
            from,
            name,
            at,
            kinds,
            to,
            reply_to: message_id(&f["rp"]),
            thread: message_id(&f["th"]),
        })
    }
}

/// The text a hint is sealed as: its signed packet, then spaces to a multiple of [HINT_PAD] bytes.
pub fn hint_text(push: &PushKeys, signer: &Keys, hint: &Hint) -> String {
    let mut t = sign_packet(signer, &push.scope, HINT_KIND, hint.fields());
    let pad = (HINT_PAD - t.len() % HINT_PAD) % HINT_PAD;
    t.push_str(&" ".repeat(pad));
    t
}

/// `hint` signed by `signer` and sealed for the space's members: what goes to the relay as the frame's `h`.
pub fn seal_hint(push: &PushKeys, signer: &Keys, hint: &Hint) -> Vec<u8> {
    crypto::seal(&push.hint_key, hint_text(push, signer, hint).as_bytes()).expect("a 32-byte key")
}

/// [seal_hint] with a nonce of the caller's: for test vectors only.
pub fn seal_hint_with_nonce(push: &PushKeys, signer: &Keys, hint: &Hint, nonce: &[u8]) -> Vec<u8> {
    crypto::seal_with_nonce(
        &push.hint_key,
        nonce,
        hint_text(push, signer, hint).as_bytes(),
    )
    .expect("a 32-byte key and a 12-byte nonce")
}

/// What a sealed hint says, where it was sealed with these keys and signed by its writer; `None` otherwise.
pub fn open_hint(push: &PushKeys, sealed: &[u8]) -> Option<Hint> {
    let clear = crypto::open(&push.hint_key, sealed)?;
    let clear = std::str::from_utf8(&clear).ok()?;
    let (fields, writer) = open_signed(clear.trim_end_matches(' '), HINT_KIND, &push.scope)?;
    Hint::from_fields(&fields, writer)
}

/// [open_hint] of a push's `h`, as the relay hands it on (standard base64).
pub fn open_hint_b64(push: &PushKeys, h: &str) -> Option<Hint> {
    open_hint(push, &B64.decode(h).ok()?)
}

/// Whether `id` leads the space: its owner, or someone who may post and whose role outranks the one newcomers get. In a
/// feed that is whoever posts; in an open chat, its moderators and admins.
pub fn is_leader(roster: &Roster, id: &str) -> bool {
    if roster.is_owner(id) {
        return true;
    }
    // Nobody is ever named "": its role is the one newcomers get.
    roster.can(id, Perm::Chat) && roster.role_of(id).rank > roster.role_of("").rank
}

/// The message a message answers, whose writer a reply wakes: the one it replies to, else the comment or reply it is
/// under (`parent`), else the post whose thread it is in.
pub fn parent_of(m: &Message) -> Option<&str> {
    m.reply_to
        .as_deref()
        .or(m.parent.as_deref())
        .or(m.thread.as_deref())
}

/// Whether a device that is `me`, holds `roster` and wants `wants` shows `hint`, and as what: a reply to it first, then
/// a leader's post. Never its own, a banned writer's, or one dated more than 5 minutes after `now` (ms).
pub fn hint_shows(
    hint: &Hint,
    me: &str,
    roster: &Roster,
    wants: &[PushKind],
    now: u64,
) -> Option<PushKind> {
    if hint.from == me || roster.banned.contains(&hint.from) || hint.at > now + AHEAD_MOST_MS {
        return None;
    }
    if wants.contains(&PushKind::ReplyToMe)
        && hint.kinds.contains(&PushKind::ReplyToMe)
        && hint.to.iter().any(|t| t == me)
    {
        return Some(PushKind::ReplyToMe);
    }
    if wants.contains(&PushKind::LeaderPost)
        && hint.kinds.contains(&PushKind::LeaderPost)
        && hint.thread.is_none()
        && is_leader(roster, &hint.from)
    {
        return Some(PushKind::LeaderPost);
    }
    None
}

/// Where a device's pushes go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    /// Apple's push service.
    Apns,
    /// Firebase Cloud Messaging.
    Fcm,
}

impl Platform {
    pub fn wire(self) -> &'static str {
        match self {
            Platform::Apns => "apns",
            Platform::Fcm => "fcm",
        }
    }
}

/// A device's registration for a space's pushes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRegistration {
    pub platform: Platform,
    /// The token APNs or FCM gave the app.
    pub token: String,
    /// What it wants to be woken for.
    pub wants: Vec<PushKind>,
    /// APNs only: `sandbox` or `production` (the relay's default where none).
    pub env: Option<String>,
    /// APNs only: the app's bundle id, the push's topic.
    pub app: Option<String>,
    /// APNs only: `bg` (a background push, the default) or `nse` (an alert a notification service extension opens).
    pub ios: Option<String>,
}

/// Whether a device token can be one: 1 to [TOKEN_MOST] printable ASCII characters, no spaces.
pub fn token_ok(t: &str) -> bool {
    !t.is_empty() && t.len() <= TOKEN_MOST && t.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// The frame that registers this device, of the install `me`, for `push`'s scope: with `me`'s reply bucket where it
/// wants replies. [Error::Other] where the registration can't be one.
pub fn reg_frame(push: &PushKeys, reg: &PushRegistration, me: &str) -> Result<Value, Error> {
    if !token_ok(&reg.token) {
        return Err(Error::Other(format!(
            "a device token is 1 to {TOKEN_MOST} printable characters"
        )));
    }
    let mut wants: Vec<PushKind> = reg.wants.clone();
    wants.sort();
    wants.dedup();
    if wants.is_empty() {
        return Err(Error::Other("nothing to be woken for".into()));
    }
    let mut f = json!({
        "push": "reg",
        "s": push.scope,
        "st": push.token,
        "p": reg.platform.wire(),
        "tok": reg.token,
        "w": wants.iter().map(|k| k.wire()).collect::<Vec<_>>(),
    });
    if wants.contains(&PushKind::ReplyToMe) {
        f["rb"] = push.bucket(me).into();
    }
    for (k, v) in [("env", &reg.env), ("app", &reg.app), ("ios", &reg.ios)] {
        if let Some(v) = v {
            f[k] = v.clone().into();
        }
    }
    Ok(f)
}

/// The frame that unregisters this device: from one scope, or from every one where `scope` is `None` (signing out).
pub fn unreg_frame(scope: Option<&str>) -> Value {
    match scope {
        Some(s) => json!({"push": "unreg", "s": s}),
        None => json!({"push": "unreg"}),
    }
}

/// The frame that hands the relay a hint: its kinds and buckets in the clear, the rest sealed.
pub fn hint_frame(push: &PushKeys, hint: &Hint, sealed: &[u8]) -> Value {
    let mut kinds: Vec<&str> = Vec::new();
    for k in &hint.kinds {
        if !kinds.contains(&k.wire()) {
            kinds.push(k.wire());
        }
    }
    let mut f = json!({"push": "hint", "s": push.scope, "st": push.token, "w": kinds});
    if hint.kinds.contains(&PushKind::ReplyToMe) {
        f["rb"] = json!(push.buckets(&hint.to));
    }
    f["h"] = B64.encode(sealed).into();
    f
}

/// The hint for a message `me` just sent, where it may wake anyone: a leader's post, or a reply to `parent_writer` (the
/// writer of [parent_of], where that message is held here and isn't `me`'s).
pub fn hint_for(
    m: &Message,
    me: &str,
    roster: &Roster,
    parent_writer: Option<&str>,
) -> Option<Hint> {
    let mut kinds = Vec::new();
    if m.thread.is_none() && is_leader(roster, me) {
        kinds.push(PushKind::LeaderPost);
    }
    let to: Vec<String> = parent_writer
        .filter(|w| *w != me && text::is_id(w))
        .map(|w| vec![w.to_string()])
        .unwrap_or_default();
    if !to.is_empty() {
        kinds.push(PushKind::ReplyToMe);
    }
    if kinds.is_empty() {
        return None;
    }
    Some(Hint {
        id: m.id.clone(),
        from: me.to_string(),
        name: m.name.clone(),
        at: m.at,
        kinds,
        to,
        reply_to: m.reply_to.clone(),
        thread: m.thread.clone(),
    })
}

/// How long the relay has to answer a registration.
const ANSWER_IN: std::time::Duration = std::time::Duration::from_secs(10);

/// Says `frame` (a `reg` or `unreg`) and waits for the relay's answer: `{"push":"ok"}` or `{"push":"err"}` about it.
/// [Error::Refused] where the relay doesn't send pushes (its hello didn't say `push`) or refuses.
pub async fn ask(hub: &Hub, frame: Value) -> Result<(), Error> {
    if !hub.info().push {
        return Err(Error::Refused("this relay sends no pushes".into()));
    }
    let about = frame["push"].clone();
    let scope = frame.get("s").cloned();
    let mut rx = hub.events();
    hub.send_json(frame)?;
    tokio::time::timeout(ANSWER_IN, async {
        loop {
            match rx.recv().await {
                Ok(HubEvent::Text(v)) if v["about"] == about && v.get("s").cloned() == scope => {
                    if v["push"] == "ok" {
                        return Ok(());
                    }
                    if v["push"] == "err" {
                        return Err(Error::Refused(
                            v["err"].as_str().unwrap_or("push").to_string(),
                        ));
                    }
                }
                Ok(HubEvent::Closed { .. }) | Err(broadcast::error::RecvError::Closed) => {
                    return Err(Error::Closed)
                }
                _ => {}
            }
        }
    })
    .await
    .map_err(|_| Error::Timeout)?
}

/// Takes this device off every space's pushes: for signing out, before the hub is closed.
pub async fn unregister_all(hub: &Hub) -> Result<(), Error> {
    ask(hub, unreg_frame(None)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roster::Role;
    use crate::space::{Space, SpaceKind};

    fn vectors() -> Value {
        serde_json::from_str(include_str!("../../vectors/push.json")).unwrap()
    }

    fn keys(v: &Value) -> PushKeys {
        PushKeys::of(&hex::decode(v["key"].as_str().unwrap()).unwrap())
    }

    fn hint_of(v: &Value, from: &str) -> Hint {
        Hint {
            id: v["id"].as_str().unwrap().into(),
            from: from.into(),
            name: v["n"].as_str().unwrap().into(),
            at: v["at"].as_u64().unwrap(),
            kinds: v["kinds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| PushKind::from_name(k.as_str().unwrap()).unwrap())
                .collect(),
            to: v["to"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t.as_str().unwrap().to_string())
                .collect(),
            reply_to: v["rp"].as_str().map(String::from),
            thread: v["th"].as_str().map(String::from),
        }
    }

    fn hint_json(h: &Hint) -> Value {
        json!({
            "id": h.id, "from": h.from, "n": h.name, "at": h.at,
            "kinds": h.kinds.iter().map(|k| k.name()).collect::<Vec<_>>(),
            "to": h.to, "rp": h.reply_to, "th": h.thread,
        })
    }

    #[test]
    fn the_keys_and_buckets_are_the_vectors() {
        let v = vectors();
        let p = keys(&v);
        assert_eq!(p.scope, v["scope"]);
        assert_eq!(p.token, v["token"]);
        assert_eq!(hex::encode(p.hint_key), v["hint_key"]);
        assert_eq!(hex::encode(p.reply_key), v["reply_key"]);
        for b in v["buckets"].as_array().unwrap() {
            assert_eq!(p.bucket(b["id"].as_str().unwrap()) as u64, b["bucket"]);
        }
        let space = Space::from_link(v["space_link"].as_str().unwrap()).unwrap();
        assert_eq!(PushKeys::of(&space.key()), p);
    }

    #[test]
    fn hints_seal_byte_for_byte_and_open() {
        let v = vectors();
        let p = keys(&v);
        for c in v["sealed"].as_array().unwrap() {
            let signer = Keys::from_hex(c["signer"].as_str().unwrap()).unwrap();
            let h = hint_of(&c["hint"], &signer.id());
            let nonce = hex::decode(c["nonce"].as_str().unwrap()).unwrap();
            let sealed = seal_hint_with_nonce(&p, &signer, &h, &nonce);
            assert_eq!(B64.encode(&sealed), c["h"], "{}", c["about"]);
            assert_eq!(hint_frame(&p, &h, &sealed), c["frame"], "{}", c["about"]);
            assert_eq!(
                hint_json(&open_hint_b64(&p, c["h"].as_str().unwrap()).unwrap()),
                c["opened"]
            );
        }
    }

    #[test]
    fn kept_push_keys_are_the_vectors() {
        let v = vectors();
        let p = keys(&v);
        let k = &v["kept"];
        assert_eq!(p.to_json(), k["json"]);
        assert_eq!(serde_json::to_string(&p.to_json()).unwrap(), k["text"]);
        let back = PushKeys::from_json(&k["json"]).unwrap();
        assert_eq!(back, p);
        let text: Value = serde_json::from_str(k["text"].as_str().unwrap()).unwrap();
        assert_eq!(PushKeys::from_json(&text), Some(p));
        for c in k["refused"].as_array().unwrap() {
            assert_eq!(PushKeys::from_json(&c["json"]), None, "{}", c["about"]);
        }
    }

    #[test]
    fn what_opens_is_the_vectors() {
        let v = vectors();
        let p = keys(&v);
        for c in v["opens"].as_array().unwrap() {
            let got = open_hint_b64(&p, c["h"].as_str().unwrap()).map(|h| hint_json(&h));
            assert_eq!(got.unwrap_or(Value::Null), c["opened"], "{}", c["about"]);
        }
    }

    #[test]
    fn what_shows_is_the_vectors() {
        let v = vectors();
        let p = keys(&v);
        let now = v["now"].as_u64().unwrap();
        for c in v["shows"].as_array().unwrap() {
            let roster = Roster::from_json(&c["roster"]).unwrap();
            let h = open_hint_b64(&p, c["h"].as_str().unwrap()).unwrap();
            let wants: Vec<PushKind> = c["wants"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| PushKind::from_name(k.as_str().unwrap()).unwrap())
                .collect();
            let got = hint_shows(&h, c["me"].as_str().unwrap(), &roster, &wants, now);
            assert_eq!(
                got.map(|k| Value::from(k.name())).unwrap_or(Value::Null),
                c["shows"],
                "{}",
                c["about"]
            );
        }
    }

    #[test]
    fn frames_are_the_vectors() {
        let v = vectors();
        let p = keys(&v);
        for c in v["registrations"].as_array().unwrap() {
            let r = &c["reg"];
            let reg = PushRegistration {
                platform: if r["platform"] == "apns" {
                    Platform::Apns
                } else {
                    Platform::Fcm
                },
                token: r["token"].as_str().unwrap().into(),
                wants: r["wants"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|k| PushKind::from_name(k.as_str().unwrap()).unwrap())
                    .collect(),
                env: r["env"].as_str().map(String::from),
                app: r["app"].as_str().map(String::from),
                ios: r["ios"].as_str().map(String::from),
            };
            let got = reg_frame(&p, &reg, c["me"].as_str().unwrap()).ok();
            assert_eq!(got.unwrap_or(Value::Null), c["frame"], "{}", c["about"]);
        }
        assert_eq!(unreg_frame(Some(&p.scope)), v["unreg"]);
        assert_eq!(unreg_frame(None), v["unreg_all"]);
    }

    #[test]
    fn a_leader_is_who_outranks_newcomers_and_may_post() {
        let a = Keys::from_hex(&"11".repeat(32)).unwrap();
        let mut feed = Roster::first(&a.public_hex(), SpaceKind::Text).next();
        feed.roles.push(
            Role::from_json(
                &json!({"id": "commenter", "n": "Commenter", "p": ["comment"], "r": 5}),
            )
            .unwrap(),
        );
        feed.newcomer = "commenter".into();
        feed.assigned.insert("cd".repeat(16), "member".into());
        assert!(is_leader(&feed, &a.id()));
        assert!(is_leader(&feed, &"cd".repeat(16)));
        assert!(!is_leader(&feed, &"ef".repeat(16)));
        let open = Roster::first(&a.public_hex(), SpaceKind::Text);
        assert!(!is_leader(&open, &"ef".repeat(16)));
    }
}
