//! Pinned messages and comments turned off (`PROTOCOL.md`, "Pinned messages" and "Comments turned off"): what a reader
//! keeps of each signed packet, and what counts by the roster held. The chat ([crate::chat::SpaceChat]) says and hears
//! them.

use std::collections::HashSet;

use serde_json::Value;

use crate::roster::{Perm, Roster};

/// The most messages pinned at once.
pub const PINS_MOST: usize = 20;
/// The most signers whose pin lists are kept.
pub const PIN_SIGNERS_MOST: usize = 64;
/// The most signers whose comment switches are kept on one post.
pub const SWITCH_SIGNERS_MOST: usize = 20;
/// The most posts whose comment switches are kept.
pub const SWITCH_POSTS_MOST: usize = 5000;

/// A signed pin list: the whole ordered list its signer pinned.
#[derive(Clone, Debug, PartialEq)]
pub struct PinList {
    pub by: String,
    pub ids: Vec<String>,
    pub at: u64,
    /// The signed packet, to hand on.
    pub packet: String,
}

/// A signed switch turning comments on post `id` on or off.
#[derive(Clone, Debug, PartialEq)]
pub struct CommentSwitch {
    pub id: String,
    pub by: String,
    pub on: bool,
    pub at: u64,
    pub packet: String,
}

/// Whether `v` is a message id as a pin list or a switch names one: 1 to 64 characters.
pub fn is_message_id(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && s.chars().count() <= 64)
}

/// A pin list's `ids`: 0 to [PINS_MOST] message ids, each once; `None` for anything else.
pub fn pin_ids_of(v: &Value) -> Option<Vec<String>> {
    let a = v.as_array().filter(|a| a.len() <= PINS_MOST)?;
    let mut seen = HashSet::new();
    let mut out = vec![];
    for x in a {
        if !is_message_id(x) {
            return None;
        }
        let s = x.as_str()?.to_string();
        if !seen.insert(s.clone()) {
            return None;
        }
        out.push(s);
    }
    Some(out)
}

/// Whether `a` comes after `b`: later, or as late and its packet's text sorts last (by bytes, which is by scalar values).
fn later(a: (u64, &str), b: (u64, &str)) -> bool {
    a.0 > b.0 || (a.0 == b.0 && a.1 > b.1)
}

/// Whether `id` may pin: the owner, or someone not banned who may manage messages.
pub fn may_pin(r: &Roster, id: &str) -> bool {
    r.is_owner(id) || r.can(id, Perm::ManageMessages)
}

/// Whether `by` may turn comments on a post by `writer` on or off: its writer (not banned), the owner, or someone above
/// the writer who may manage messages.
pub fn may_turn_comments(r: &Roster, by: &str, writer: &str) -> bool {
    if by == writer {
        return !r.banned.contains(by);
    }
    r.is_owner(by) || (r.can(by, Perm::ManageMessages) && r.outranks(by, writer))
}

/// The pin lists kept: each signer's newest, the one heard longest ago first.
#[derive(Clone, Debug, Default)]
pub struct PinBook {
    lists: Vec<PinList>,
}

impl PinBook {
    /// Keeps `l` where it is the newest of its signer's. Answers whether it was kept.
    pub fn take(&mut self, l: PinList, roster: &Roster) -> bool {
        if let Some(i) = self.lists.iter().position(|h| h.by == l.by) {
            if !later((l.at, &l.packet), (self.lists[i].at, &self.lists[i].packet)) {
                return false;
            }
            self.lists.remove(i);
        }
        self.lists.push(l);
        while self.lists.len() > PIN_SIGNERS_MOST {
            // One the roster doesn't let pin goes first; only where there is none, the one heard longest ago.
            let i = self
                .lists
                .iter()
                .position(|h| !may_pin(roster, &h.by))
                .unwrap_or(0);
            self.lists.remove(i);
        }
        true
    }

    /// The list that counts by `roster`: the newest from a signer who may pin.
    pub fn current(&self, roster: &Roster) -> Option<&PinList> {
        let mut best: Option<&PinList> = None;
        for l in self.lists.iter().filter(|l| may_pin(roster, &l.by)) {
            if best.is_none_or(|b| later((l.at, &l.packet), (b.at, &b.packet))) {
                best = Some(l);
            }
        }
        best
    }
}

/// The comment switches kept: for each post and signer, the newest; posts and signers the one heard longest ago first.
#[derive(Clone, Debug, Default)]
pub struct SwitchBook {
    posts: Vec<(String, Vec<CommentSwitch>)>,
}

impl SwitchBook {
    /// Keeps `s` where it is the newest of its signer's on its post. Answers whether it was kept.
    pub fn take(&mut self, s: CommentSwitch) -> bool {
        let i = self.posts.iter().position(|(id, _)| *id == s.id);
        let mut of = i.map(|i| self.posts.remove(i).1).unwrap_or_default();
        let mut kept = true;
        match of.iter().position(|h| h.by == s.by) {
            Some(j) if !later((s.at, &s.packet), (of[j].at, &of[j].packet)) => kept = false,
            Some(j) => {
                of.remove(j);
            }
            None => {}
        }
        if !kept {
            // Put back where it was: nothing changed.
            self.posts.insert(i.unwrap_or(self.posts.len()), (s.id, of));
            return false;
        }
        let id = s.id.clone();
        of.push(s);
        while of.len() > SWITCH_SIGNERS_MOST {
            of.remove(0);
        }
        self.posts.push((id, of));
        while self.posts.len() > SWITCH_POSTS_MOST {
            self.posts.remove(0);
        }
        true
    }

    /// The switches kept on post `id`.
    pub fn of(&self, id: &str) -> &[CommentSwitch] {
        self.posts
            .iter()
            .find(|(p, _)| p == id)
            .map_or(&[], |(_, of)| of.as_slice())
    }

    /// The posts with switches kept.
    pub fn posts(&self) -> Vec<String> {
        self.posts.iter().map(|(id, _)| id.clone()).collect()
    }
}

/// Whether comments on a post by `writer`, written at `post_at` (`nc`: sent with comments off), are open at time `at`:
/// the switch that counts with the greatest `at` no later than this one is on, or there is none. `nc` counts as its
/// writer's off switch at the post's own time, and sorts before any packet as late. In a channel with comments off
/// (`channel_off`), they are off until a switch turns them on.
pub fn comments_open_at(
    writer: &str,
    post_at: u64,
    nc: bool,
    switches: &[CommentSwitch],
    roster: &Roster,
    at: u64,
    channel_off: bool,
) -> bool {
    // (on, at, packet): no packet for `nc`, and no time for a channel's, which is before any.
    let mut best: Option<(bool, Option<u64>, Option<&str>)> =
        channel_off.then_some((false, None, None));
    if nc && post_at <= at && may_turn_comments(roster, writer, writer) {
        best = Some((false, Some(post_at), None));
    }
    for s in switches {
        if s.at > at || !may_turn_comments(roster, &s.by, writer) {
            continue;
        }
        let wins = match best {
            None => true,
            Some((_, b_at, b_packet)) => {
                b_at.is_none_or(|b| s.at > b)
                    || (b_at == Some(s.at) && b_packet.is_none_or(|p| s.packet.as_str() > p))
            }
        };
        if wins {
            best = Some((s.on, Some(s.at), Some(&s.packet)));
        }
    }
    best.is_none_or(|(on, _, _)| on)
}
