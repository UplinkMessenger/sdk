//! A space: 32 random bytes, its seed, and everything made from it (`lib/voice/voice.dart`, `VoiceChannel`). The
//! room's name on the hub, the token that lets one in and the key everything in it is sealed with are each derived
//! from the seed under a label of its own, so whoever holds a space's link holds all three and the relay holds none.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use crate::crypto::{self, Keys};
use crate::Error;

/// What a space is for. Its word on the wire is its name in lower case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SpaceKind {
    /// Chat and voice: talk any time, with a chat beside it.
    #[default]
    Voice,
    /// Texting: a chat, no voice.
    Text,
    /// Files: share files, with a chat beside them.
    Files,
    /// An open space: a call you walk around in.
    Open,
}

impl SpaceKind {
    /// Its word on the wire.
    pub fn wire(self) -> &'static str {
        match self {
            SpaceKind::Voice => "voice",
            SpaceKind::Text => "text",
            SpaceKind::Files => "files",
            SpaceKind::Open => "open",
        }
    }

    /// From its word; voice for anything else, as the app reads it.
    pub fn of(wire: &str) -> Self {
        match wire {
            "text" => SpaceKind::Text,
            "files" => SpaceKind::Files,
            "open" => SpaceKind::Open,
            _ => SpaceKind::Voice,
        }
    }
}

/// Where links are opened: Uplink's site.
pub const SITE: &str = "https://satellite.im";

/// A space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Space {
    /// 32 bytes as 64 lowercase hex digits: everything else comes from it.
    pub seed: String,
    /// What it is called.
    pub name: String,
    /// The public key (33 bytes as hex) of whoever made it: its owner, whose signed roster decides its roles. Empty
    /// for a space with no owner, where everyone is a member.
    pub owner: String,
    /// What it is for.
    pub kind: SpaceKind,
    /// The relay it lives on, where its link names one (`…@relay.example.com`); `None` for Uplink's own.
    pub relay: Option<String>,
    /// Whether only those on its signed member list may read it ([crate::members]): it has no link, people are let in
    /// by their public key, and what is said is sealed with keys that change when anyone is removed.
    pub members_only: bool,
    /// Where this space is a channel of a group ([Space::channel]); `None` for any other space.
    pub channel_of: Option<ChannelOf>,
}

/// What makes a channel's room: its group's chat room, the base of a members-only group's room, and its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelOf {
    pub group: String,
    pub base: Option<String>,
    pub id: String,
}

impl Space {
    /// Channel `id` of `group` (`PROTOCOL.md`, "Groups and channels"), called `name`: its seed is made from the
    /// group's, its room from the group's chat room, and its roster is the group's. A channel of a members-only group
    /// is members-only, with the group's list.
    pub fn channel(group: &Space, id: &str, name: &str) -> Result<Space, Error> {
        if !crate::groups::is_channel_id(id) {
            return Err(Error::Other(
                "not a channel id: 1 to 32 of a-z, 0-9, _ and -".into(),
            ));
        }
        if group.channel_of.is_some() {
            return Err(Error::Other("a channel has no channels".into()));
        }
        Ok(Space {
            seed: crate::groups::channel_seed(&group.seed, id),
            name: name.into(),
            owner: group.owner.clone(),
            kind: SpaceKind::Text,
            relay: group.relay.clone(),
            members_only: group.members_only,
            channel_of: Some(ChannelOf {
                group: group.chat_room(),
                base: group
                    .members_only
                    .then(|| crate::members::members_base(&group.seed)),
                id: id.into(),
            }),
        })
    }

    /// A new space called `name`, owned by `owner` where one is given (a platform's key, say: its owner decides who
    /// may write, moderate and ban).
    pub fn create(name: &str, owner: Option<&Keys>) -> Self {
        Space {
            seed: hex::encode(crypto::random_bytes(32)),
            name: name.to_string(),
            owner: owner.map(|k| k.public_hex()).unwrap_or_default(),
            kind: SpaceKind::Text,
            relay: None,
            members_only: false,
            channel_of: None,
        }
    }

    /// A new members-only texting space owned by `owner`: no link opens it; its owner (or an admin) lets people in by
    /// their public key ([crate::SpaceChat::add_members]).
    pub fn create_members_only(name: &str, owner: &Keys) -> Self {
        Space {
            members_only: true,
            ..Space::create(name, Some(owner))
        }
    }

    /// What an invite says of the space: `{s, n, o, kd, rl?, mo}`.
    pub fn to_invite_json(&self) -> serde_json::Value {
        let mut j = serde_json::Map::new();
        j.insert("s".into(), self.seed.clone().into());
        j.insert("n".into(), self.name.clone().into());
        j.insert("o".into(), self.owner.clone().into());
        j.insert("kd".into(), self.kind.wire().into());
        if let Some(r) = &self.relay {
            j.insert("rl".into(), r.clone().into());
        }
        j.insert("mo".into(), self.members_only.into());
        serde_json::Value::Object(j)
    }

    /// The space an invite says; `None` where it isn't one.
    pub fn from_invite_json(j: &serde_json::Value) -> Option<Self> {
        let s = |k: &str| j.get(k).and_then(serde_json::Value::as_str);
        let (seed, name, owner, kind) = (s("s")?, s("n")?, s("o")?, s("kd")?);
        if j.get("rl").is_some_and(|r| !r.is_string()) || !crate::text::is_hex(seed, 64) {
            return None;
        }
        let members_only = j.get("mo") == Some(&serde_json::Value::Bool(true));
        let owner_ok =
            crate::text::is_hex(owner, 66) && (owner.starts_with("02") || owner.starts_with("03"));
        if members_only && !owner_ok {
            return None;
        }
        Some(Space {
            seed: seed.into(),
            name: name.into(),
            owner: owner.into(),
            kind: SpaceKind::of(kind),
            relay: s("rl").map(str::to_string),
            members_only,
            channel_of: None,
        })
    }

    /// What a members-only room is made from, which the hub is told on joining it (`mo`); `None` in any other space.
    pub fn members_join(&self) -> Option<serde_json::Value> {
        if !self.members_only {
            return None;
        }
        Some(match &self.channel_of {
            Some(c) => {
                serde_json::json!({"base": c.base.clone().unwrap_or_default(), "owner": self.owner,
                "g": c.group, "c": c.id})
            }
            None => {
                serde_json::json!({"base": crate::members::members_base(&self.seed), "owner": self.owner})
            }
        })
    }

    /// The chat room the space's roster is bound to: a channel's group's, any other space's own.
    pub fn roster_room(&self) -> String {
        match &self.channel_of {
            Some(c) => c.group.clone(),
            None => self.chat_room(),
        }
    }

    /// The same space with another kind.
    pub fn with_kind(mut self, kind: SpaceKind) -> Self {
        self.kind = kind;
        self
    }

    /// The same space on another relay (its host, as a link names it).
    pub fn on_relay(mut self, host: &str) -> Self {
        self.relay = Some(host.to_lowercase());
        self
    }

    fn seed_bytes(&self) -> Vec<u8> {
        hex::decode(&self.seed).unwrap_or_default()
    }

    fn hex_of(&self, label: &str, first: Option<usize>) -> String {
        let d = crypto::derive(&self.seed_bytes(), label);
        hex::encode(&d[..first.unwrap_or(32)])
    }

    /// The call's room on the hub (16 bytes as hex).
    pub fn room(&self) -> String {
        self.hex_of("voice room", Some(16))
    }

    /// The call room's token (32 bytes as hex).
    pub fn token(&self) -> String {
        self.hex_of("voice token", None)
    }

    /// The key everything said in the space is sealed with (32 bytes).
    pub fn key(&self) -> [u8; 32] {
        crypto::derive(&self.seed_bytes(), "voice key")
    }

    /// The space's chat room: a room of its own beside the call's, which anyone looking at the space is in. In a
    /// members-only space it is bound to the owner ([crate::members::members_room]), so nobody else can open it first.
    pub fn chat_room(&self) -> String {
        if let Some(c) = &self.channel_of {
            return crate::groups::channel_room(&c.group, &c.id);
        }
        if self.members_only {
            return crate::members::members_room(
                &crate::members::members_base(&self.seed),
                &self.owner,
            );
        }
        self.hex_of("hangout room", Some(16))
    }

    /// The chat room's token.
    pub fn chat_token(&self) -> String {
        self.hex_of("hangout token", None)
    }

    /// The owner's name on the hub, where the space has an owner.
    pub fn owner_id(&self) -> Option<String> {
        if self.owner.is_empty() {
            return None;
        }
        hex::decode(&self.owner).ok().map(|k| crypto::id_of(&k))
    }

    /// A link anyone can open to join: in a browser at satellite.im/join, or in the app. The seed is after the `#`,
    /// which a browser never sends to a server. Empty for a members-only space: its owner lets people in by key.
    pub fn link(&self) -> String {
        // A channel has none of its own: share its group.
        if self.members_only || self.channel_of.is_some() {
            return String::new();
        }
        let mut out = format!(
            "{SITE}/join/#{}.{}",
            self.seed,
            URL_SAFE_NO_PAD.encode(self.name.as_bytes())
        );
        if !self.owner.is_empty() {
            out.push('.');
            out.push_str(&self.owner);
        }
        if self.kind != SpaceKind::Voice {
            out.push('.');
            out.push_str(self.kind.wire());
        }
        if let Some(r) = &self.relay {
            out.push('@');
            out.push_str(r);
        }
        out
    }

    /// The space a link is (or just the part after its `#`).
    pub fn from_link(link: &str) -> Result<Self, Error> {
        let (link, relay) = match (link.rfind('@'), link.find('#')) {
            (Some(at), hash) if hash.is_none_or(|h| at > h) => {
                (&link[..at], Some(link[at + 1..].to_lowercase()))
            }
            _ => (link, None),
        };
        let hash = link.find('#').map_or(link, |h| &link[h + 1..]);
        // As the app reads it (VoiceChannel.fromLink): seed, then name, owner and kind, each optional.
        static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re = PATTERN.get_or_init(|| {
            regex::Regex::new(r"^([0-9a-f]{64})(?:\.([A-Za-z0-9_-]*))?(?:\.(0[23][0-9a-f]{64}))?(?:\.(voice|text|files|open))?$").unwrap()
        });
        let m = re.captures(hash).ok_or(Error::BadLink)?;
        let name = m
            .get(2)
            .and_then(|b| URL_SAFE_NO_PAD.decode(b.as_str()).ok())
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Space".into());
        let space = Space {
            seed: m[1].to_string(),
            name,
            owner: m.get(3).map(|o| o.as_str().to_string()).unwrap_or_default(),
            kind: m
                .get(4)
                .map(|k| SpaceKind::of(k.as_str()))
                .unwrap_or_default(),
            relay,
            members_only: false,
            channel_of: None,
        };
        Ok(space)
    }

    /// The space's room on the relay where only its owner and the admins the owner named may post: the relay itself
    /// keeps everyone else from writing. Its name is bound to the owner's key, so nobody else can open it first.
    pub fn read_only_room(&self) -> Option<ReadOnlyRoom> {
        let owner = hex::decode(&self.owner).ok().filter(|o| o.len() == 33)?;
        let base = crypto::derive(&self.seed_bytes(), "read-only room");
        let base = &base[..16];
        let mut data = b"ghost-ro|".to_vec();
        data.extend_from_slice(base);
        data.extend_from_slice(&owner);
        Some(ReadOnlyRoom {
            room: hex::encode(&crypto::sha256(&data)[..16]),
            base: hex::encode(base),
            owner: self.owner.clone(),
            grants_version: 0,
            grants: Default::default(),
            grants_sig: None,
        })
    }
}

/// A read-only room ([Space::read_only_room]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadOnlyRoom {
    pub room: String,
    pub base: String,
    pub owner: String,
    pub grants_version: u64,
    /// Admin id → the owner's signature (128 hex) over `ghost-circle admin|<owner hex>|<id>`.
    pub grants: std::collections::BTreeMap<String, String>,
    pub grants_sig: Option<String>,
}

impl ReadOnlyRoom {
    /// Names `admin_id` an admin who may post, signed by `owner` (whose key must be this room's).
    pub fn grant(&mut self, owner: &Keys, admin_id: &str) -> Result<(), Error> {
        if owner.public_hex() != self.owner {
            return Err(Error::NotAllowed("only the owner names admins"));
        }
        let sig = owner.sign(format!("ghost-circle admin|{}|{}", self.owner, admin_id).as_bytes());
        self.grants.insert(admin_id.to_string(), hex::encode(sig));
        self.grants_version += 1;
        let g = serde_json::to_string(&self.grants).expect("a map of strings");
        let gs = owner.sign(
            format!(
                "ghost-circle grants|{}|{}|{}",
                self.owner, self.grants_version, g
            )
            .as_bytes(),
        );
        self.grants_sig = Some(hex::encode(gs));
        Ok(())
    }

    /// What a join says of it.
    pub fn join_json(&self) -> serde_json::Value {
        let mut v = serde_json::json!({"base": self.base, "owner": self.owner, "gv": self.grants_version, "g": self.grants});
        if let Some(s) = &self.grants_sig {
            v["gs"] = s.clone().into();
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_round_trip() {
        let k = Keys::generate();
        let s = Space::create("Global chat", Some(&k));
        let back = Space::from_link(&s.link()).unwrap();
        assert_eq!(back, s);
        let s2 = Space::create("x", None)
            .with_kind(SpaceKind::Voice)
            .on_relay("relay.example.com");
        assert_eq!(Space::from_link(&s2.link()).unwrap(), s2);
    }
}
