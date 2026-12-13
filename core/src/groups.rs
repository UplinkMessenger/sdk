//! Groups and channels, and group profiles (`PROTOCOL.md`, "Groups and channels" and "Group profiles"): a group is a
//! space whose chat room also holds a signed list of channels, each a room of its own sharing the group's roster and, in
//! a members-only group, its member list and keys. What a reader makes of each signed packet is here; the chat
//! ([crate::chat::SpaceChat]) says and hears them. As `js/src/groups.ts`.

use serde_json::{json, Map, Value};

use crate::chat::{is_emoji, open_signed};
use crate::crypto;
use crate::embed::link_of;
use crate::text::{cut, int_in, is_hex, time_of, TIME_MOST};
use crate::Error;

/// The most channels a group lists.
pub const CHANNELS_MOST: usize = 50;
/// The most characters of a channel's line about it.
pub const CHANNEL_ABOUT_MOST: usize = 200;
/// The most characters of a group profile's `ds` and `ab`.
pub const PROFILE_TEXT_MOST: usize = 1000;
/// The most links, topics and request keys a group profile holds, and the most characters of a topic.
pub const PROFILE_LINKS_MOST: usize = 8;
pub const PROFILE_TOPICS_MOST: usize = 16;
pub const PROFILE_TOPIC_MOST: usize = 32;
pub const PROFILE_REQUEST_KEYS_MOST: usize = 8;
const PLACE_MOST: i64 = 2_147_483_647;

/// A channel of a group, as its list says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    /// 1 to 32 of `a`–`z`, `0`–`9`, `_` and `-`: its room is made from it, so it never changes.
    pub id: String,
    /// Its name, 64 characters at most.
    pub name: String,
    /// What it is for: `chat` (anyone who may chat posts) or `posts` (only those who lead the group post); a kind a
    /// reader doesn't know is read as `posts`.
    pub kind: String,
    /// An emoji shown beside it.
    pub emoji: Option<String>,
    /// A line about it, 200 characters at most.
    pub about: Option<String>,
    /// Its place: channels are shown by place, then id.
    pub place: i64,
    /// Whether every post in it has comments off from the start.
    pub no_comments: bool,
}

impl Channel {
    /// A channel to list: `chat`, place 0, comments on.
    pub fn new(id: &str, name: &str) -> Channel {
        Channel {
            id: id.into(),
            name: name.into(),
            kind: "chat".into(),
            emoji: None,
            about: None,
            place: 0,
            no_comments: false,
        }
    }

    /// As the vectors write it.
    pub fn to_value(&self) -> Value {
        json!({"id": self.id, "name": self.name, "kind": self.kind, "emoji": self.emoji, "about": self.about,
            "place": self.place, "noComments": self.no_comments})
    }
}

/// Whether `s` is a channel id.
pub fn is_channel_id(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A channel's chat room: `sha256("ghost-channel|" ‖ group room ‖ id)`, its first 16 bytes, as hex.
pub fn channel_room(group_room: &str, id: &str) -> String {
    let mut b = b"ghost-channel|".to_vec();
    b.extend(hex::decode(group_room).unwrap_or_default());
    b.extend(id.as_bytes());
    hex::encode(&crypto::sha256(&b)[..16])
}

/// A channel's seed: `derive(group seed, "channel|<id>")`, as hex.
pub fn channel_seed(group_seed: &str, id: &str) -> String {
    hex::encode(crypto::derive(
        &hex::decode(group_seed).unwrap_or_default(),
        &format!("channel|{id}"),
    ))
}

/// A channel's key for an epoch of a members-only group: `derive(the group's key of that epoch, "channel|<id>")`.
pub fn channel_epoch_key(group_key: &[u8; 32], id: &str) -> [u8; 32] {
    crypto::derive(group_key, &format!("channel|{id}"))
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// A channel as an entry of a list says it; `None` where it isn't one.
pub fn channel_of(j: &Value) -> Option<Channel> {
    let id = j.get("id")?.as_str().filter(|s| is_channel_id(s))?;
    let name = cut(j.get("n")?.as_str()?, 64);
    let kind = j.get("k")?.as_str()?;
    if name.is_empty() || !(1..=16).contains(&chars(kind)) {
        return None;
    }
    let about = j
        .get("ds")
        .and_then(Value::as_str)
        .map(|s| cut(s, CHANNEL_ABOUT_MOST))
        .filter(|s| !s.is_empty());
    Some(Channel {
        id: id.into(),
        name,
        kind: kind.into(),
        emoji: j
            .get("e")
            .and_then(Value::as_str)
            .filter(|e| is_emoji(e))
            .map(str::to_string),
        about,
        place: int_in(j.get("o"), 0, PLACE_MOST).unwrap_or(0),
        no_comments: j.get("nc") == Some(&Value::Bool(true)),
    })
}

/// The channels a list's `ch` names, by place and then id: `None` where it is no list.
pub fn channels_of(ch: &Value) -> Option<Vec<Channel>> {
    let a = ch.as_array().filter(|a| a.len() <= CHANNELS_MOST)?;
    let mut out: Vec<Channel> = vec![];
    for j in a {
        if let Some(c) = channel_of(j) {
            if !out.iter().any(|x| x.id == c.id) {
                out.push(c);
            }
        }
    }
    out.sort_by(|a, b| a.place.cmp(&b.place).then_with(|| a.id.cmp(&b.id)));
    Some(out)
}

/// A channel as its list says it: `{id, n, k, e?, ds?, o?, nc?}`.
pub fn channel_json(c: &Channel) -> Value {
    let mut j = Map::new();
    j.insert("id".into(), c.id.clone().into());
    j.insert("n".into(), c.name.clone().into());
    j.insert("k".into(), c.kind.clone().into());
    if let Some(e) = &c.emoji {
        j.insert("e".into(), e.clone().into());
    }
    if let Some(a) = c.about.as_ref().filter(|a| !a.is_empty()) {
        j.insert("ds".into(), a.clone().into());
    }
    if c.place != 0 {
        j.insert("o".into(), c.place.into());
    }
    if c.no_comments {
        j.insert("nc".into(), true.into());
    }
    Value::Object(j)
}

/// Refuses a list of channels a reader would read otherwise.
pub fn check_channels(cs: &[Channel]) -> Result<(), Error> {
    let no = |s: String| Err(Error::Other(s));
    if cs.len() > CHANNELS_MOST {
        return no(format!("a group has {CHANNELS_MOST} channels at most"));
    }
    for (i, c) in cs.iter().enumerate() {
        if !is_channel_id(&c.id) {
            return no(format!(
                "not a channel id: 1 to 32 of a-z, 0-9, _ and -: {:?}",
                c.id
            ));
        }
        if cs[..i].iter().any(|x| x.id == c.id) {
            return no(format!("channel {} is listed twice", c.id));
        }
        if cut(&c.name, 64).is_empty() {
            return no(format!("channel {} has no name", c.id));
        }
        if !(1..=16).contains(&chars(&c.kind)) {
            return no(format!("channel {}: a kind is 1 to 16 characters", c.id));
        }
        if c.emoji.as_ref().is_some_and(|e| !is_emoji(e)) {
            return no(format!("channel {}: not an emoji", c.id));
        }
        if !(0..=PLACE_MOST).contains(&c.place) {
            return no(format!("channel {}: a place is 0 to {PLACE_MOST}", c.id));
        }
    }
    Ok(())
}

/// Whether (`v`, `at`, `packet`) replaces (`bv`, `b_at`, `b_packet`): a greater `v`, then a greater `at`, then the
/// packet whose text sorts last.
pub fn newer_signed(v: u64, at: u64, packet: &str, held: Option<(u64, u64, &str)>) -> bool {
    match held {
        None => true,
        Some((bv, b_at, bp)) => (v, at, packet) > (bv, b_at, bp),
    }
}

/// A group's list of channels, held.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupList {
    pub v: u64,
    pub at: u64,
    pub channels: Vec<Channel>,
    /// The signed packet, to hand on.
    pub packet: String,
}

/// `v` and `at` of a group packet's fields; `None` where either is not as the protocol says.
pub fn version_of(f: &Value) -> Option<(u64, u64)> {
    let v = int_in(f.get("v"), 1, TIME_MOST as i64)? as u64;
    Some((v, time_of(f.get("at"))?))
}

/// A link in a group profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileLink {
    /// What it is: `web`, `x`, `telegram`, `discord`, `youtube`… 1 to 16 characters.
    pub kind: String,
    pub url: String,
}

/// What is shown of a group to anyone ([crate::chat::SpaceChat::profile]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupProfile {
    pub name: Option<String>,
    /// What the group is.
    pub description: Option<String>,
    /// About who runs it.
    pub about: Option<String>,
    /// Its picture and banner: `https://` links.
    pub avatar: Option<String>,
    pub banner: Option<String>,
    pub links: Vec<ProfileLink>,
    /// What it is about: words or tags, as the app shows them.
    pub topics: Vec<String>,
    /// The keys (66 hex) a request to join goes to.
    pub request_keys: Vec<String>,
}

impl GroupProfile {
    /// As the vectors write it.
    pub fn to_value(&self) -> Value {
        json!({"name": self.name, "description": self.description, "about": self.about, "avatar": self.avatar,
            "banner": self.banner,
            "links": self.links.iter().map(|l| json!({"kind": l.kind, "url": l.url})).collect::<Vec<_>>(),
            "topics": self.topics, "requestKeys": self.request_keys})
    }
}

/// A group profile held: what it says, and the signed packet it came in.
#[derive(Clone, Debug, PartialEq)]
pub struct HeldProfile {
    pub v: u64,
    pub at: u64,
    pub profile: GroupProfile,
    pub packet: String,
}

fn is_public_key(k: &str) -> bool {
    is_hex(k, 66) && (k.starts_with("02") || k.starts_with("03"))
}

/// A profile as a `gprof` packet's fields say it: each field passed over where not as the protocol says.
pub fn profile_of(f: &Value) -> GroupProfile {
    let text = |k: &str, most: usize| {
        f.get(k)
            .and_then(Value::as_str)
            .map(|s| cut(s, most))
            .filter(|s| !s.is_empty())
    };
    let link = |k: &str| f.get(k).and_then(Value::as_str).and_then(link_of);
    let list = |k: &str| {
        f.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut links = vec![];
    for l in list("ln") {
        if links.len() >= PROFILE_LINKS_MOST {
            break;
        }
        let (Some(kind), Some(url)) = (
            l.get("k").and_then(Value::as_str),
            l.get("u").and_then(Value::as_str).and_then(link_of),
        ) else {
            continue;
        };
        let kind = kind.trim();
        if (1..=16).contains(&chars(kind)) {
            links.push(ProfileLink {
                kind: kind.into(),
                url,
            });
        }
    }
    let mut topics: Vec<String> = vec![];
    for t in list("tp") {
        if topics.len() >= PROFILE_TOPICS_MOST {
            break;
        }
        let c = t
            .as_str()
            .map(|s| cut(s, PROFILE_TOPIC_MOST))
            .unwrap_or_default();
        if !c.is_empty() && !topics.contains(&c) {
            topics.push(c);
        }
    }
    let mut request_keys: Vec<String> = vec![];
    for k in list("rq") {
        if request_keys.len() >= PROFILE_REQUEST_KEYS_MOST {
            break;
        }
        if let Some(k) = k.as_str().filter(|k| is_public_key(k)) {
            if !request_keys.iter().any(|x| x == k) {
                request_keys.push(k.into());
            }
        }
    }
    GroupProfile {
        name: text("n", 64),
        description: text("ds", PROFILE_TEXT_MOST),
        about: text("ab", PROFILE_TEXT_MOST),
        avatar: link("av"),
        banner: link("bn"),
        links,
        topics,
        request_keys,
    }
}

/// A profile's fields as said (without `v` and `at`): only what is set, as every reader will read it.
pub fn profile_json(p: &GroupProfile) -> Result<Map<String, Value>, Error> {
    let mut j = Map::new();
    let mut put = |k: &str, v: &Option<String>, most: usize| {
        if let Some(c) = v.as_ref().map(|s| cut(s, most)).filter(|s| !s.is_empty()) {
            j.insert(k.into(), c.into());
        }
    };
    put("n", &p.name, 64);
    put("ds", &p.description, PROFILE_TEXT_MOST);
    put("ab", &p.about, PROFILE_TEXT_MOST);
    for (k, v, what) in [("av", &p.avatar, "avatar"), ("bn", &p.banner, "banner")] {
        if let Some(v) = v {
            let u = link_of(v).ok_or_else(|| {
                Error::Other(format!(
                    "a profile's {what} is an https:// link, 1024 characters at most"
                ))
            })?;
            j.insert(k.into(), u.into());
        }
    }
    if !p.links.is_empty() {
        if p.links.len() > PROFILE_LINKS_MOST {
            return Err(Error::Other(format!(
                "a profile has {PROFILE_LINKS_MOST} links at most"
            )));
        }
        let mut ln = vec![];
        for l in &p.links {
            let kind = l.kind.trim();
            match link_of(&l.url) {
                Some(u) if (1..=16).contains(&chars(kind)) => ln.push(json!({"k": kind, "u": u})),
                _ => return Err(Error::Other(format!("not a profile link: {l:?}"))),
            }
        }
        j.insert("ln".into(), ln.into());
    }
    let mut tp: Vec<String> = vec![];
    for t in &p.topics {
        let c = cut(t, PROFILE_TOPIC_MOST);
        if !c.is_empty() && !tp.contains(&c) {
            tp.push(c);
        }
    }
    if tp.len() > PROFILE_TOPICS_MOST {
        return Err(Error::Other(format!(
            "a profile has {PROFILE_TOPICS_MOST} topics at most"
        )));
    }
    if !tp.is_empty() {
        j.insert("tp".into(), tp.into());
    }
    if !p.request_keys.is_empty() {
        if p.request_keys.len() > PROFILE_REQUEST_KEYS_MOST {
            return Err(Error::Other(format!(
                "a profile names {PROFILE_REQUEST_KEYS_MOST} request keys at most"
            )));
        }
        let mut rq: Vec<String> = vec![];
        for k in &p.request_keys {
            if !is_public_key(k) {
                return Err(Error::Other(format!("not a public key: {k}")));
            }
            if !rq.contains(k) {
                rq.push(k.clone());
            }
        }
        j.insert("rq".into(), rq.into());
    }
    Ok(j)
}

/// A group profile from its signed packet's text alone, as a directory or a page to join from hands it on: checked
/// against the group's chat room and its owner's key (66 hex). `None` where it isn't one, or isn't the owner's.
pub fn open_group_profile(packet: &str, group_room: &str, owner: &str) -> Option<HeldProfile> {
    let (f, _) = open_signed(packet, "gprof", group_room)?;
    if f.get("k").and_then(Value::as_str) != Some(owner) {
        return None;
    }
    let (v, at) = version_of(&f)?;
    Some(HeldProfile {
        v,
        at,
        profile: profile_of(&f),
        packet: packet.into(),
    })
}
