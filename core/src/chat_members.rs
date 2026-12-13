//! A members-only space's chat ([crate::members]): sealing under epoch keys, reading the list, its pages and boxes,
//! asking for what is missing, and the admin's side. As `js/src/chat.ts`. A child of [super], for the chat's state.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use super::{now_ms, ChatEvent, SpaceChat, State, ANSWERS_IN, ANSWERS_MOST, PRESENT_MOST};
use crate::crypto::{self, Keys};
use crate::hub::{Hub, HubEvent};
use crate::members::{
    self, boxes_owed, open_box, open_invite, owed_epochs, plan_update, seal_invite, HistoryPolicy,
    Member, MemberBox, MemberList, MembersChange, MembersState, MembersUpdate, BOXES_AT_ONCE,
    DAY_MS, INVITE_BOXES_MOST,
};
use crate::space::Space;
use crate::text::{int_in, VERSION_MOST};
use crate::Error;

/// What is said in a members-only room under the seed's key (epoch 0), about the list. Nothing else is read there, and
/// none of these anywhere else.
pub(super) const MEMBER_KINDS: [&str; 5] = ["members", "mpage", "mkeys", "mkeys?", "members?"];
const STALLED_MOST: usize = 1000;
const ASK_AGAIN: Duration = Duration::from_secs(10);

pub(super) fn about_members(kind: &str) -> bool {
    MEMBER_KINDS.contains(&kind)
}

/// What a chat holds of a members-only space.
pub(super) struct ChatMembers {
    pub(super) st: MembersState,
    pub(super) relay_checks: bool,
    /// In a channel of a members-only group, its id: its keys are made from the group's ([crate::groups::channel_epoch_key]),
    /// and nothing is read under epoch 0, where the group's list is said in the group's room.
    pub(super) channel: Option<String>,
    stalled: VecDeque<(String, Vec<u8>)>,
    asked_keys: Option<Instant>,
    asked_list: Option<Instant>,
    answered: HashMap<String, Vec<Instant>>,
}

impl ChatMembers {
    pub(super) fn new(st: MembersState, channel: Option<String>) -> Self {
        ChatMembers {
            st,
            relay_checks: false,
            channel,
            stalled: VecDeque::new(),
            asked_keys: None,
            asked_list: None,
            answered: HashMap::new(),
        }
    }

    /// `clear` sealed for the room: about the list under the seed's key, anything else under the newest epoch held.
    pub(super) fn seal(
        &self,
        seed_key: &[u8; 32],
        clear: &[u8],
        about: bool,
    ) -> Result<Vec<u8>, Error> {
        if about {
            return members::seal_frame(0, seed_key, clear, None);
        }
        let e = self.st.newest_key();
        let Some(k) = self.key(e) else {
            return Err(Error::NotAllowed(
                "this install holds no key of this members-only space yet",
            ));
        };
        // A list naming a newer epoch has come, its key not yet: what is said now would be read by whoever it removed.
        if self.st.list.as_ref().is_some_and(|l| e < l.epoch) {
            return Err(Error::NotAllowed(
                "this install holds no key of the space's newest epoch yet",
            ));
        }
        members::seal_frame(e, &k, clear, None)
    }

    /// Epoch `e`'s key here: the list's, or in a channel, made from its group's for this channel.
    pub(super) fn key(&self, e: i64) -> Option<[u8; 32]> {
        let k = self.st.keys.get(&e)?;
        Some(match &self.channel {
            Some(id) => crate::groups::channel_epoch_key(&k.key, id),
            None => k.key,
        })
    }

    /// What waited for keys not here yet, to read now.
    pub(super) fn take_stalled(&mut self) -> Vec<(String, Vec<u8>)> {
        self.stalled.drain(..).collect()
    }

    /// A frame's epoch and what it holds (`None` where it doesn't open); where its epoch's key isn't here, keeps it and
    /// answers `true` last.
    pub(super) fn open(
        &mut self,
        seed_key: &[u8; 32],
        from: &str,
        payload: &[u8],
    ) -> (i64, Option<Vec<u8>>, bool) {
        let Some(e) = members::frame_epoch(payload) else {
            return (-1, None, false);
        };
        if e == 0 {
            // In a channel, nothing: what is about the list is said in the group's room.
            if self.channel.is_some() {
                return (0, None, false);
            }
            return (0, members::open_frame(seed_key, payload), false);
        }
        match self.key(e) {
            Some(k) => (e, members::open_frame(&k, payload), false),
            None => {
                self.stalled.push_back((from.to_string(), payload.to_vec()));
                if self.stalled.len() > STALLED_MOST {
                    self.stalled.pop_front();
                }
                (e, None, true)
            }
        }
    }

    /// Whether the list held says `me` is out.
    fn out_of_list(&self, me: &str) -> bool {
        let Some(l) = &self.st.list else { return false };
        match self.st.admits(me) {
            Some(true) => false,
            known => l.out.iter().any(|o| o == me) || known.is_some(),
        }
    }

    /// As the chat's `may_answer`, for asking for keys or the list.
    fn may_answer(&mut self, asker: &str) -> bool {
        let now = Instant::now();
        if !self.answered.contains_key(asker) && self.answered.len() >= PRESENT_MOST {
            return false;
        }
        let times = self.answered.entry(asker.into()).or_default();
        times.retain(|t| now - *t < ANSWERS_IN);
        if times.len() >= ANSWERS_MOST {
            return false;
        }
        times.push(now);
        true
    }
}

/// An invite to a members-only space ([SpaceChat::read_invite]): open it with [SpaceChat::open_with] and its
/// `members`.
#[derive(Clone, Debug)]
pub struct Invite {
    pub space: Space,
    /// Who sent it (their name), and their public key.
    pub from: String,
    pub from_key: String,
    pub members: MembersState,
}

enum After {
    Emit(MemberList),
    AskMembers,
    SayBoxes(String, Vec<MemberBox>, String),
    SayList(MemberList, Vec<Value>, String),
}

impl SpaceChat {
    /// Whether the hub said it lets only the list's members into this room.
    pub fn relay_checks_members(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .mo
            .as_ref()
            .is_some_and(|m| m.relay_checks)
    }

    /// The member list believed; `None` in a space that isn't members-only, or before one has come.
    pub fn member_list(&self) -> Option<MemberList> {
        self.state
            .lock()
            .unwrap()
            .mo
            .as_ref()
            .and_then(|m| m.st.list.clone())
    }

    /// The members, where the whole list is here.
    pub fn members(&self) -> Option<Vec<Member>> {
        self.state
            .lock()
            .unwrap()
            .mo
            .as_ref()
            .and_then(|m| m.st.member_list())
    }

    /// What this install holds of a members-only space, to keep between runs and pass back to [SpaceChat::open_with]
    /// ([MembersState::from_json]). It holds the space's keys: keep it as safe as the install's own key.
    pub fn members_state(&self) -> Option<Value> {
        self.state
            .lock()
            .unwrap()
            .mo
            .as_ref()
            .map(|m| m.st.to_json())
    }

    /// Lets in those whose public keys (66 hex) these are, as one signed update, and sends each an invite.
    pub fn add_members(&self, keys: &[String]) -> Result<MemberList, Error> {
        self.update_members(MembersChange {
            add: keys.to_vec(),
            ..Default::default()
        })
    }

    /// Lets in the one whose public key this is, and sends them an invite.
    pub fn add_member(&self, key: &str) -> Result<MemberList, Error> {
        self.add_members(&[key.to_string()])
    }

    /// Puts these (ids) out, as one signed update, and starts a new epoch whose key only those left are given.
    pub fn remove_members(&self, ids: &[String]) -> Result<MemberList, Error> {
        self.update_members(MembersChange {
            remove: ids.to_vec(),
            ..Default::default()
        })
    }

    /// Puts `id` out of a members-only space for good: they read nothing said from now on.
    pub fn remove_member(&self, id: &str) -> Result<MemberList, Error> {
        self.remove_members(&[id.to_string()])
    }

    /// Sets which old epochs whoever joins from now on is given.
    pub fn set_history_policy(&self, p: HistoryPolicy) -> Result<MemberList, Error> {
        self.update_members(MembersChange {
            policy: Some(p),
            ..Default::default()
        })
    }

    /// Starts a new epoch, its key given to every member.
    pub fn rotate_keys(&self) -> Result<MemberList, Error> {
        self.update_members(MembersChange {
            rotate: true,
            ..Default::default()
        })
    }

    /// Starts a new epoch where the policy is `lastDays` and the current one began `every` ([DAY_MS] where `None`) or
    /// more ago, so what ends that many days before someone joins is given to nobody new. Answers whether it did.
    pub fn tick(&self, now: u64, every: Option<u64>) -> Result<bool, Error> {
        let Some(l) = self.member_list() else {
            return Ok(false);
        };
        if !matches!(l.policy, HistoryPolicy::LastDays(_))
            || now.saturating_sub(l.epoch_at) < every.unwrap_or(DAY_MS)
        {
            return Ok(false);
        }
        self.rotate_keys().map(|_| true)
    }

    fn update_members(&self, mut change: MembersChange) -> Result<MemberList, Error> {
        // A channel's list is its group's.
        if let Some(g) = self.group() {
            return g.update_members(change);
        }
        let keys = self.hub.keys().clone();
        let u = {
            let mut g = self.state.lock().unwrap();
            let s = &mut *g;
            let Some(mo) = s.mo.as_mut() else {
                return Err(Error::Other("not a members-only space".into()));
            };
            if s.roster.is_owner(&s.me) && s.roster.room.is_some() {
                // The owner names the list's admins: the roster's.
                change.admins = Some(
                    s.roster
                        .admin_grants
                        .iter()
                        .filter(|(id, _)| s.roster.can_manage(id))
                        .map(|(id, g)| (id.clone(), g.clone()))
                        .collect(),
                );
            }
            let u = plan_update(&mo.st, &keys, change, now_ms())?;
            mo.st.apply(&u);
            u
        };
        self.say_list(&u.list, &u.pages, None)?;
        self.say_boxes(&u.issuer, &u.boxes, None)?;
        for m in &u.added {
            self.invite(m, &u);
        }
        if u.new_key.is_some() {
            self.follow_push_key();
        }
        let _ = self.events.send(ChatEvent::Members(u.list.clone()));
        self.share_members();
        Ok(u.list)
    }

    /// Says the list (kept) and its pages, and gives both to a hub that checks.
    fn say_list(&self, l: &MemberList, pages: &[Value], to: Option<&str>) -> Result<(), Error> {
        let with_to = |t: &str| {
            let mut j = Map::new();
            j.insert("t".into(), t.into());
            if let Some(to) = to {
                j.insert("to".into(), to.into());
            }
            j
        };
        let mut j = with_to("members");
        j.insert("l".into(), l.to_json());
        self.say(Value::Object(j), to.is_none(), to)?;
        for p in pages {
            let mut j = with_to("mpage");
            j.extend(p.as_object().cloned().unwrap_or_default());
            self.say(Value::Object(j), false, to)?;
        }
        if to.is_none() && self.relay_checks_members() {
            let room = self.room();
            let _ = self
                .hub
                .send_json(json!({"members": room, "l": l.to_json()}));
            for p in pages {
                let _ = self.hub.send_json(json!({"members": room, "p": p}));
            }
        }
        Ok(())
    }

    /// Says boxes a lot at a time: kept where there are few.
    fn say_boxes(&self, issuer: &str, boxes: &[MemberBox], to: Option<&str>) -> Result<(), Error> {
        let lots: Vec<&[MemberBox]> = boxes.chunks(BOXES_AT_ONCE).collect();
        for lot in &lots {
            let mut j = Map::new();
            j.insert("t".into(), "mkeys".into());
            if let Some(to) = to {
                j.insert("to".into(), to.into());
            }
            j.insert("k".into(), issuer.into());
            j.insert(
                "x".into(),
                lot.iter()
                    .map(|b| json!([b.id, b.epoch, b.sealed]))
                    .collect(),
            );
            self.say(Value::Object(j), to.is_none() && lots.len() <= 2, to)?;
        }
        Ok(())
    }

    /// Sends `m` an invite: the space, the list, their newest boxes.
    fn invite(&self, m: &Member, u: &MembersUpdate) {
        let mut mine: Vec<&MemberBox> = u.boxes.iter().filter(|b| b.id == m.id).collect();
        mine.sort_by(|a, b| b.epoch.cmp(&a.epoch));
        let x: Vec<Value> = mine
            .iter()
            .take(INVITE_BOXES_MOST)
            .map(|b| json!([b.epoch, b.sealed]))
            .collect();
        let j = json!({"t": "invite", "sp": self.space().to_invite_json(), "l": u.list.to_json(), "x": x});
        if let Ok(p) = seal_invite(self.hub.keys(), &m.key, &j) {
            let _ = self.hub.send_to(&m.id, &p);
        }
    }

    /// The invite in a packet the hub handed `keys` from `from`; `None` where it isn't one or doesn't check out: its
    /// list signed for its space, by whoever sealed it, who may sign the list.
    pub fn read_invite(keys: &Keys, from: &str, payload: &[u8]) -> Option<Invite> {
        let (o, by) = open_invite(keys, from, payload)?;
        if o["t"] != "invite" {
            return None;
        }
        let space = Space::from_invite_json(&o["sp"]).filter(|s| s.members_only)?;
        let l = MemberList::from_json(&o["l"])?;
        let room = space.chat_room();
        let mut st = MembersState::new(&space.owner, &room);
        if !l.may_manage(from, &space.owner) || !st.take_list(l) {
            return None;
        }
        for x in o["x"].as_array().into_iter().flatten() {
            let (Some(e), Some(b)) = (
                int_in(x.get(0), 1, VERSION_MOST)
                    .filter(|_| x.as_array().is_some_and(|a| a.len() == 2)),
                x.get(1).and_then(Value::as_str),
            ) else {
                continue;
            };
            if let Some(k) = open_box(keys, &by, &room, e, b) {
                st.keys.insert(e, k);
            }
        }
        Some(Invite {
            space,
            from: from.into(),
            from_key: by,
            members: st,
        })
    }

    /// Calls `f` with every invite `hub` hands over from now on, until the hub closes or the task is aborted.
    pub fn on_invite(
        hub: &Hub,
        f: impl Fn(Invite) + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let mut rx = hub.events();
        let keys = hub.keys().clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(HubEvent::Packet { from, payload }) => {
                        if let Some(i) = SpaceChat::read_invite(&keys, &from, &payload) {
                            f(i)
                        }
                    }
                    Ok(HubEvent::Closed { .. })
                    | Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    _ => {}
                }
            }
        })
    }

    /// Asks for what is missing: the whole list, and keys of epochs not held.
    pub(super) fn ask_members(&self) {
        let (no_members, no_keys) = {
            let s = self.state.lock().unwrap();
            let Some(mo) = s.mo.as_ref().filter(|mo| mo.channel.is_none()) else {
                return;
            };
            (
                mo.st.members.is_none(),
                mo.st
                    .list
                    .as_ref()
                    .is_none_or(|l| mo.st.newest_key() < l.epoch),
            )
        };
        if no_members {
            self.ask_list();
        }
        if no_keys {
            self.ask_keys(false);
        }
    }

    pub(super) fn ask_keys(&self, now: bool) {
        // A channel's keys are its group's: asked for there.
        if let Some(g) = self.group() {
            return g.ask_keys(now);
        }
        let have: Vec<i64> = {
            let mut s = self.state.lock().unwrap();
            let Some(mo) = s.mo.as_mut() else { return };
            if !now && mo.asked_keys.is_some_and(|t| t.elapsed() < ASK_AGAIN) {
                return;
            }
            mo.asked_keys = Some(Instant::now());
            mo.st.keys.keys().copied().collect()
        };
        let _ = self.say(json!({"t": "mkeys?", "h": have}), false, None);
    }

    fn ask_list(&self) {
        {
            let mut s = self.state.lock().unwrap();
            let Some(mo) = s.mo.as_mut() else { return };
            if mo.asked_list.is_some_and(|t| t.elapsed() < ASK_AGAIN) {
                return;
            }
            mo.asked_list = Some(Instant::now());
        }
        let _ = self.say(json!({"t": "members?"}), false, None);
    }

    pub(super) fn removed_from_list(&self) {
        let banned = {
            let s = self.state.lock().unwrap();
            s.roster.banned.contains(&s.me)
        };
        // Put out: no more pushes of the space to this device.
        if self.hub.info().push {
            let _ = self
                .hub
                .send_json(crate::push::unreg_frame(Some(&self.push_keys().scope)));
        }
        // Out of the group, out of every channel of it.
        for c in self.channel_chats() {
            c.removed_from_list();
        }
        let _ = self.events.send(ChatEvent::Removed { banned });
        self.close();
    }

    /// Whether this install may take `id` off the list: they are on it, and this install may change it.
    pub(super) fn may_remove(&self, id: &str) -> bool {
        let s = self.state.lock().unwrap();
        s.mo.as_ref().is_some_and(|mo| {
            mo.st.members.as_ref().is_some_and(|m| m.contains_key(id)) && mo.st.may_manage(&s.me)
        })
    }

    /// Whether `id` is let in: `None` where the members aren't all here yet, or the space isn't members-only.
    pub(super) fn admits(&self, id: &str) -> Option<bool> {
        self.state
            .lock()
            .unwrap()
            .mo
            .as_ref()
            .and_then(|mo| mo.st.admits(id))
    }

    /// Reads what is said about the list (under the seed's key).
    pub(super) fn read_members(&self, m: &Value, from: &str) {
        let keys = self.hub.keys().clone();
        let mut after: Vec<After> = vec![];
        let (mut removed, mut took_first, mut took) = (false, false, false);
        let lot: Vec<(String, Vec<u8>)> = {
            let mut g = self.state.lock().unwrap();
            let s: &mut State = &mut g;
            let (me, room) = (s.me.clone(), s.room.clone());
            let Some(mo) = s.mo.as_mut() else { return };
            match m["t"].as_str().unwrap_or("") {
                "members" => {
                    if let Some(l) = MemberList::from_json(&m["l"]) {
                        if mo.st.take_list(l.clone()) {
                            after.push(After::Emit(l));
                            if mo.out_of_list(&me) {
                                removed = true;
                            } else {
                                after.push(After::AskMembers);
                            }
                        }
                    }
                }
                "mpage" => {
                    if mo.st.take_page(m) && mo.out_of_list(&me) {
                        removed = true;
                    }
                }
                "mkeys" => {
                    let issuer = m["k"].as_str().unwrap_or("");
                    let Some(x) = m["x"].as_array() else { return };
                    let Ok(ib) = hex::decode(issuer) else { return };
                    if ib.len() != 33 || !mo.st.may_manage(&crypto::id_of(&ib)) {
                        return;
                    }
                    took_first = mo.st.newest_key() == 0;
                    for e in x.iter().take(BOXES_AT_ONCE) {
                        let Some(a) = e.as_array().filter(|a| a.len() == 3 && a[0] == me.as_str())
                        else {
                            continue;
                        };
                        let (Some(ep), Some(b)) =
                            (int_in(a.get(1), 1, VERSION_MOST), a[2].as_str())
                        else {
                            continue;
                        };
                        if mo.st.keys.contains_key(&ep) {
                            continue;
                        }
                        if let Some(k) = open_box(&keys, issuer, &room, ep, b) {
                            mo.st.keys.insert(ep, k);
                            took = true;
                        }
                    }
                }
                "mkeys?" => {
                    let owner = mo.st.owner.clone();
                    let who = if owner_id(&owner) == from {
                        Some(Member {
                            key: owner,
                            id: from.into(),
                            join_epoch: 1,
                            joined_at: 0,
                        })
                    } else {
                        mo.st.members.as_ref().and_then(|ms| ms.get(from).cloned())
                    };
                    if let Some(who) = who {
                        if mo.st.may_manage(&me) && mo.may_answer(from) {
                            let have: HashSet<i64> = m["h"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_i64)
                                .collect();
                            let boxes = boxes_owed(&mo.st, &keys, &who, &have);
                            after.push(After::SayBoxes(keys.public_hex(), boxes, from.into()));
                        }
                    }
                }
                "members?" => {
                    if mo.st.list.is_some()
                        && mo.st.members.is_some()
                        && mo.st.may_manage(&me)
                        && mo.st.admits(from) == Some(true)
                        && mo.may_answer(from)
                    {
                        let l = mo.st.list.clone().unwrap();
                        let pages = l.pages(&mo.st.member_list().unwrap_or_default());
                        after.push(After::SayList(l, pages, from.into()));
                    }
                }
                _ => {}
            }
            if took {
                mo.stalled.drain(..).collect()
            } else {
                vec![]
            }
        };
        if removed {
            self.removed_from_list();
            return;
        }
        self.share_members();
        for a in after {
            match a {
                After::Emit(l) => {
                    let _ = self.events.send(ChatEvent::Members(l));
                }
                After::AskMembers => self.ask_members(),
                After::SayBoxes(issuer, boxes, to) => {
                    let _ = self.say_boxes(&issuer, &boxes, Some(&to));
                }
                After::SayList(l, pages, to) => {
                    let _ = self.say_list(&l, &pages, Some(&to));
                }
            }
        }
        if took {
            self.follow_push_key();
            for (from, payload) in lot {
                self.heard(&from, &payload);
            }
            if took_first {
                self.greet(None, true);
                self.ask_sync();
            }
        }
    }

    /// From when `asker` is handed what was said: in a members-only space, the start of the first epoch the history
    /// policy owes them of those held here; never (`u64::MAX`) where they aren't a member. 0 in any other space.
    pub(super) fn history_from(&self, asker: &str) -> u64 {
        let s = self.state.lock().unwrap();
        let Some(mo) = &s.mo else { return 0 };
        let is_owner = s.roster.is_owner(asker);
        let who = if is_owner {
            Some((1, 0))
        } else {
            mo.st
                .members
                .as_ref()
                .and_then(|m| m.get(asker))
                .map(|m| (m.join_epoch, m.joined_at))
        };
        let (Some((join_epoch, joined_at)), Some(l)) = (who, &mo.st.list) else {
            return u64::MAX;
        };
        let manager = is_owner || l.may_manage(asker, &mo.st.owner);
        owed_epochs(l.policy, join_epoch, joined_at, &mo.st.epochs(), manager)
            .first()
            .map_or(u64::MAX, |e| mo.st.keys[e].at)
    }
}

fn owner_id(owner: &str) -> String {
    hex::decode(owner)
        .ok()
        .filter(|k| k.len() == 33)
        .map(|k| crypto::id_of(&k))
        .unwrap_or_default()
}
