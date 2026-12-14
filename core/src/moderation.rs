//! Moderation (`PROTOCOL.md`, "Moderation"): who may act on whom by the roster held, and what a reader keeps of the
//! signed packets that hide a message for review (`hide`), time a member out (`tmo`), ban without signing the roster
//! (`ban`) and say where reports go (`rkeys`). The chat ([crate::chat::SpaceChat]) says and hears them.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{json, Value};

use crate::chat::{open_signed, Message};
use crate::crypto::{self, Keys};
use crate::groups::is_channel_id;
use crate::pins::is_message_id;
use crate::roster::{Perm, Roster};
use crate::text::{self, is_hex, is_id, time_of};
use crate::Error;

/// A timeout that lasts until it is lifted: 2^53 − 1.
pub const TIMEOUT_FOREVER: u64 = 9_007_199_254_740_991;
/// The most signers whose hide switches are kept on one message.
pub const HIDE_SIGNERS_MOST: usize = 20;
/// The most messages whose hide switches are kept.
pub const HIDE_MESSAGES_MOST: usize = 5000;
/// The most `tmo` (or `ban`) packets kept for one member and scope.
pub const MOD_PACKETS_MOST: usize = 64;
/// The most members (and scopes) whose `tmo` or `ban` packets are kept.
pub const MOD_MEMBERS_MOST: usize = 10_000;
/// The most messages kept aside because their writer was timed out when they wrote them.
pub const TIMED_OUT_ASIDE_MOST: usize = 1000;
/// The most keys reports go to.
pub const REPORT_KEYS_MOST: usize = 8;
/// The most signers whose report key lists are kept.
const REPORT_KEY_SIGNERS_MOST: usize = 64;
/// The most reports a library sends in a minute, in one space.
pub const REPORTS_PER_MINUTE: usize = 10;
/// The most reports a receiver keeps (one for each reporter and target).
pub const REPORTS_KEPT_MOST: usize = 5000;
/// The most characters of a reason given with a timeout or a ban.
pub const REASON_MOST: usize = 200;
/// The most characters of a report's note.
pub const NOTE_MOST: usize = 500;
/// What a report may say is wrong.
pub const REPORT_REASONS: [&str; 5] = ["spam", "abuse", "scam", "impersonation", "other"];
/// The category a message hidden by a moderator is held under ([crate::automod::Verdict::reasons]).
pub const MODERATOR_CATEGORY: &str = "moderator";

fn is_key(s: &str) -> bool {
    is_hex(s, 66) && (s.starts_with("02") || s.starts_with("03"))
}

// --- who may ---------------------------------------------------------------------------------------------------------

/// Whether `by` may delete a message `writer` wrote: its writer, the owner, or one above the writer who manages messages.
pub fn may_delete_by(r: &Roster, by: &str, writer: &str) -> bool {
    by == writer || r.is_owner(by) || (r.can(by, Perm::ManageMessages) && r.outranks(by, writer))
}

/// Whether `by` may hide a message `writer` wrote for review: as deleting, never one's own.
pub fn may_hide_by(r: &Roster, by: &str, writer: &str) -> bool {
    by != writer && (r.is_owner(by) || (r.can(by, Perm::ManageMessages) && r.outranks(by, writer)))
}

/// Whether `by` may time `to` out: the owner, or one above them who may mute others.
pub fn may_timeout_by(r: &Roster, by: &str, to: &str) -> bool {
    by != to
        && !r.is_owner(to)
        && (r.is_owner(by) || (r.can(by, Perm::MuteOthers) && r.outranks(by, to)))
}

/// Whether `by` may ban `to`: the owner, or one above them who may ban. Judged by the roster's own bans alone (not by
/// `ban` packets), so that two `ban` packets never decide each other.
pub fn may_ban_by(r: &Roster, by: &str, to: &str) -> bool {
    if by == to || r.is_owner(to) {
        return false;
    }
    if r.is_owner(by) {
        return true;
    }
    r.has_owner()
        && !r.banned.contains(by)
        && r.role_of(by).perms.contains(&Perm::Ban)
        && r.outranks(by, to)
}

/// Whether `by` may put `to` out of a room open to anyone with its link: one above them who may remove members.
pub fn may_remove_by(r: &Roster, by: &str, to: &str) -> bool {
    r.can(by, Perm::RemoveMembers) && r.outranks(by, to)
}

/// Whether `by` may give `to` role `role`: the owner or an admin; admin only the owner gives; nobody changes the owner's.
pub fn may_set_role_by(r: &Roster, by: &str, to: &str, role: &str) -> bool {
    if !r.can_manage(by) || r.is_owner(to) {
        return false;
    }
    role != crate::roster::Role::ADMIN || r.is_owner(by)
}

/// Whether `by` may say where reports go: the owner, or an admin.
pub fn may_set_report_keys_by(r: &Roster, by: &str) -> bool {
    r.can_manage(by)
}

// --- what a reader keeps ---------------------------------------------------------------------------------------------

/// Whether `a` comes after `b`: later, or as late and its packet's text sorts last (by bytes, which is by scalar values).
pub fn later(a: (u64, &str), b: (u64, &str)) -> bool {
    a.0 > b.0 || (a.0 == b.0 && a.1 > b.1)
}

/// Values by key, the one put in longest ago first: what the books below keep, and drop from the front.
#[derive(Clone, Debug)]
pub(crate) struct Recent<V> {
    by_key: HashMap<String, (u64, V)>,
    order: BTreeMap<u64, String>,
    count: u64,
}

impl<V> Default for Recent<V> {
    fn default() -> Self {
        Recent {
            by_key: HashMap::new(),
            order: BTreeMap::new(),
            count: 0,
        }
    }
}

impl<V> Recent<V> {
    pub(crate) fn get(&self, key: &str) -> Option<&V> {
        self.by_key.get(key).map(|(_, v)| v)
    }

    pub(crate) fn contains(&self, key: &str) -> bool {
        self.by_key.contains_key(key)
    }

    pub(crate) fn remove(&mut self, key: &str) -> Option<V> {
        let (n, v) = self.by_key.remove(key)?;
        self.order.remove(&n);
        Some(v)
    }

    /// Puts `v` under `key` at the back, then drops from the front down to `most`.
    pub(crate) fn put(&mut self, key: &str, v: V, most: usize) {
        self.remove(key);
        self.count += 1;
        self.order.insert(self.count, key.to_string());
        self.by_key.insert(key.to_string(), (self.count, v));
        while self.by_key.len() > most {
            let Some((_, k)) = self.order.pop_first() else {
                break;
            };
            self.by_key.remove(&k);
        }
    }

    /// The keys, the one put in longest ago first.
    pub(crate) fn keys(&self) -> Vec<String> {
        self.order.values().cloned().collect()
    }

    /// The values, the one put in longest ago first.
    pub(crate) fn values(&self) -> impl Iterator<Item = &V> {
        self.order.values().filter_map(|k| self.get(k))
    }
}

/// A signed switch hiding message `id` for review (`on`), or showing it again.
#[derive(Clone, Debug, PartialEq)]
pub struct HideSwitch {
    pub id: String,
    pub by: String,
    pub on: bool,
    pub at: u64,
    pub packet: String,
}

/// A signed timeout of member `to`, in channel `ch` (or everywhere, `None`), until `until` (0: lifted).
#[derive(Clone, Debug, PartialEq)]
pub struct Timeout {
    pub to: String,
    pub ch: Option<String>,
    pub until: u64,
    pub at: u64,
    pub by: String,
    pub reason: Option<String>,
    pub packet: String,
}

/// A signed ban of member `to` (`on`), or its lifting, by one who may ban but may not sign the roster.
#[derive(Clone, Debug, PartialEq)]
pub struct BanSwitch {
    pub to: String,
    pub on: bool,
    pub at: u64,
    pub by: String,
    pub reason: Option<String>,
    pub packet: String,
}

/// A signed list of the keys reports go to.
#[derive(Clone, Debug, PartialEq)]
pub struct ReportKeys {
    pub keys: Vec<String>,
    pub at: u64,
    pub by: String,
    pub packet: String,
}

/// The hide switches kept: for each message and signer, the newest.
#[derive(Clone, Debug, Default)]
pub struct HideBook {
    messages: Recent<Vec<HideSwitch>>,
}

impl HideBook {
    /// Keeps `s` where it is the newest of its signer's on its message. Answers whether it was kept.
    pub fn take(&mut self, s: HideSwitch) -> bool {
        let mut of = self.messages.get(&s.id).cloned().unwrap_or_default();
        if let Some(i) = of.iter().position(|h| h.by == s.by) {
            if !later((s.at, &s.packet), (of[i].at, &of[i].packet)) {
                return false;
            }
            of.remove(i);
        }
        let id = s.id.clone();
        of.push(s);
        while of.len() > HIDE_SIGNERS_MOST {
            of.remove(0);
        }
        self.messages.put(&id, of, HIDE_MESSAGES_MOST);
        true
    }

    /// The switches kept on message `id`, the signer heard from longest ago first.
    pub fn of(&self, id: &str) -> &[HideSwitch] {
        self.messages.get(id).map_or(&[], Vec::as_slice)
    }

    /// The messages with switches kept.
    pub fn ids(&self) -> Vec<String> {
        self.messages.keys()
    }

    /// The newest switch on message `id` (by `writer`) that counts by `r`; `None` where none does.
    pub fn current(&self, r: &Roster, id: &str, writer: &str) -> Option<&HideSwitch> {
        let mut best: Option<&HideSwitch> = None;
        for s in self.of(id) {
            if may_hide_by(r, &s.by, writer)
                && best.is_none_or(|b| later((s.at, &s.packet), (b.at, &b.packet)))
            {
                best = Some(s);
            }
        }
        best
    }
}

/// What a `tmo` or a `ban` packet has: when, and its text.
trait Signed {
    fn at(&self) -> u64;
    fn packet(&self) -> &str;
}

impl Signed for Timeout {
    fn at(&self) -> u64 {
        self.at
    }
    fn packet(&self) -> &str {
        &self.packet
    }
}

impl Signed for BanSwitch {
    fn at(&self) -> u64 {
        self.at
    }
    fn packet(&self) -> &str {
        &self.packet
    }
}

/// Signed packets about members kept in lots, one lot for each member and scope (`tmo`: member and channel; `ban`:
/// member), the oldest heard going first: what counts at a time is the latest that counts no later than it.
#[derive(Clone, Debug)]
struct Lots<T> {
    lots: Recent<Vec<T>>,
}

impl<T> Default for Lots<T> {
    fn default() -> Self {
        Lots {
            lots: Recent::default(),
        }
    }
}

impl<T: Signed + Clone> Lots<T> {
    fn take(&mut self, key: &str, x: T) -> bool {
        let mut lot = self.lots.get(key).cloned().unwrap_or_default();
        if lot.iter().any(|y| y.packet() == x.packet()) {
            return false;
        }
        lot.push(x);
        while lot.len() > MOD_PACKETS_MOST {
            lot.remove(0);
        }
        self.lots.put(key, lot, MOD_MEMBERS_MOST);
        true
    }

    fn of(&self, key: &str) -> &[T] {
        self.lots.get(key).map_or(&[], Vec::as_slice)
    }

    fn all(&self) -> Vec<&T> {
        self.lots.values().flatten().collect()
    }

    /// The latest of `key`'s lot no later than `at` for which `counts` holds.
    fn latest(&self, key: &str, at: u64, counts: impl Fn(&T) -> bool) -> Option<&T> {
        let mut best: Option<&T> = None;
        for x in self.of(key) {
            if x.at() <= at
                && counts(x)
                && best.is_none_or(|b| later((x.at(), x.packet()), (b.at(), b.packet())))
            {
                best = Some(x);
            }
        }
        best
    }

    /// The newest of `key`'s lot, counted or not.
    fn newest(&self, key: &str) -> Option<&T> {
        self.latest(key, u64::MAX, |_| true)
    }
}

fn scope_key(to: &str, ch: Option<&str>) -> String {
    format!("{to}|{}", ch.unwrap_or(""))
}

/// The timeouts kept.
#[derive(Clone, Debug, Default)]
pub struct TimeoutBook {
    lots: Lots<Timeout>,
}

impl TimeoutBook {
    pub fn take(&mut self, t: Timeout) -> bool {
        let key = scope_key(&t.to, t.ch.as_deref());
        self.lots.take(&key, t)
    }

    /// Every timeout kept, to hand on.
    pub fn all(&self) -> Vec<&Timeout> {
        self.lots.all()
    }

    /// Every timeout kept of member `to` in scope `ch`.
    pub fn of(&self, to: &str, ch: Option<&str>) -> &[Timeout] {
        self.lots.of(&scope_key(to, ch))
    }

    /// The timeout of scope `ch` that holds `to` at time `at` by `r`.
    fn within(&self, r: &Roster, to: &str, ch: Option<&str>, at: u64) -> Option<&Timeout> {
        self.lots
            .latest(&scope_key(to, ch), at, |x| may_timeout_by(r, &x.by, to))
            .filter(|t| t.until > at)
    }

    /// The timeout that holds `to` at time `at` in channel `ch` (`None`: the group's own room, or a space with no
    /// channels): one of the whole group, or one of that channel. `None` where neither does.
    pub fn at(&self, r: &Roster, to: &str, ch: Option<&str>, at: u64) -> Option<&Timeout> {
        let all = self.within(r, to, None, at);
        let one = ch.and_then(|ch| self.within(r, to, Some(ch), at));
        match (all, one) {
            (None, one) => one,
            (all, None) => all,
            (Some(all), Some(one)) => Some(if one.until > all.until { one } else { all }),
        }
    }

    /// The newest timeout of `to` in scope `ch` (lifted or not), for stamping the next.
    pub fn newest(&self, to: &str, ch: Option<&str>) -> Option<&Timeout> {
        self.lots.newest(&scope_key(to, ch))
    }

    /// The members with timeouts kept.
    pub fn members(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = vec![];
        for t in self.all() {
            if seen.insert(t.to.clone()) {
                out.push(t.to.clone());
            }
        }
        out
    }
}

/// The `ban` packets kept.
#[derive(Clone, Debug, Default)]
pub struct BanBook {
    lots: Lots<BanSwitch>,
}

impl BanBook {
    pub fn take(&mut self, b: BanSwitch) -> bool {
        let key = b.to.clone();
        self.lots.take(&key, b)
    }

    pub fn all(&self) -> Vec<&BanSwitch> {
        self.lots.all()
    }

    /// The `ban` packet that bans `to` by `r`: the latest that counts, where it says so.
    pub fn current(&self, r: &Roster, to: &str) -> Option<&BanSwitch> {
        self.lots
            .latest(to, u64::MAX, |x| may_ban_by(r, &x.by, to))
            .filter(|b| b.on)
    }

    pub fn newest(&self, to: &str) -> Option<&BanSwitch> {
        self.lots.newest(to)
    }

    /// Everyone banned by a `ban` packet that counts by `r`.
    pub fn banned(&self, r: &Roster) -> BTreeSet<String> {
        let to: BTreeSet<&str> = self.all().iter().map(|b| b.to.as_str()).collect();
        to.into_iter()
            .filter(|to| self.current(r, to).is_some())
            .map(String::from)
            .collect()
    }
}

/// The report key lists kept: each signer's newest.
#[derive(Clone, Debug, Default)]
pub struct ReportKeysBook {
    lists: Recent<ReportKeys>,
}

impl ReportKeysBook {
    pub fn take(&mut self, l: ReportKeys) -> bool {
        if let Some(had) = self.lists.get(&l.by) {
            if !later((l.at, &l.packet), (had.at, &had.packet)) {
                return false;
            }
        }
        let by = l.by.clone();
        self.lists.put(&by, l, REPORT_KEY_SIGNERS_MOST);
        true
    }

    /// The newest list from one who may say where reports go.
    pub fn current(&self, r: &Roster) -> Option<&ReportKeys> {
        let mut best: Option<&ReportKeys> = None;
        for l in self.lists.values() {
            if may_set_report_keys_by(r, &l.by)
                && best.is_none_or(|b| later((l.at, &l.packet), (b.at, &b.packet)))
            {
                best = Some(l);
            }
        }
        best
    }
}

// --- reading the packets ---------------------------------------------------------------------------------------------

/// A reason as written: a string, trimmed and cut to `most` ([REASON_MOST]); `None` for anything else or empty.
pub fn reason_of(v: Option<&Value>, most: usize) -> Option<String> {
    let s = text::cut(v?.as_str()?, most);
    (!s.is_empty()).then_some(s)
}

/// A list of report keys: 0 to [REPORT_KEYS_MOST] keys (66 lowercase hex), each once; `None` for anything else.
pub fn report_keys_of(v: &Value) -> Option<Vec<String>> {
    let a = v.as_array().filter(|a| a.len() <= REPORT_KEYS_MOST)?;
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for x in a {
        let k = x.as_str().filter(|k| is_key(k))?;
        if !seen.insert(k) {
            return None;
        }
        out.push(k.to_string());
    }
    Some(out)
}

// --- reports ---------------------------------------------------------------------------------------------------------

/// What a report is about: one message, or one member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReportTarget {
    Message(String),
    Member(String),
}

/// A report as its receiver reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// The reporter's id, and key (66 hex).
    pub from: String,
    pub from_key: String,
    /// The space's chat room, and the channel, where it was said in one.
    pub room: String,
    pub channel: Option<String>,
    pub target: ReportTarget,
    /// One of [REPORT_REASONS].
    pub reason: String,
    pub note: Option<String>,
    /// What the message said, signed by its writer ([verify_evidence]); `None` where none was sent.
    pub evidence: Option<String>,
    pub at: u64,
}

/// What evidence shows, checked: the message's writer, its id and its words as last edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub from: String,
    pub id: String,
    pub text: String,
}

fn report_key(mine: &Keys, theirs: &[u8]) -> Result<[u8; 32], Error> {
    Ok(crypto::derive(
        &crypto::conversation_key(mine, theirs)?,
        "uplink report",
    ))
}

/// A report: the reporter's key (33 bytes), then `json` sealed to `to` (66 hex). Sent to `to`'s name on the hub.
pub fn seal_report(from: &Keys, to: &str, json: &Value) -> Result<Vec<u8>, Error> {
    let key = report_key(from, &hex::decode(to).map_err(|_| Error::BadKey)?)?;
    let mut out = from.public().to_vec();
    out.extend(crypto::seal(&key, json.to_string().as_bytes())?);
    Ok(out)
}

/// The evidence for a message: its signed packet, and its latest signed edit where it has one, as a JSON list of their
/// texts. `None` for a message that isn't signed.
pub fn evidence_of(m: &Message) -> Option<String> {
    let p = m.packet.as_ref()?;
    Some(
        match &m.edit_packet {
            Some(e) => json!([p, e]),
            None => json!([p]),
        }
        .to_string(),
    )
}

/// Checks evidence ([evidence_of]) for a message said in `room`: its packet signed by its writer, and its edit, where
/// there is one, by the same writer of the same message. `None` where it doesn't check out.
pub fn verify_evidence(text: &str, room: &str) -> Option<Evidence> {
    let v = text::read_json(text)?;
    let all: Vec<&str> = v
        .as_array()
        .filter(|a| (1..=2).contains(&a.len()))?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    let (msg, writer) = open_signed(all[0], "msg", room)?;
    if !is_message_id(&msg["id"]) {
        return None;
    }
    let id = msg["id"].as_str()?.to_string();
    let mut words = msg["x"].as_str().unwrap_or("").to_string();
    if let Some(e) = all.get(1) {
        let (ed, by) = open_signed(e, "edit", room)?;
        if by != writer || ed["id"].as_str() != Some(id.as_str()) {
            return None;
        }
        words = ed["x"].as_str()?.to_string();
    }
    Some(Evidence {
        from: writer,
        id,
        text: words,
    })
}

/// The report in a packet the hub handed `me` from `from`; `None` where it isn't one.
pub fn open_report(me: &Keys, from: &str, payload: &[u8]) -> Option<Report> {
    if payload.len() < 33 + 28 {
        return None;
    }
    let by = &payload[..33];
    let by_hex = hex::encode(by);
    if !is_key(&by_hex) || crypto::id_of(by) != from {
        return None;
    }
    let clear = crypto::open(&report_key(me, by).ok()?, &payload[33..])?;
    let j = text::read_json(std::str::from_utf8(&clear).ok()?)?;
    report_of(&j, from, &by_hex)
}

/// A report's JSON, read: `None` where it isn't one.
pub fn report_of(j: &Value, from: &str, from_key: &str) -> Option<Report> {
    let o = j.as_object()?;
    if j["t"] != "report" {
        return None;
    }
    let room = o.get("rm")?.as_str().filter(|r| is_hex(r, 32))?;
    let at = time_of(o.get("at"))?;
    let tg = o.get("tg")?.as_object()?;
    let target = match (tg.get("m"), tg.get("u")) {
        (Some(m), None) if is_message_id(m) => ReportTarget::Message(m.as_str()?.into()),
        (None, Some(u)) if u.as_str().is_some_and(is_id) => {
            ReportTarget::Member(u.as_str()?.into())
        }
        _ => return None,
    };
    let channel = match o.get("ch") {
        None => None,
        Some(c) => Some(c.as_str().filter(|c| is_channel_id(c))?.to_string()),
    };
    let reason = o
        .get("r")
        .and_then(Value::as_str)
        .filter(|r| REPORT_REASONS.contains(r))
        .unwrap_or("other");
    Some(Report {
        from: from.into(),
        from_key: from_key.into(),
        room: room.into(),
        channel,
        target,
        reason: reason.into(),
        note: reason_of(o.get("nt"), NOTE_MOST),
        evidence: o.get("ev").and_then(Value::as_str).map(String::from),
        at,
    })
}

/// The key a receiver keeps one report under: its reporter and its target.
pub fn report_dedupe_key(r: &Report) -> String {
    let tg = match &r.target {
        ReportTarget::Message(m) => format!("m:{m}"),
        ReportTarget::Member(u) => format!("u:{u}"),
    };
    format!("{}|{}|{tg}", r.from, r.room)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::space::Space;

    fn vectors() -> Value {
        serde_json::from_str(include_str!("../../vectors/moderation.json")).unwrap()
    }

    #[test]
    fn the_vectors_who_may_do_what_to_whom() {
        let v = vectors();
        let space = Space::from_link(v["link"].as_str().unwrap()).unwrap();
        let r = Roster::from_json(&v["mayRoster"]).unwrap();
        assert!(r.trusted_in(&space.owner, &space.chat_room()));
        let id = |n: &Value| {
            v["keys"][n.as_str().unwrap()]["id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        for row in v["may"].as_array().unwrap() {
            let (a, t) = (id(&row["actor"]), id(&row["target"]));
            let at = format!("{} → {}", row["actor"], row["target"]);
            assert_eq!(
                json!(may_delete_by(&r, &a, &t)),
                row["delete"],
                "delete: {at}"
            );
            assert_eq!(json!(may_hide_by(&r, &a, &t)), row["hide"], "hide: {at}");
            assert_eq!(
                json!(may_timeout_by(&r, &a, &t)),
                row["timeout"],
                "timeout: {at}"
            );
            assert_eq!(json!(may_ban_by(&r, &a, &t)), row["ban"], "ban: {at}");
            assert_eq!(
                json!(may_remove_by(&r, &a, &t)),
                row["remove"],
                "remove: {at}"
            );
            for (role, may) in row["setRole"].as_object().unwrap() {
                assert_eq!(
                    &json!(may_set_role_by(&r, &a, &t, role)),
                    may,
                    "{role}: {at}"
                );
            }
        }
    }

    fn report_json(r: &Report) -> Value {
        let target = match &r.target {
            ReportTarget::Message(m) => json!({"message": m}),
            ReportTarget::Member(u) => json!({"member": u}),
        };
        json!({"from": r.from, "fromKey": r.from_key, "room": r.room, "channel": r.channel, "target": target,
            "reason": r.reason, "note": r.note, "evidence": r.evidence, "at": r.at})
    }

    #[test]
    fn the_vectors_evidence_and_reports() {
        let v = vectors();
        for e in v["evidence"].as_array().unwrap() {
            let got = verify_evidence(e["text"].as_str().unwrap(), e["room"].as_str().unwrap())
                .map(|x| json!({"from": x.from, "id": x.id, "text": x.text}));
            assert_eq!(got.unwrap_or(Value::Null), e["reads"], "{}", e["about"]);
        }
        let keys = |n: &str| Keys::from_hex(v["keys"][n]["scalar"].as_str().unwrap()).unwrap();
        let (owner, admin) = (keys("owner"), keys("admin"));
        let member = v["keys"]["member"]["id"].as_str().unwrap();
        let sealed = hex::decode(v["reports"]["sealed"].as_str().unwrap()).unwrap();
        let opened = open_report(&owner, member, &sealed).expect("opens for the owner");
        assert_eq!(report_json(&opened), v["reports"]["opened"]);
        assert!(
            open_report(&admin, member, &sealed).is_none(),
            "for its key alone"
        );
        assert!(
            open_report(&owner, &admin.id(), &sealed).is_none(),
            "from whoever sealed it"
        );
        let key = v["keys"]["member"]["key"].as_str().unwrap();
        for r in v["reports"]["reads"].as_array().unwrap() {
            let read = report_of(&r["json"], member, key);
            assert_eq!(json!(read.is_some()), r["reads"], "{}", r["about"]);
            if let Some(read) = read {
                assert_eq!(json!(read.reason), r["reason"], "{}", r["about"]);
            }
        }
        // Sealed here, opened there.
        let again = seal_report(
            &admin,
            &owner.public_hex(),
            &v["reports"]["reads"][0]["json"],
        )
        .unwrap();
        assert_eq!(
            open_report(&owner, &admin.id(), &again).unwrap().reason,
            "scam"
        );
    }

    #[test]
    fn a_new_spaces_moderators_may_ban_and_report_keys_are_read_strictly() {
        let owner = Keys::generate();
        let r = Roster::first_in(
            &owner.public_hex(),
            crate::space::SpaceKind::Text,
            &"ab".repeat(16),
        );
        assert!(r
            .role_by_id(crate::roster::Role::MODERATOR)
            .unwrap()
            .perms
            .contains(&Perm::Ban));
        assert!(
            !crate::roster::Role::defaults_for(crate::space::SpaceKind::Text)[1]
                .perms
                .contains(&Perm::Ban)
        );
        let k = owner.public_hex();
        assert_eq!(report_keys_of(&json!([k])), Some(vec![k.clone()]));
        assert!(report_keys_of(&json!([k, k])).is_none());
        assert!(report_keys_of(&json!(["ab"])).is_none());
        assert!(report_keys_of(&json!((0..9)
            .map(|_| Keys::generate().public_hex())
            .collect::<Vec<_>>()))
        .is_none());
        assert_eq!(
            reason_of(Some(&json!("  spam  ")), REASON_MOST).as_deref(),
            Some("spam")
        );
        assert_eq!(reason_of(Some(&json!("   ")), REASON_MOST), None);
        assert_eq!(reason_of(Some(&json!(3)), REASON_MOST), None);
    }
}
