//! A space's roles, signed by its owner or an admin (`lib/voice/roles.dart`): who may write, moderate, remove and
//! ban. Every device enforces what the roster says of what it hears, since the relay checks none of it; a roster is
//! believed only where its signature checks out and its signer may manage the space.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use crate::crypto::{self, Keys};
use crate::space::SpaceKind;
use crate::text::{int_in, is_hex, is_id, is_index, same_everywhere, VERSION_MOST};

/// What a role lets someone do. The order is the app's, and is the order a role's list is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Perm {
    Speak,
    Video,
    Chat,
    Invite,
    MuteOthers,
    RemoveMembers,
    Ban,
    ManageMessages,
    UploadFiles,
    ManageFiles,
    /// Writes under a post, in its thread, without starting one: a feed where leaders post and everyone comments.
    /// Send messages ([Perm::Chat]) covers it, so a role with Chat need not name it; new permissions go at the end.
    Comment,
}

impl Perm {
    pub const ALL: [Perm; 11] = [
        Perm::Speak,
        Perm::Video,
        Perm::Chat,
        Perm::Invite,
        Perm::MuteOthers,
        Perm::RemoveMembers,
        Perm::Ban,
        Perm::ManageMessages,
        Perm::UploadFiles,
        Perm::ManageFiles,
        Perm::Comment,
    ];

    /// Its word on the wire.
    pub fn wire(self) -> &'static str {
        match self {
            Perm::Speak => "speak",
            Perm::Video => "video",
            Perm::Chat => "chat",
            Perm::Invite => "invite",
            Perm::MuteOthers => "muteOthers",
            Perm::RemoveMembers => "removeMembers",
            Perm::Ban => "ban",
            Perm::ManageMessages => "manageMessages",
            Perm::UploadFiles => "uploadFiles",
            Perm::ManageFiles => "manageFiles",
            Perm::Comment => "comment",
        }
    }

    pub fn named(s: &str) -> Option<Perm> {
        Perm::ALL.into_iter().find(|p| p.wire() == s)
    }

    /// The permissions a space of `kind` has.
    pub fn of(kind: SpaceKind) -> BTreeSet<Perm> {
        Perm::ALL
            .into_iter()
            .filter(|p| {
                kind == SpaceKind::Files || !matches!(p, Perm::UploadFiles | Perm::ManageFiles)
            })
            .collect()
    }

    /// What writing `thread`'s way takes: Comment in a thread, Send messages anywhere else.
    pub fn to_write(in_thread: bool) -> Perm {
        if in_thread {
            Perm::Comment
        } else {
            Perm::Chat
        }
    }
}

/// A role.
#[derive(Clone, Debug, PartialEq)]
pub struct Role {
    pub id: String,
    pub name: String,
    pub perms: BTreeSet<Perm>,
    /// Permissions from a newer build, kept as they came.
    pub extra: Vec<String>,
    /// Higher outranks lower.
    pub rank: i64,
    /// `#rrggbb`.
    pub color: Option<String>,
    /// Anything else a newer build wrote, kept so its signature still checks out.
    pub rest: Map<String, Value>,
}

impl Role {
    pub const ADMIN: &'static str = "admin";
    pub const MODERATOR: &'static str = "moderator";
    pub const MEMBER: &'static str = "member";

    /// A role of the space's own: `Role::new("commenter", "Commenter", 5, [Perm::Invite, Perm::Comment])`.
    pub fn new(id: &str, name: &str, rank: i64, perms: impl IntoIterator<Item = Perm>) -> Role {
        Role {
            id: id.into(),
            name: name.into(),
            perms: perms.into_iter().collect(),
            extra: vec![],
            rank,
            color: None,
            rest: Map::new(),
        }
    }

    /// Admin, Moderator and Member, as a new space has them.
    pub fn defaults_for(kind: SpaceKind) -> Vec<Role> {
        let files = kind == SpaceKind::Files;
        use Perm::*;
        let mut moderator = vec![
            Speak,
            Video,
            Chat,
            Invite,
            MuteOthers,
            RemoveMembers,
            ManageMessages,
        ];
        let mut member = vec![Speak, Video, Chat, Invite];
        if files {
            moderator.extend([UploadFiles, ManageFiles]);
            member.push(UploadFiles);
        }
        // Send messages covers Comment, so the admins' role doesn't name it: a new space's roster reads as it did.
        let admin = Perm::of(kind).into_iter().filter(|p| *p != Comment);
        vec![
            Role::new(Role::ADMIN, "Admin", 30, admin),
            Role::new(Role::MODERATOR, "Moderator", 20, moderator),
            Role::new(Role::MEMBER, "Member", 10, member),
        ]
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        for (k, v) in &self.rest {
            if !v.is_null() {
                m.insert(k.clone(), v.clone());
            }
        }
        m.insert("id".into(), self.id.clone().into());
        m.insert("n".into(), self.name.clone().into());
        let mut p: Vec<Value> = Perm::ALL
            .into_iter()
            .filter(|x| self.perms.contains(x))
            .map(|x| x.wire().into())
            .collect();
        p.extend(self.extra.iter().map(|x| Value::from(x.clone())));
        m.insert("p".into(), p.into());
        m.insert("r".into(), self.rank.into());
        if let Some(c) = &self.color {
            m.insert("c".into(), c.clone().into());
        }
        Value::Object(m)
    }

    pub fn from_json(j: &Value) -> Option<Role> {
        let o = j.as_object()?;
        let names: Vec<String> = o
            .get("p")?
            .as_array()?
            .iter()
            .map(|p| p.as_str().map(String::from))
            .collect::<Option<_>>()?;
        // What a newer build wrote is signed with the rest, so it is read only where every library writes it alike.
        let known = |k: &str| ["id", "n", "p", "r", "c"].contains(&k);
        if o.iter()
            .any(|(k, v)| !known(k) && (is_index(k) || !same_everywhere(v)))
        {
            return None;
        }
        let c = o.get("c").and_then(|c| c.as_str()).filter(|c| {
            c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
        });
        Some(Role {
            id: o.get("id")?.as_str()?.into(),
            name: o.get("n")?.as_str()?.into(),
            rank: int_in(o.get("r"), -2_147_483_648, 2_147_483_647)?,
            perms: names.iter().filter_map(|p| Perm::named(p)).collect(),
            extra: names
                .iter()
                .filter(|p| Perm::named(p).is_none())
                .cloned()
                .collect(),
            color: c.map(|c| c.to_lowercase()),
            rest: o
                .iter()
                .filter(|(k, _)| !known(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        })
    }
}

/// A space's roster: its roles, who holds which, who is banned or muted, and the signature that makes it believed.
#[derive(Clone, Debug, PartialEq)]
pub struct Roster {
    /// The owner's public key (33 bytes as hex); empty for a space with no owner.
    pub owner: String,
    /// Only a higher version replaces one held.
    pub version: i64,
    pub roles: Vec<Role>,
    /// Name → role id.
    pub assigned: BTreeMap<String, String>,
    /// Name → the owner's signature naming them admin (128 hex).
    pub admin_grants: BTreeMap<String, String>,
    pub banned: BTreeSet<String>,
    /// Those banned by a signed `ban` packet that counts (`PROTOCOL.md`, "Moderation"), as the chat holding this roster
    /// found them: banned as those in [Roster::banned] are. Never signed or written: not part of the roster.
    pub also_banned: BTreeSet<String>,
    pub muted: BTreeSet<String>,
    /// The role of anyone not assigned one.
    pub newcomer: String,
    pub by: Option<String>,
    pub by_key: Option<String>,
    pub sig: Option<String>,
    /// The space's chat room, in a roster of form 2 (`PROTOCOL.md`): what binds it, and its grants, to one space.
    /// `None` in form 1, the app's, which any space of the same owner would believe.
    pub room: Option<String>,
    /// Form 2's epoch: only the owner starts one, and a roster of a later epoch replaces any of an earlier one.
    pub epoch: i64,
    /// The owner's signature over the epoch (128 hex), where the epoch is above 0.
    pub epoch_sig: Option<String>,
}

impl Roster {
    /// A new space's roster: the default roles, nobody assigned.
    pub fn first(owner: &str, kind: SpaceKind) -> Roster {
        Roster {
            owner: owner.into(),
            version: 0,
            roles: Role::defaults_for(kind),
            assigned: BTreeMap::new(),
            admin_grants: BTreeMap::new(),
            banned: BTreeSet::new(),
            also_banned: BTreeSet::new(),
            muted: BTreeSet::new(),
            newcomer: Role::MEMBER.into(),
            by: None,
            by_key: None,
            sig: None,
            room: None,
            epoch: 0,
            epoch_sig: None,
        }
    }

    /// A new space's roster in form 2, bound to its chat `room`: what every library writes from now on. Its moderators may
    /// ban too (a `ban` packet, as they can't sign the roster: `PROTOCOL.md`, "Moderation"); a roster that names no roles
    /// still reads as [Role::defaults_for].
    pub fn first_in(owner: &str, kind: SpaceKind, room: &str) -> Roster {
        let mut r = Roster {
            room: Some(room.into()),
            ..Roster::first(owner, kind)
        };
        if let Some(m) = r.roles.iter_mut().find(|x| x.id == Role::MODERATOR) {
            m.perms.insert(Perm::Ban);
        }
        r
    }

    fn owner_id(&self) -> String {
        hex::decode(&self.owner)
            .map(|k| crypto::id_of(&k))
            .unwrap_or_default()
    }

    pub fn has_owner(&self) -> bool {
        !self.owner.is_empty()
    }

    pub fn is_owner(&self, id: &str) -> bool {
        self.has_owner() && id == self.owner_id()
    }

    fn roles(&self) -> Vec<Role> {
        if self.roles.is_empty() {
            Role::defaults_for(SpaceKind::Voice)
        } else {
            self.roles.clone()
        }
    }

    pub fn role_by_id(&self, id: &str) -> Option<Role> {
        self.roles().into_iter().find(|r| r.id == id)
    }

    /// The message an owner signs to name `id` an admin, in form 1 (good in every space of the owner's).
    pub fn grant_message(owner: &str, id: &str) -> Vec<u8> {
        format!("ghost-hangout admin|{owner}|{id}").into_bytes()
    }

    /// The message an owner signs to name `id` an admin of the space whose chat room is `room` (form 2).
    pub fn grant_message_in(owner: &str, room: &str, id: &str) -> Vec<u8> {
        format!("ghost-hangout admin v2|{owner}|{room}|{id}").into_bytes()
    }

    /// The message an owner signs to start epoch `epoch` of the roster of the space whose chat room is `room`.
    pub fn epoch_message(owner: &str, room: &str, epoch: i64) -> Vec<u8> {
        format!("ghost-hangout epoch v2|{owner}|{room}|{epoch}").into_bytes()
    }

    fn grant_bytes(&self, id: &str) -> Vec<u8> {
        match &self.room {
            Some(room) => Roster::grant_message_in(&self.owner, room, id),
            None => Roster::grant_message(&self.owner, id),
        }
    }

    fn by_owner(&self, sig: &str, message: &[u8]) -> bool {
        let (Ok(owner), Ok(sig)) = (hex::decode(&self.owner), hex::decode(sig)) else {
            return false;
        };
        crypto::verify(&owner, message, &sig)
    }

    fn granted(&self, id: &str) -> bool {
        let (Some(g), true) = (self.admin_grants.get(id), self.has_owner()) else {
            return false;
        };
        self.by_owner(g, &self.grant_bytes(id))
    }

    /// The role `id` holds.
    pub fn role_of(&self, id: &str) -> Role {
        let defaults = Role::defaults_for(SpaceKind::Voice);
        if self.is_owner(id) {
            return self
                .role_by_id(Role::ADMIN)
                .unwrap_or_else(|| defaults[0].clone());
        }
        let mut named = self
            .assigned
            .get(id)
            .cloned()
            .unwrap_or_else(|| self.newcomer.clone());
        if named == Role::ADMIN && !self.granted(id) {
            named = if self.newcomer == Role::ADMIN {
                Role::MEMBER.into()
            } else {
                self.newcomer.clone()
            };
        }
        self.role_by_id(&named)
            .or_else(|| self.role_by_id(Role::MEMBER))
            .unwrap_or_else(|| defaults[2].clone())
    }

    /// Whether `id` is banned: in the roster, or by a `ban` packet ([Roster::also_banned]). Never the owner.
    pub fn is_banned(&self, id: &str) -> bool {
        !self.is_owner(id) && (self.banned.contains(id) || self.also_banned.contains(id))
    }

    /// Whether `id` may do `p`.
    pub fn can(&self, id: &str, p: Perm) -> bool {
        if self.is_owner(id) {
            return true;
        }
        if self.is_banned(id) {
            return false;
        }
        if p == Perm::Speak && self.muted.contains(id) {
            return false;
        }
        let perms = if self.has_owner() {
            self.role_of(id).perms
        } else {
            Role::defaults_for(SpaceKind::Voice)[2].perms.clone()
        };
        // Whoever may send messages may comment.
        perms.contains(&p) || (p == Perm::Comment && perms.contains(&Perm::Chat))
    }

    /// Whether `id` may change the roster: the owner, or an admin who isn't banned.
    pub fn can_manage(&self, id: &str) -> bool {
        self.is_owner(id)
            || (self.has_owner() && !self.is_banned(id) && self.role_of(id).id == Role::ADMIN)
    }

    /// Whether `actor` is above `target`.
    pub fn outranks(&self, actor: &str, target: &str) -> bool {
        if actor == target || self.is_owner(target) {
            return false;
        }
        if self.is_owner(actor) {
            return true;
        }
        self.role_of(actor).rank > self.role_of(target).rank
    }

    fn body(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("o".into(), self.owner.clone().into());
        m.insert("v".into(), self.version.into());
        m.insert(
            "roles".into(),
            self.roles
                .iter()
                .map(Role::to_json)
                .collect::<Vec<_>>()
                .into(),
        );
        m.insert("a".into(), json!(self.assigned));
        m.insert("g".into(), json!(self.admin_grants));
        m.insert("b".into(), json!(self.banned));
        m.insert("m".into(), json!(self.muted));
        m.insert("n".into(), self.newcomer.clone().into());
        if let Some(room) = &self.room {
            m.insert("rm".into(), room.clone().into());
            m.insert("sv".into(), 2.into());
            m.insert("e".into(), self.epoch.into());
            if self.epoch > 0 {
                m.insert("es".into(), self.epoch_sig.clone().into());
            }
        }
        m
    }

    /// What is signed: `ghost-hangout roster|` (form 1) or `ghost-hangout roster v2|` (form 2) and the roster as
    /// JSON, its signer in it.
    pub fn signed_bytes(&self) -> Vec<u8> {
        let mut b = self.body();
        b.insert("by".into(), self.by.clone().into());
        b.insert("k".into(), self.by_key.clone().into());
        let head = if self.room.is_some() {
            "ghost-hangout roster v2|"
        } else {
            "ghost-hangout roster|"
        };
        format!("{head}{}", Value::Object(b)).into_bytes()
    }

    pub fn to_json(&self) -> Value {
        let mut b = self.body();
        b.insert("by".into(), self.by.clone().into());
        b.insert("k".into(), self.by_key.clone().into());
        b.insert("s".into(), self.sig.clone().into());
        Value::Object(b)
    }

    /// A roster from its JSON, read strictly (`PROTOCOL.md`): every id 32 lowercase hex digits, every number an
    /// integer in its range, every role whole. `None` for anything else.
    pub fn from_json(j: &Value) -> Option<Roster> {
        let o = j.as_object()?;
        let ids = |k: &str| -> Option<BTreeMap<String, String>> {
            let Some(v) = o.get(k) else {
                return Some(BTreeMap::new());
            };
            v.as_object()?
                .iter()
                .map(|(k, v)| is_id(k).then(|| v.as_str().map(|v| (k.clone(), v.to_string())))?)
                .collect()
        };
        let set = |k: &str| -> Option<BTreeSet<String>> {
            let Some(v) = o.get(k) else {
                return Some(BTreeSet::new());
            };
            v.as_array()?
                .iter()
                .map(|v| v.as_str().filter(|s| is_id(s)).map(String::from))
                .collect()
        };
        let opt_str = |k: &str| -> Option<Option<String>> {
            match o.get(k) {
                None | Some(Value::Null) => Some(None),
                Some(Value::String(s)) => Some(Some(s.clone())),
                _ => None,
            }
        };
        let owner = o.get("o")?.as_str()?;
        if !(owner.is_empty() || is_hex(owner, 66)) {
            return None;
        }
        let roles = match o.get("roles") {
            None => vec![],
            Some(r) => r
                .as_array()?
                .iter()
                .map(Role::from_json)
                .collect::<Option<Vec<_>>>()?,
        };
        let newcomer = match o.get("n") {
            None => Role::MEMBER.to_string(),
            Some(n) => n.as_str()?.to_string(),
        };
        // Form 2 says so with `sv`; form 1 has none of its fields.
        let (room, epoch, epoch_sig) = match o.get("sv") {
            None => {
                if ["rm", "e", "es"].iter().any(|k| o.contains_key(*k)) {
                    return None;
                }
                (None, 0, None)
            }
            Some(sv) => {
                if int_in(Some(sv), 2, 2).is_none() {
                    return None;
                }
                let room = o.get("rm")?.as_str().filter(|r| is_hex(r, 32))?;
                let epoch = int_in(o.get("e"), 0, VERSION_MOST)?;
                let es = if epoch > 0 {
                    Some(
                        o.get("es")?
                            .as_str()
                            .filter(|s| is_hex(s, 128))?
                            .to_string(),
                    )
                } else {
                    if o.contains_key("es") {
                        return None;
                    }
                    None
                };
                (Some(room.to_string()), epoch, es)
            }
        };
        Some(Roster {
            owner: owner.into(),
            version: int_in(o.get("v"), 0, VERSION_MOST)?,
            roles,
            assigned: ids("a")?,
            admin_grants: ids("g")?,
            banned: set("b")?,
            also_banned: BTreeSet::new(),
            muted: set("m")?,
            newcomer,
            by: opt_str("by")?,
            by_key: opt_str("k")?,
            sig: opt_str("s")?,
            room,
            epoch,
            epoch_sig,
        })
    }

    /// Whether this roster, in form 1, is to be believed for a space owned by `owner`. A roster of form 2 is
    /// believed only in its space: [Roster::trusted_in].
    pub fn trusted_for(&self, owner: &str) -> bool {
        self.room.is_none() && self.believed(owner)
    }

    /// Whether this roster is to be believed in the space owned by `owner` whose chat room is `room`: form 1 as
    /// [Roster::trusted_for], form 2 only where it names this room and its epoch is the owner's.
    pub fn trusted_in(&self, owner: &str, room: &str) -> bool {
        match &self.room {
            None => self.believed(owner),
            Some(r) if r == room => {
                let epoch_ok = match (self.epoch, &self.epoch_sig) {
                    (0, None) => true,
                    (e, Some(sig)) if e > 0 => {
                        self.by_owner(sig, &Roster::epoch_message(&self.owner, room, e))
                    }
                    _ => false,
                };
                epoch_ok && self.believed(owner)
            }
            Some(_) => false,
        }
    }

    fn believed(&self, owner: &str) -> bool {
        if owner.is_empty() || self.owner != owner {
            return false;
        }
        if !(0..=VERSION_MOST).contains(&self.version) || !(0..=VERSION_MOST).contains(&self.epoch)
        {
            return false;
        }
        let (Some(by), Some(key), Some(sig)) = (&self.by, &self.by_key, &self.sig) else {
            return false;
        };
        let (Ok(k), Ok(s)) = (hex::decode(key), hex::decode(sig)) else {
            return false;
        };
        if crypto::id_of(&k) != *by
            || !crypto::verify(&k, &self.signed_bytes(), &s)
            || !self.can_manage(by)
        {
            return false;
        }
        if self
            .assigned
            .iter()
            .any(|(id, r)| r == Role::ADMIN && !self.granted(id))
        {
            return false;
        }
        let oid = self.owner_id();
        if self.banned.contains(&oid) || self.muted.contains(&oid) {
            return false;
        }
        self.role_by_id(Role::ADMIN).is_some()
            && self.role_by_id(&self.newcomer).is_some()
            && self.newcomer != Role::ADMIN
    }

    /// Whether this roster replaces `held`: its epoch and then its version are greater, and it is not form 1 where a
    /// signed roster of form 2 is held. Both are taken to be believed already.
    pub fn newer_than(&self, held: &Roster) -> bool {
        if held.room.is_some() && held.sig.is_some() && self.room.is_none() {
            return false;
        }
        (self.epoch, self.version) > (held.epoch, held.version)
    }

    /// Whether a reader who holds `held` takes this roster in its place (both believed): where it is newer
    /// ([Roster::newer_than]) and, within one epoch of form 2, where `held` lets its signer change the roster. An
    /// admin's grant from the owner doesn't end, so without this one the owner removed could put themselves back.
    ///
    /// The owner signs one roster an epoch, its first ([Roster::next_by]), and only the owner says who may change it: so
    /// in an epoch an admin's that lets someone new change it, or lifts the owner's ban on an admin, isn't taken, and
    /// the owner's own takes the place, whatever its version, of an admin's it couldn't have led to.
    pub fn replaces(&self, held: &Roster) -> bool {
        let (Some(by), Some(held_by)) = (&self.by, &held.by) else {
            return self.newer_than(held);
        };
        if self.room.is_none() || held.room.is_none() || self.epoch != held.epoch {
            return self.newer_than(held);
        }
        if self.version > held.version {
            return self.is_owner(by) || (held.can_manage(by) && self.managers_within(held));
        }
        self.is_owner(by)
            && !self.is_owner(held_by)
            && !(self.can_manage(held_by) && held.managers_within(self))
    }

    /// Whether everyone who may change this roster may change `other`.
    fn managers_within(&self, other: &Roster) -> bool {
        self.assigned
            .keys()
            .all(|id| !self.can_manage(id) || other.can_manage(id))
    }

    /// The next version, unsigned: change what you like, then [Roster::signed_by].
    /// Stays at [VERSION_MOST] there: [Roster::next_by] says whether going on is allowed. Not for an owner to sign in
    /// form 2: an owner's roster starts an epoch ([Roster::next_by]), and of two the owner signed in one epoch either
    /// may be put back for the other.
    pub fn next(&self) -> Roster {
        Roster {
            version: (self.version + 1).min(VERSION_MOST),
            by: None,
            by_key: None,
            sig: None,
            ..self.clone()
        }
    }

    /// The next roster as `signer` (an id) may make it. In form 2 the owner always starts a new epoch, so the owner's
    /// roster replaces whatever an admin signed before it, at any version; an admin can't go past the ceiling.
    pub fn next_by(&self, signer: &str) -> Result<Roster, &'static str> {
        if self.room.is_some() && self.is_owner(signer) {
            if self.epoch >= VERSION_MOST {
                return Err("the roster's epoch is at its ceiling");
            }
            let mut n = self.next();
            n.epoch = self.epoch + 1;
            n.epoch_sig = None;
            n.version = if self.version >= VERSION_MOST {
                1
            } else {
                self.version + 1
            };
            return Ok(n);
        }
        if self.version >= VERSION_MOST {
            return Err("the roster's version is at its ceiling: only the owner can go on");
        }
        Ok(self.next())
    }

    /// This roster signed by `keys`; in form 2, signed by the owner, its epoch signed too.
    pub fn signed_by(mut self, keys: &Keys) -> Roster {
        self.by = Some(keys.id());
        self.by_key = Some(keys.public_hex());
        if let (Some(room), true) = (&self.room, keys.public_hex() == self.owner) {
            self.epoch_sig = (self.epoch > 0).then(|| {
                hex::encode(keys.sign(&Roster::epoch_message(&self.owner, room, self.epoch)))
            });
        }
        self.sig = None;
        self.sig = Some(hex::encode(keys.sign(&self.signed_bytes())));
        self
    }

    /// Names `id` an admin: only the owner can.
    pub fn grant_admin(&mut self, owner: &Keys, id: &str) {
        let sig = owner.sign(&self.grant_bytes(id));
        self.admin_grants.insert(id.into(), hex::encode(sig));
        self.assigned.insert(id.into(), Role::ADMIN.into());
    }

    /// Takes the admin's role from `id`, where they have it, and the owner's grant with it.
    pub fn drop_admin(&mut self, id: &str) {
        if self.assigned.get(id).is_some_and(|r| r == Role::ADMIN) {
            self.assigned.remove(id);
        }
        self.admin_grants.remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_signs_and_is_believed() {
        let owner = Keys::generate();
        let r = Roster::first(&owner.public_hex(), SpaceKind::Text);
        let mut n = r.next();
        n.banned.insert("00".repeat(16));
        let s = n.signed_by(&owner);
        assert!(s.trusted_for(&owner.public_hex()));
        assert!(!s.can(&"00".repeat(16), Perm::Chat));
        let back = Roster::from_json(&s.to_json()).unwrap();
        assert!(back.trusted_for(&owner.public_hex()));
        let stranger = Keys::generate();
        assert!(!r
            .next()
            .signed_by(&stranger)
            .trusted_for(&owner.public_hex()));
    }

    #[test]
    fn comment_is_writing_under_a_post() {
        let owner = Keys::generate();
        let mut n = Roster::first(&owner.public_hex(), SpaceKind::Text).next();
        let commenter = Role::from_json(
            &json!({"id": "commenter", "n": "Commenter", "p": ["comment", "invite"], "r": 5}),
        )
        .unwrap();
        n.roles.push(commenter);
        n.newcomer = "commenter".into();
        let leader = "cd".repeat(16);
        n.assigned.insert(leader.clone(), Role::MEMBER.into());
        let s = n.signed_by(&owner);
        let reader = "ef".repeat(16);
        assert!(s.can(&reader, Perm::Comment) && !s.can(&reader, Perm::Chat));
        assert!(s.can(&leader, Perm::Comment) && s.can(&leader, Perm::Chat));
        assert!(s.can(&owner.id(), Perm::Comment));
        // Written in the enum's order, Comment last: what a build before it keeps (as `extra`) and writes back.
        let j = s.to_json();
        assert_eq!(j["roles"][3]["p"], json!(["invite", "comment"]));
        let back = Roster::from_json(&j).unwrap();
        assert!(back.trusted_for(&owner.public_hex()));
        // A new space's roles don't name it: Send messages covers it.
        for kind in [SpaceKind::Voice, SpaceKind::Text, SpaceKind::Files] {
            assert!(Role::defaults_for(kind)
                .iter()
                .all(|r| !r.perms.contains(&Perm::Comment)));
        }
        let none = Roster::first("", SpaceKind::Text);
        assert!(none.can(&reader, Perm::Comment));
    }

    #[test]
    fn admins_need_the_grant() {
        let owner = Keys::generate();
        let admin = Keys::generate();
        let mut n = Roster::first(&owner.public_hex(), SpaceKind::Text).next();
        n.grant_admin(&owner, &admin.id());
        let s = n.signed_by(&owner);
        assert!(s.trusted_for(&owner.public_hex()));
        assert!(s.can_manage(&admin.id()));
        let mut forged = Roster::first(&owner.public_hex(), SpaceKind::Text).next();
        forged.assigned.insert(admin.id(), Role::ADMIN.into());
        assert!(!forged.signed_by(&owner).trusted_for(&owner.public_hex()));
    }

    fn feed_room() -> String {
        "ab".repeat(16)
    }

    #[test]
    fn form_two_is_good_in_its_own_space_alone() {
        let owner = Keys::generate();
        let first = Roster::first_in(&owner.public_hex(), SpaceKind::Text, &feed_room());
        let s = first.next_by(&owner.id()).unwrap().signed_by(&owner);
        assert_eq!((s.epoch, s.version), (1, 1));
        assert!(s.trusted_in(&owner.public_hex(), &feed_room()));
        assert!(!s.trusted_in(&owner.public_hex(), &"cd".repeat(16)));
        assert!(!s.trusted_for(&owner.public_hex()));
        let back = Roster::from_json(&s.to_json()).unwrap();
        assert!(back.trusted_in(&owner.public_hex(), &feed_room()));
        assert!(String::from_utf8(s.signed_bytes())
            .unwrap()
            .starts_with("ghost-hangout roster v2|"));
    }

    #[test]
    fn a_grant_in_form_two_names_its_space() {
        let owner = Keys::generate();
        let admin = Keys::generate();
        let mut lobby = Roster::first_in(&owner.public_hex(), SpaceKind::Text, &"cd".repeat(16))
            .next_by(&owner.id())
            .unwrap();
        lobby.grant_admin(&owner, &admin.id());
        let grant = lobby.admin_grants[&admin.id()].clone();
        let lobby = lobby.signed_by(&owner);
        assert!(lobby.can_manage(&admin.id()));
        // The lobby's grant carried into a roster the admin signs for the feed is not believed there.
        let mut feed = Roster::first_in(&owner.public_hex(), SpaceKind::Text, &feed_room()).next();
        feed.assigned.insert(admin.id(), Role::ADMIN.into());
        feed.admin_grants.insert(admin.id(), grant);
        feed.version = 1000;
        assert!(!feed
            .signed_by(&admin)
            .trusted_in(&owner.public_hex(), &feed_room()));
    }

    #[test]
    fn the_owner_always_wins() {
        let owner = Keys::generate();
        let admin = Keys::generate();
        let mut r = Roster::first_in(&owner.public_hex(), SpaceKind::Text, &feed_room())
            .next_by(&owner.id())
            .unwrap();
        r.grant_admin(&owner, &admin.id());
        let r = r.signed_by(&owner);
        // An admin jumps to the ceiling: believed, and nothing an admin signs can follow it.
        let mut frozen = r.next_by(&admin.id()).unwrap();
        frozen.version = VERSION_MOST;
        let frozen = frozen.signed_by(&admin);
        assert!(frozen.trusted_in(&owner.public_hex(), &feed_room()) && frozen.newer_than(&r));
        assert!(frozen.next_by(&admin.id()).is_err());
        assert_eq!(frozen.next().version, VERSION_MOST);
        // The owner's next starts a new epoch, which replaces it; the admin's frozen roster said again does not.
        let back = frozen.next_by(&owner.id()).unwrap().signed_by(&owner);
        assert_eq!((back.epoch, back.version), (2, 1));
        assert!(back.trusted_in(&owner.public_hex(), &feed_room()) && back.newer_than(&frozen));
        assert!(!frozen.newer_than(&back));
        // An admin can't start an epoch of their own.
        let mut own = back.next_by(&admin.id()).unwrap();
        own.epoch = 3;
        assert!(!own
            .signed_by(&admin)
            .trusted_in(&owner.public_hex(), &feed_room()));
    }

    #[test]
    fn form_one_never_replaces_a_signed_form_two() {
        let owner = Keys::generate();
        let two = Roster::first_in(&owner.public_hex(), SpaceKind::Text, &feed_room())
            .next_by(&owner.id())
            .unwrap()
            .signed_by(&owner);
        let mut one = Roster::first(&owner.public_hex(), SpaceKind::Text).next();
        one.version = 50;
        let one = one.signed_by(&owner);
        assert!(one.trusted_in(&owner.public_hex(), &feed_room()));
        assert!(!one.newer_than(&two));
        // Over an unsigned first roster of form 2 (a space's start), the app's form 1 is taken.
        assert!(one.newer_than(&Roster::first_in(
            &owner.public_hex(),
            SpaceKind::Text,
            &feed_room()
        )));
    }

    #[test]
    fn read_strictly() {
        let owner = Keys::generate();
        let good = Roster::first_in(&owner.public_hex(), SpaceKind::Text, &feed_room())
            .next_by(&owner.id())
            .unwrap()
            .signed_by(&owner)
            .to_json();
        assert!(Roster::from_json(&good).is_some());
        let bent = |f: &dyn Fn(&mut Value)| {
            let mut j = good.clone();
            f(&mut j);
            Roster::from_json(&j)
        };
        assert!(bent(&|j| j["v"] = json!(1.0)).is_none());
        assert!(bent(&|j| j["v"] = json!(VERSION_MOST + 1)).is_none());
        assert!(bent(&|j| j["e"] = json!(-1)).is_none());
        assert!(bent(&|j| j["roles"][0]["r"] = json!(10.5)).is_none());
        assert!(bent(&|j| j["b"] = json!(["Not an id"])).is_none());
        assert!(bent(&|j| j["a"] = json!({"ab".repeat(16): 1})).is_none());
        assert!(bent(&|j| j["sv"] = json!(3)).is_none());
        assert!(bent(&|j| {
            j.as_object_mut().unwrap().remove("sv");
        })
        .is_none());
    }
}
