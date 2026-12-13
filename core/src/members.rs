//! Members-only spaces (`PROTOCOL.md`, "Members-only spaces"): a signed member list, keys that change with every
//! removal (epochs), each handed to each member alone, and a history policy that says which old epochs a newcomer is
//! given. As `js/src/members.ts`, byte for byte (`vectors/members.json`).
//!
//! - Every packet in a members-only room is `epoch (4 bytes, big-endian) ‖ sealed` ([seal_frame]). Epoch 0 is sealed
//!   with the space's own key and carries only the list, its pages and key boxes; every other epoch has a random key.
//! - A box ([seal_box]) gives one member one epoch's key, sealed under a key only its issuer and that member can make.
//! - The list is signed by the owner or an admin it names (`a`, each with the owner's grant), so a relay checks it
//!   without the roster: [MemberList::replaces], [MemberList::admits].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{json, Map, Value};

use crate::crypto::{self, Keys};
use crate::roster::Roster;
use crate::text::{int_in, is_hex, is_id, time_of, TIME_MOST, VERSION_MOST};
use crate::Error;

/// The most members a list holds.
pub const MEMBERS_MOST: i64 = 20_000;
/// Members in one page of a list.
pub const PAGE_MOST: usize = 400;
/// The most removed in one update.
pub const OUT_MOST: usize = 1_000;
/// The most days a `lastDays` policy reaches back.
pub const DAYS_MOST: i64 = 36_500;
/// A day, in milliseconds.
pub const DAY_MS: u64 = 86_400_000;
/// Boxes in one `mkeys` packet.
pub const BOXES_AT_ONCE: usize = 200;
/// The most boxes in an invite: the newest.
pub const INVITE_BOXES_MOST: usize = 200;

/// Which old epochs a newcomer is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryPolicy {
    /// Every one.
    All,
    /// None before they joined.
    FromJoin,
    /// Those that ended less than this many days before they joined, and every one after.
    LastDays(i64),
}

impl HistoryPolicy {
    fn wire(self) -> (&'static str, Option<i64>) {
        match self {
            HistoryPolicy::All => ("all", None),
            HistoryPolicy::FromJoin => ("fromJoin", None),
            HistoryPolicy::LastDays(d) => ("lastDays", Some(d)),
        }
    }

    /// Whether it is one: `LastDays` of 1 to [DAYS_MOST].
    pub fn valid(self) -> bool {
        !matches!(self, HistoryPolicy::LastDays(d) if !(1..=DAYS_MOST).contains(&d))
    }
}

/// A member: their public key (66 hex), their name, the epoch they joined in and when (ms).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub key: String,
    pub id: String,
    pub join_epoch: i64,
    pub joined_at: u64,
}

impl Member {
    fn entry(&self) -> Value {
        json!([self.key, self.join_epoch, self.joined_at])
    }

    /// The member a page's entry (`[key, joinEpoch, joinedAt]`) is.
    pub fn from_entry(e: &Value) -> Option<Member> {
        let a = e.as_array().filter(|a| a.len() == 3)?;
        let key = a[0].as_str().filter(|k| is_public_key(k))?;
        let join_epoch = int_in(Some(&a[1]), 1, VERSION_MOST)?;
        let joined_at = time_of(Some(&a[2]))?;
        Some(Member {
            id: crypto::id_of(&hex::decode(key).ok()?),
            key: key.to_string(),
            join_epoch,
            joined_at,
        })
    }
}

/// An epoch's key and when it began.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpochKey {
    pub key: [u8; 32],
    pub at: u64,
}

fn is_public_key(s: &str) -> bool {
    is_hex(s, 66) && (s.starts_with("02") || s.starts_with("03"))
}

/// The 16 bytes a members-only chat room is made from, as hex.
pub fn members_base(seed: &str) -> String {
    let seed = hex::decode(seed).unwrap_or_default();
    hex::encode(&crypto::derive(&seed, "hangout room")[..16])
}

/// A members-only space's chat room, bound to its owner: `sha256("ghost-members|" ‖ base ‖ owner)`, its first 16 bytes.
pub fn members_room(base: &str, owner: &str) -> String {
    let mut b = b"ghost-members|".to_vec();
    b.extend(hex::decode(base).unwrap_or_default());
    b.extend(hex::decode(owner).unwrap_or_default());
    hex::encode(&crypto::sha256(&b)[..16])
}

fn sorted(ms: &[Member]) -> Vec<Member> {
    let mut v = ms.to_vec();
    v.sort_by(|a, b| a.key.cmp(&b.key));
    v
}

fn entries(ms: &[Member]) -> Value {
    Value::Array(sorted(ms).iter().map(Member::entry).collect())
}

/// What a list's `d` is: the SHA-256 of all its entries, sorted by key, as one JSON array.
pub fn members_digest(ms: &[Member]) -> String {
    hex::encode(crypto::sha256(entries(ms).to_string().as_bytes()))
}

/// The epochs a member is owed (`epochs`: every epoch's number and start), as `policy` says; an admin, every one.
pub fn owed_epochs(
    policy: HistoryPolicy,
    join_epoch: i64,
    joined_at: u64,
    epochs: &[(i64, u64)],
    manager: bool,
) -> Vec<i64> {
    let mut s: Vec<(i64, u64)> = epochs.iter().copied().filter(|x| x.0 > 0).collect();
    s.sort();
    let mut out = vec![];
    for (i, (e, _)) in s.iter().enumerate() {
        let end = s.get(i + 1).map_or(f64::INFINITY, |x| x.1 as f64);
        let owed = manager
            || policy == HistoryPolicy::All
            || *e >= join_epoch
            || matches!(policy, HistoryPolicy::LastDays(d) if end > joined_at as f64 - d as f64 * DAY_MS as f64);
        if owed {
            out.push(*e);
        }
    }
    out
}

/// A members-only space's member list, signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberList {
    pub room: String,
    pub version: i64,
    /// The current key epoch, and when it began.
    pub epoch: i64,
    pub epoch_at: u64,
    pub policy: HistoryPolicy,
    pub count: i64,
    pub digest: String,
    /// Who this update removed.
    pub out: Vec<String>,
    /// Who besides the owner may sign the list: id → the owner's grant ([Roster::grant_message_in]).
    pub admins: BTreeMap<String, String>,
    pub by: String,
    pub by_key: String,
    pub sig: String,
}

fn owner_id(owner: &str) -> String {
    hex::decode(owner)
        .ok()
        .filter(|_| !owner.is_empty())
        .map(|k| crypto::id_of(&k))
        .unwrap_or_default()
}

fn verified_by(key: &str, message: &[u8], sig: &str) -> bool {
    match (hex::decode(key), hex::decode(sig)) {
        (Ok(k), Ok(s)) => crypto::verify(&k, message, &s),
        _ => false,
    }
}

impl MemberList {
    fn body(&self) -> Map<String, Value> {
        let (h, hd) = self.policy.wire();
        let mut b = Map::new();
        b.insert("rm".into(), self.room.clone().into());
        b.insert("v".into(), self.version.into());
        b.insert("ke".into(), self.epoch.into());
        b.insert("ka".into(), self.epoch_at.into());
        b.insert("h".into(), h.into());
        if let Some(d) = hd {
            b.insert("hd".into(), d.into());
        }
        b.insert("n".into(), self.count.into());
        b.insert("d".into(), self.digest.clone().into());
        b.insert("out".into(), json!(self.out));
        let a: Map<String, Value> = self
            .admins
            .iter()
            .map(|(k, v)| (k.clone(), v.clone().into()))
            .collect();
        b.insert("a".into(), Value::Object(a));
        b.insert("by".into(), self.by.clone().into());
        b.insert("k".into(), self.by_key.clone().into());
        b
    }

    /// What is signed: `ghost-hangout members v1|` and the list's JSON, its signer in it.
    pub fn signed_bytes(&self) -> Vec<u8> {
        format!("ghost-hangout members v1|{}", Value::Object(self.body())).into_bytes()
    }

    /// As said.
    pub fn to_json(&self) -> Value {
        let mut b = self.body();
        b.insert("s".into(), self.sig.clone().into());
        Value::Object(b)
    }

    /// A list of these members, signed by `keys`.
    #[allow(clippy::too_many_arguments)]
    pub fn sign(
        keys: &Keys,
        room: &str,
        version: i64,
        epoch: i64,
        epoch_at: u64,
        policy: HistoryPolicy,
        members: &[Member],
        out: &[String],
        admins: &BTreeMap<String, String>,
    ) -> MemberList {
        let out: BTreeSet<String> = out.iter().cloned().collect();
        let mut l = MemberList {
            room: room.into(),
            version,
            epoch,
            epoch_at,
            policy,
            count: members.len() as i64,
            digest: members_digest(members),
            out: out.into_iter().collect(),
            admins: admins.clone(),
            by: keys.id(),
            by_key: keys.public_hex(),
            sig: String::new(),
        };
        l.sig = hex::encode(keys.sign(&l.signed_bytes()));
        l
    }

    /// A list from its JSON, read strictly: every field there and in range, nothing else.
    pub fn from_json(v: &Value) -> Option<MemberList> {
        let o = v.as_object()?;
        const KNOWN: [&str; 13] = [
            "rm", "v", "ke", "ka", "h", "hd", "n", "d", "out", "a", "by", "k", "s",
        ];
        if o.keys().any(|k| !KNOWN.contains(&k.as_str())) {
            return None;
        }
        let room = o.get("rm")?.as_str().filter(|r| is_hex(r, 32))?;
        let version = int_in(o.get("v"), 1, TIME_MOST as i64)?;
        let epoch = int_in(o.get("ke"), 1, VERSION_MOST)?;
        let epoch_at = time_of(o.get("ka"))?;
        let count = int_in(o.get("n"), 0, MEMBERS_MOST)?;
        let policy = match o.get("h")?.as_str()? {
            "all" if o.get("hd").is_none() => HistoryPolicy::All,
            "fromJoin" if o.get("hd").is_none() => HistoryPolicy::FromJoin,
            "lastDays" => HistoryPolicy::LastDays(int_in(o.get("hd"), 1, DAYS_MOST)?),
            _ => return None,
        };
        let s = |k: &str| o.get(k).and_then(Value::as_str);
        let digest = s("d").filter(|d| is_hex(d, 64))?;
        let by = s("by").filter(|b| is_id(b))?;
        let by_key = s("k").filter(|k| is_public_key(k))?;
        let sig = s("s").filter(|x| is_hex(x, 128))?;
        let list = o.get("out")?.as_array().filter(|a| a.len() <= OUT_MOST)?;
        let mut out: Vec<String> = vec![];
        for x in list {
            let id = x.as_str().filter(|i| is_id(i))?;
            if out.last().is_some_and(|l| l.as_str() >= id) {
                return None;
            }
            out.push(id.into());
        }
        let mut admins = BTreeMap::new();
        for (k, g) in o.get("a")?.as_object()? {
            let g = g.as_str().filter(|g| is_hex(g, 128))?;
            if !is_id(k) {
                return None;
            }
            admins.insert(k.clone(), g.to_string());
        }
        Some(MemberList {
            room: room.into(),
            version,
            epoch,
            epoch_at,
            policy,
            count,
            digest: digest.into(),
            out,
            admins,
            by: by.into(),
            by_key: by_key.into(),
            sig: sig.into(),
        })
    }

    /// Whether `id` may sign the list: the owner (key `owner`), or an admin it names with the owner's grant.
    pub fn may_manage(&self, id: &str, owner: &str) -> bool {
        owner_id(owner) == id
            || self.admins.get(id).is_some_and(|g| {
                verified_by(owner, &Roster::grant_message_in(owner, &self.room, id), g)
            })
    }

    /// Whether the list checks out by itself for the space owned by `owner` whose chat room is `room`.
    pub fn signed_in(&self, owner: &str, room: &str) -> bool {
        if self.room != room || !is_public_key(owner) {
            return false;
        }
        let k = hex::decode(&self.by_key).unwrap_or_default();
        if crypto::id_of(&k) != self.by
            || !verified_by(&self.by_key, &self.signed_bytes(), &self.sig)
        {
            return false;
        }
        if !self
            .admins
            .iter()
            .all(|(id, g)| verified_by(owner, &Roster::grant_message_in(owner, &self.room, id), g))
        {
            return false;
        }
        self.may_manage(&self.by, owner)
    }

    /// Whether a reader (or the relay) holding `held` takes this list in its place (`PROTOCOL.md`).
    pub fn replaces(&self, held: Option<&MemberList>, owner: &str, room: &str) -> bool {
        if !self.signed_in(owner, room) {
            return false;
        }
        let Some(held) = held else { return true };
        if self.version <= held.version || self.epoch < held.epoch {
            return false;
        }
        if owner_id(owner) == self.by {
            return true;
        }
        held.may_manage(&self.by, owner)
            && self.admins == held.admins
            && self.version <= VERSION_MOST
    }

    /// Whether the relay lets `id` into the room: the owner, or one of `members`.
    pub fn admits(id: &str, owner: &str, members: &HashSet<String>) -> bool {
        owner_id(owner) == id || members.contains(id)
    }

    /// The list's pages for these members, each `{v, d, p, m}`.
    pub fn pages(&self, members: &[Member]) -> Vec<Value> {
        let all = sorted(members);
        all.chunks(PAGE_MOST)
            .enumerate()
            .map(|(i, c)| {
                json!({"v": self.version, "d": self.digest, "p": i, "m": c.iter().map(Member::entry).collect::<Vec<_>>()})
            })
            .collect()
    }

    /// How many pages it has.
    pub fn page_count(&self) -> usize {
        (self.count as usize).div_ceil(PAGE_MOST)
    }

    /// The members from all of its pages; `None` until every one is here and they are this list's.
    pub fn members_from(&self, pages: &HashMap<usize, Vec<Value>>) -> Option<Vec<Member>> {
        let mut out: Vec<Member> = vec![];
        for i in 0..self.page_count() {
            for e in pages.get(&i)? {
                let m = Member::from_entry(e)?;
                if out.last().is_some_and(|l| l.key >= m.key) {
                    return None;
                }
                out.push(m);
            }
        }
        (out.len() as i64 == self.count && members_digest(&out) == self.digest).then_some(out)
    }
}

// --- boxes, frames and invites ---

/// The key a box for epoch `epoch` of `room` is sealed with, between `mine` and `theirs` (33 bytes).
pub fn box_key(mine: &Keys, theirs: &[u8], room: &str, epoch: i64) -> Result<[u8; 32], Error> {
    let c = crypto::conversation_key(mine, theirs)?;
    Ok(crypto::derive(&c, &format!("members key|{room}|{epoch}")))
}

/// Epoch `epoch`'s key and start sealed by `issuer` for the member whose key is `member` (66 hex), as hex.
pub fn seal_box(
    issuer: &Keys,
    member: &str,
    room: &str,
    epoch: i64,
    k: &EpochKey,
    nonce: Option<&[u8]>,
) -> Result<String, Error> {
    let key = box_key(
        issuer,
        &hex::decode(member).map_err(|_| Error::BadKey)?,
        room,
        epoch,
    )?;
    let mut clear = k.key.to_vec();
    clear.extend(k.at.to_be_bytes());
    let sealed = match nonce {
        Some(n) => crypto::seal_with_nonce(&key, n, &clear)?,
        None => crypto::seal(&key, &clear)?,
    };
    Ok(hex::encode(sealed))
}

/// What a box from `issuer` (66 hex) for `me` holds.
pub fn open_box(me: &Keys, issuer: &str, room: &str, epoch: i64, sealed: &str) -> Option<EpochKey> {
    if !is_hex(sealed, 136) || !is_public_key(issuer) {
        return None;
    }
    let key = box_key(me, &hex::decode(issuer).ok()?, room, epoch).ok()?;
    let clear = crypto::open(&key, &hex::decode(sealed).ok()?)?;
    if clear.len() != 40 {
        return None;
    }
    let at = u64::from_be_bytes(clear[32..].try_into().ok()?);
    (at <= TIME_MOST).then(|| EpochKey {
        key: clear[..32].try_into().unwrap(),
        at,
    })
}

/// `clear` as said in a members-only room under `epoch`, whose key is `key`: the epoch's 4 bytes, then sealed.
pub fn seal_frame(
    epoch: i64,
    key: &[u8],
    clear: &[u8],
    nonce: Option<&[u8]>,
) -> Result<Vec<u8>, Error> {
    let mut out = (epoch as u32).to_be_bytes().to_vec();
    out.extend(match nonce {
        Some(n) => crypto::seal_with_nonce(key, n, clear)?,
        None => crypto::seal(key, clear)?,
    });
    Ok(out)
}

/// The epoch a frame says it is sealed under; `None` where it is too short to be one.
pub fn frame_epoch(payload: &[u8]) -> Option<i64> {
    (payload.len() >= 4 + 12 + 16)
        .then(|| u32::from_be_bytes(payload[..4].try_into().unwrap()) as i64)
}

/// What a frame holds, opened with its epoch's key.
pub fn open_frame(key: &[u8], payload: &[u8]) -> Option<Vec<u8>> {
    (payload.len() >= 4 + 12 + 16).then(|| crypto::open(key, &payload[4..]))?
}

/// The key an invite from `mine` to `theirs` is sealed with.
pub fn invite_key(mine: &Keys, theirs: &[u8]) -> Result<[u8; 32], Error> {
    Ok(crypto::derive(
        &crypto::conversation_key(mine, theirs)?,
        "members invite",
    ))
}

/// An invite: the inviter's key (33 bytes), then `j` sealed to `to` (66 hex).
pub fn seal_invite(from: &Keys, to: &str, j: &Value) -> Result<Vec<u8>, Error> {
    let key = invite_key(from, &hex::decode(to).map_err(|_| Error::BadKey)?)?;
    let mut out = from.public().to_vec();
    out.extend(crypto::seal(&key, j.to_string().as_bytes())?);
    Ok(out)
}

/// An invite's JSON and who sealed it (their key), where `payload` is one for `me` from `from`.
pub fn open_invite(me: &Keys, from: &str, payload: &[u8]) -> Option<(Value, String)> {
    if payload.len() < 33 + 28 {
        return None;
    }
    let by = &payload[..33];
    if !is_public_key(&hex::encode(by)) || crypto::id_of(by) != from {
        return None;
    }
    let clear = crypto::open(&invite_key(me, by).ok()?, &payload[33..])?;
    let v = crate::text::read_json(std::str::from_utf8(&clear).ok()?)?;
    v.is_object().then(|| (v, hex::encode(by)))
}

// --- what a member holds ---

/// What one install holds of a members-only space: the list believed, its members where all its pages have come, and
/// the epoch keys it was given. Keep it between runs ([MembersState::to_json]): it holds keys.
#[derive(Clone, Debug, Default)]
pub struct MembersState {
    pub owner: String,
    pub room: String,
    pub list: Option<MemberList>,
    pub members: Option<HashMap<String, Member>>,
    pub keys: BTreeMap<i64, EpochKey>,
    pages: HashMap<usize, Vec<Value>>,
}

impl MembersState {
    /// An empty state for the space owned by `owner` whose chat room is `room`.
    pub fn new(owner: &str, room: &str) -> Self {
        MembersState {
            owner: owner.into(),
            room: room.into(),
            ..Default::default()
        }
    }

    /// The newest epoch whose key is held; 0 where none is.
    pub fn newest_key(&self) -> i64 {
        self.keys.keys().next_back().copied().unwrap_or(0)
    }

    /// Takes `l` where it replaces the one held.
    pub fn take_list(&mut self, l: MemberList) -> bool {
        if !l.replaces(self.list.as_ref(), &self.owner, &self.room) {
            return false;
        }
        let same = self.list.as_ref().is_some_and(|h| h.digest == l.digest);
        if !same {
            self.pages.clear();
            self.members = (l.count == 0).then(HashMap::new);
        }
        self.list = Some(l);
        true
    }

    /// Takes a page of the list held; answers whether the members are all here now (and were not before).
    pub fn take_page(&mut self, p: &Value) -> bool {
        let Some(l) = &self.list else { return false };
        if self.members.is_some() || p["v"] != json!(l.version) || p["d"] != json!(l.digest) {
            return false;
        }
        let (Some(i), Some(m)) = (
            int_in(p.get("p"), 0, l.page_count() as i64 - 1),
            p["m"].as_array().filter(|m| m.len() <= PAGE_MOST),
        ) else {
            return false;
        };
        self.pages.insert(i as usize, m.clone());
        let Some(ms) = l.members_from(&self.pages) else {
            return false;
        };
        self.set_own_members(ms);
        self.pages.clear();
        true
    }

    fn set_own_members(&mut self, ms: Vec<Member>) {
        self.members = Some(ms.into_iter().map(|m| (m.id.clone(), m)).collect());
    }

    /// Keeps what an update made: its new key, its list and members.
    pub fn apply(&mut self, u: &MembersUpdate) {
        if let Some((e, k)) = &u.new_key {
            self.keys.insert(*e, k.clone());
        }
        self.list = Some(u.list.clone());
        self.set_own_members(u.members.clone());
        self.pages.clear();
    }

    /// Whether `id` may sign the list held (the owner, before any list).
    pub fn may_manage(&self, id: &str) -> bool {
        match &self.list {
            Some(l) => l.may_manage(id, &self.owner),
            None => owner_id(&self.owner) == id,
        }
    }

    /// Whether `id` is let in (the owner, or a member); `None` where the members aren't all here yet.
    pub fn admits(&self, id: &str) -> Option<bool> {
        if owner_id(&self.owner) == id {
            return Some(true);
        }
        self.members.as_ref().map(|m| m.contains_key(id))
    }

    /// Every epoch whose key is held, with its start.
    pub fn epochs(&self) -> Vec<(i64, u64)> {
        self.keys.iter().map(|(e, k)| (*e, k.at)).collect()
    }

    /// The members, sorted by key.
    pub fn member_list(&self) -> Option<Vec<Member>> {
        self.members
            .as_ref()
            .map(|m| sorted(&m.values().cloned().collect::<Vec<_>>()))
    }

    /// The state to keep: `{l, m, x}`.
    pub fn to_json(&self) -> Value {
        json!({
            "l": self.list.as_ref().map(MemberList::to_json),
            "m": self.member_list().map(|m| entries(&m)),
            "x": self.keys.iter().map(|(e, k)| json!([e, hex::encode(k.key), k.at])).collect::<Vec<_>>(),
        })
    }

    /// What [MembersState::to_json] wrote, for the space owned by `owner` whose chat room is `room`.
    pub fn from_json(v: &Value, owner: &str, room: &str) -> Self {
        let mut s = MembersState::new(owner, room);
        if let Some(l) = MemberList::from_json(&v["l"]) {
            let (count, digest) = (l.count, l.digest.clone());
            if s.take_list(l) {
                if let Some(list) = v["m"].as_array() {
                    let ms: Vec<Member> = list.iter().filter_map(Member::from_entry).collect();
                    if ms.len() == list.len()
                        && ms.len() as i64 == count
                        && members_digest(&ms) == digest
                    {
                        s.set_own_members(ms);
                    }
                }
            }
        }
        for x in v["x"].as_array().into_iter().flatten() {
            let (Some(e), Some(k), Some(at)) = (
                int_in(x.get(0), 1, VERSION_MOST),
                x.get(1).and_then(Value::as_str).filter(|k| is_hex(k, 64)),
                time_of(x.get(2)),
            ) else {
                continue;
            };
            let key: [u8; 32] = hex::decode(k).unwrap().try_into().unwrap();
            s.keys.insert(e, EpochKey { key, at });
        }
        s
    }
}

/// One box: the member it is for, the epoch, and the box (hex).
#[derive(Clone, Debug)]
pub struct MemberBox {
    pub id: String,
    pub epoch: i64,
    pub sealed: String,
}

/// A list's update: the list, its members and pages, the boxes to hand out, who is new and who went.
#[derive(Clone, Debug)]
pub struct MembersUpdate {
    pub list: MemberList,
    pub members: Vec<Member>,
    pub pages: Vec<Value>,
    pub issuer: String,
    pub boxes: Vec<MemberBox>,
    pub added: Vec<Member>,
    pub removed: Vec<String>,
    pub new_key: Option<(i64, EpochKey)>,
}

/// What an update changes: `add` are public keys, `remove` ids.
#[derive(Clone, Debug, Default)]
pub struct MembersChange {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub policy: Option<HistoryPolicy>,
    pub rotate: bool,
    /// From the owner alone: who may sign the list.
    pub admins: Option<BTreeMap<String, String>>,
}

/// The next list, as `keys` (the owner, or an admin of the list) makes it from `s`, as js's `planUpdate`. Changes
/// nothing: [MembersState::apply].
pub fn plan_update(
    s: &MembersState,
    keys: &Keys,
    c: MembersChange,
    now: u64,
) -> Result<MembersUpdate, Error> {
    let (owner, me) = (s.owner.as_str(), keys.id());
    let is_owner = owner_id(owner) == me;
    let held = s.list.as_ref();
    if !s.may_manage(&me) {
        return Err(Error::NotAllowed(
            "only the owner and the list's admins change who is a member",
        ));
    }
    if held.is_some() && s.members.is_none() {
        return Err(Error::Other(
            "the member list isn't all here yet: ask for it (members?) and try again".into(),
        ));
    }
    let mut members = s.members.clone().unwrap_or_default();
    let mut removing = BTreeSet::new();
    for id in &c.remove {
        if !is_id(id) {
            return Err(Error::Other(format!("not a name: {id}")));
        }
        if *id == owner_id(owner) {
            return Err(Error::NotAllowed("the owner is always a member"));
        }
        removing.insert(id.clone());
    }
    let out: Vec<String> = removing
        .iter()
        .filter(|id| members.contains_key(*id))
        .cloned()
        .collect();
    if out.len() > OUT_MOST {
        return Err(Error::Other(
            "at most 1000 are removed in one update".into(),
        ));
    }
    for id in &out {
        members.remove(id);
    }
    let mut fresh: Vec<String> = vec![];
    for k in &c.add {
        if !is_public_key(k) {
            return Err(Error::Other(format!("not a public key: {k}")));
        }
        let id = crypto::id_of(&hex::decode(k).unwrap());
        if !members.contains_key(&id) && !removing.contains(&id) && !fresh.contains(k) {
            fresh.push(k.clone());
        }
    }
    let policy = c
        .policy
        .or(held.map(|h| h.policy))
        .unwrap_or(HistoryPolicy::All);
    if !policy.valid() {
        return Err(Error::Other(
            "a history policy is all, fromJoin, or lastDays of 1 to 36500 days".into(),
        ));
    }
    let rotate = held.is_none()
        || !out.is_empty()
        || c.rotate
        || (policy == HistoryPolicy::FromJoin && !fresh.is_empty());
    let (mut epoch, mut epoch_at) = held.map_or((0, 0), |h| (h.epoch, h.epoch_at));
    let mut new_key = None;
    if rotate {
        epoch += 1;
        if epoch > VERSION_MOST {
            return Err(Error::NotAllowed("the list's key epoch is at its ceiling"));
        }
        epoch_at = now;
        let key: [u8; 32] = crypto::random_bytes(32).try_into().unwrap();
        new_key = Some((epoch, EpochKey { key, at: now }));
    }
    let added: Vec<Member> = fresh
        .iter()
        .map(|k| Member {
            key: k.clone(),
            id: crypto::id_of(&hex::decode(k).unwrap()),
            join_epoch: epoch,
            joined_at: now,
        })
        .collect();
    for m in &added {
        members.insert(m.id.clone(), m.clone());
    }
    if members.len() as i64 > MEMBERS_MOST {
        return Err(Error::Other("a list holds 20000 members at most".into()));
    }
    let mut admins = held.map(|h| h.admins.clone()).unwrap_or_default();
    if let Some(a) = c.admins {
        if !is_owner {
            return Err(Error::NotAllowed(
                "only the owner says who may change the member list",
            ));
        }
        admins = a;
    }
    admins.retain(|id, _| members.contains_key(id));
    let version = held.map_or(1, |h| h.version + 1);
    if !is_owner && version > VERSION_MOST {
        return Err(Error::NotAllowed(
            "the list's version is at its ceiling: only the owner can go on",
        ));
    }
    let all = sorted(&members.values().cloned().collect::<Vec<_>>());
    let list = MemberList::sign(
        keys, &s.room, version, epoch, epoch_at, policy, &all, &out, &admins,
    );
    let mut ring = s.keys.clone();
    if let Some((e, k)) = &new_key {
        ring.insert(*e, k.clone());
    }
    let epochs: Vec<(i64, u64)> = ring.iter().map(|(e, k)| (*e, k.at)).collect();
    let mut boxes = vec![];
    let mut seal = |member: &str, e: i64| -> Result<(), Error> {
        let sealed = seal_box(keys, member, &s.room, e, &ring[&e], None)?;
        boxes.push(MemberBox {
            id: crypto::id_of(&hex::decode(member).unwrap_or_default()),
            epoch: e,
            sealed,
        });
        Ok(())
    };
    if new_key.is_some() {
        if !is_owner {
            seal(owner, epoch)?;
        }
        for m in all.iter().filter(|m| m.id != me) {
            seal(&m.key, epoch)?;
        }
    }
    for m in added.iter().filter(|m| m.id != me) {
        for e in owed_epochs(
            policy,
            m.join_epoch,
            m.joined_at,
            &epochs,
            admins.contains_key(&m.id),
        ) {
            if new_key.is_none() || e != epoch {
                seal(&m.key, e)?;
            }
        }
    }
    Ok(MembersUpdate {
        pages: list.pages(&all),
        list,
        members: all,
        issuer: keys.public_hex(),
        boxes,
        added,
        removed: out,
        new_key,
    })
}

/// The boxes `keys` owes `member` now, besides those in `have`, as the held list's policy says.
pub fn boxes_owed(
    s: &MembersState,
    keys: &Keys,
    member: &Member,
    have: &HashSet<i64>,
) -> Vec<MemberBox> {
    let Some(l) = &s.list else { return vec![] };
    owed_epochs(
        l.policy,
        member.join_epoch,
        member.joined_at,
        &s.epochs(),
        l.may_manage(&member.id, &s.owner),
    )
    .into_iter()
    .filter(|e| !have.contains(e))
    .filter_map(|e| {
        let sealed = seal_box(keys, &member.key, &s.room, e, &s.keys[&e], None).ok()?;
        Some(MemberBox {
            id: member.id.clone(),
            epoch: e,
            sealed,
        })
    })
    .collect()
}
