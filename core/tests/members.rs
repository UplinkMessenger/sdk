//! Members-only spaces: held to ../vectors/members.json, and run against a relay in this process: a removed member,
//! given every raw packet said after, opens none; `all`, `fromJoin` and `lastDays` give a newcomer what they say; an
//! open space says what it always did.

use std::collections::BTreeMap;

use serde_json::{json, Value};
use uplink_core::members::{self, *};
use uplink_core::{crypto, ChatEvent, Keys, Platform, PushKeys, PushKind, PushRegistration, Space};

mod common;
use common::*;

fn vectors() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../vectors/members.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_else(|| panic!("no {k}"))
}

fn unhex(v: &Value, k: &str) -> Vec<u8> {
    hex::decode(s(v, k)).unwrap()
}

#[test]
fn members_are_as_the_vectors_say() {
    let v = vectors();
    let owner = Keys::from_hex(s(&v["keys"], "owner")).unwrap();
    let member = Keys::from_hex(s(&v["keys"], "member")).unwrap();
    let sp = &v["space"];
    let room = s(sp, "chat_room");
    assert_eq!(owner.public_hex(), s(sp, "owner"));
    assert_eq!(members_base(s(sp, "seed")), s(sp, "base"));
    assert_eq!(members_room(s(sp, "base"), s(sp, "owner")), room);
    let mut space = Space {
        seed: s(sp, "seed").into(),
        name: "x".into(),
        owner: s(sp, "owner").into(),
        kind: Default::default(),
        relay: None,
        members_only: true,
        channel_of: None,
    };
    assert_eq!(space.chat_room(), room);
    assert_eq!(space.link(), "", "a members-only space has no link");
    space.members_only = false;
    assert_eq!(space.chat_room(), s(sp, "open_chat_room"));

    let ms: Vec<Member> = v["members"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| Member::from_entry(e).unwrap())
        .collect();
    let entries = Value::Array(
        ms.iter()
            .map(|m| json!([m.key, m.join_epoch, m.joined_at]))
            .collect(),
    );
    assert_eq!(entries.to_string(), s(&v["members"], "json"));
    assert_eq!(members_digest(&ms), s(&v["members"], "digest"));

    let lv = &v["list"];
    let l = MemberList::from_json(&serde_json::from_str(s(lv, "json")).unwrap()).unwrap();
    assert_eq!(
        String::from_utf8(l.signed_bytes()).unwrap(),
        s(lv, "signed")
    );
    assert_eq!(l.to_json().to_string(), s(lv, "json"));
    assert_eq!(
        hex::encode(owner.sign(s(lv, "signed").as_bytes())),
        s(lv, "sig")
    );

    let b = &v["box"];
    let epoch = b["epoch"].as_i64().unwrap();
    let k = EpochKey {
        key: unhex(b, "key").try_into().unwrap(),
        at: b["at"].as_u64().unwrap(),
    };
    let bk = box_key(&owner, member.public(), room, epoch).unwrap();
    assert_eq!(hex::encode(bk), s(b, "box_key"));
    let sealed = seal_box(
        &owner,
        &member.public_hex(),
        room,
        epoch,
        &k,
        Some(&unhex(b, "nonce")),
    )
    .unwrap();
    assert_eq!(sealed, s(b, "box"));
    assert_eq!(
        open_box(&member, &owner.public_hex(), room, epoch, &sealed),
        Some(k)
    );
    assert_eq!(
        open_box(&member, &owner.public_hex(), room, epoch + 1, &sealed),
        None
    );

    let f = &v["frame"];
    let fr = seal_frame(
        f["epoch"].as_i64().unwrap(),
        &unhex(f, "key"),
        s(f, "clear").as_bytes(),
        Some(&unhex(f, "nonce")),
    )
    .unwrap();
    assert_eq!(hex::encode(&fr), s(f, "frame"));
    assert_eq!(
        open_frame(&unhex(f, "key"), &fr).unwrap(),
        s(f, "clear").as_bytes()
    );
    assert_eq!(
        hex::encode(invite_key(&owner, member.public()).unwrap()),
        s(&v, "invite_key")
    );

    for c in v["owed"].as_array().unwrap() {
        let p = &c["policy"];
        let policy = match s(p, "kind") {
            "all" => HistoryPolicy::All,
            "fromJoin" => HistoryPolicy::FromJoin,
            _ => HistoryPolicy::LastDays(p["days"].as_i64().unwrap()),
        };
        let epochs: Vec<(i64, u64)> = c["epochs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["e"].as_i64().unwrap(), e["at"].as_u64().unwrap()))
            .collect();
        let m = &c["member"];
        let got = owed_epochs(
            policy,
            m["joinEpoch"].as_i64().unwrap(),
            m["joinedAt"].as_u64().unwrap(),
            &epochs,
            c["manager"] == true,
        );
        let want: Vec<i64> = c["owed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap())
            .collect();
        assert_eq!(got, want, "{c}");
    }
    for c in v["order"].as_array().unwrap() {
        let l = MemberList::from_json(&serde_json::from_str(s(c, "list")).unwrap());
        let held = c["held"]
            .as_str()
            .and_then(|h| MemberList::from_json(&serde_json::from_str(h).unwrap()));
        let got = l.is_some_and(|l| l.replaces(held.as_ref(), s(sp, "owner"), room));
        assert_eq!(got, c["takes"] == true, "{}", s(c, "why"));
    }
    for c in v["reads"].as_array().unwrap() {
        let got = serde_json::from_str::<Value>(s(c, "json"))
            .ok()
            .and_then(|j| MemberList::from_json(&j))
            .is_some();
        assert_eq!(got, c["read"] == true, "{}", s(c, "why"));
    }
}

/// The push keys a chat told of ([ChatEvent::PushKeys]), oldest first.
fn push_keys_told(t: &Tester) -> Vec<PushKeys> {
    t.events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            ChatEvent::PushKeys(k) => Some(k.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn kept_push_keys_follow_the_members_key() {
    let (url, r) = relay().await;
    let owner_keys = Keys::generate();
    let space = Space::create_members_only("Paid", &owner_keys);
    let mut owner = Tester::new(&url, Some(owner_keys)).await;
    owner.open(space.clone(), None).await;
    let (mut alice, bob) = (Tester::new(&url, None).await, Tester::new(&url, None).await);
    owner
        .chat()
        .add_members(&[alice.keys.public_hex(), bob.keys.public_hex()])
        .unwrap();
    alice.open_invite().await;
    settle().await;
    // What Alice's app keeps, with no registration: the keys, not the space's key.
    let before = alice.chat().push_keys().to_json();
    let text = serde_json::to_string(&before).unwrap();
    assert!(!text.contains(&hex::encode(space.key())));
    assert!(push_keys_told(&alice).is_empty(), "told of at open");

    owner.chat().remove_member(&bob.keys.id()).unwrap();
    eventually(|| !push_keys_told(&alice).is_empty() && push_keys_told(&owner).len() == 2).await;
    let told = push_keys_told(&alice);
    assert_eq!(told.len(), 1);
    assert_ne!(told[0].scope, before["s"]);
    assert_eq!(told[0], alice.chat().push_keys());
    // The owner made the first key with the first members, then the next: told of each.
    assert_eq!(push_keys_told(&owner).len(), 2);
    assert_eq!(push_keys_told(&owner).last(), Some(&told[0]));

    // Kept as text, read back in a background handler, they open a hint said after the turn; those kept before don't.
    let kept = serde_json::to_string(&told[0].to_json()).unwrap();
    let after = PushKeys::from_json(&serde_json::from_str(&kept).unwrap()).unwrap();
    let old = PushKeys::from_json(&serde_json::from_str(&text).unwrap()).unwrap();
    let hints_from = r.lock().unwrap().hints.len();
    owner.chat().send("after").await.unwrap();
    eventually(|| r.lock().unwrap().hints.len() > hints_from).await;
    let (scope, h, _) = r.lock().unwrap().hints[hints_from].clone();
    assert_eq!(scope, after.scope);
    let hint = uplink_core::push::open_hint_b64(&after, &h).expect("opens with the kept keys");
    assert_eq!(hint.from, owner.keys.id());
    assert!(
        uplink_core::push::open_hint_b64(&old, &h).is_none(),
        "opens with keys kept before"
    );
}

#[tokio::test]
async fn a_removed_member_opens_nothing_said_after() {
    let (url, r) = relay().await;
    let owner_keys = Keys::generate();
    let space = Space::create_members_only("Paid", &owner_keys);
    let mut owner = Tester::new(&url, Some(owner_keys)).await;
    owner.open(space.clone(), None).await;
    let (mut alice, mut bob) = (Tester::new(&url, None).await, Tester::new(&url, None).await);
    let l = owner
        .chat()
        .add_members(&[alice.keys.public_hex(), bob.keys.public_hex()])
        .unwrap();
    assert_eq!((l.version, l.count), (1, 2));
    alice.open_invite().await;
    bob.open_invite().await;
    let reg = PushRegistration {
        platform: Platform::Fcm,
        token: "device".into(),
        wants: vec![PushKind::LeaderPost, PushKind::ReplyToMe],
        env: None,
        app: None,
        ios: None,
    };
    alice.chat().register_push(&reg).await.unwrap();
    bob.chat().register_push(&reg).await.unwrap();
    let before = owner.chat().send("before").await.unwrap();
    settle().await;
    {
        let g = r.lock().unwrap();
        let (_, _, to) = g.hints.last().expect("a hint for a leader's post");
        assert!(to.contains(&bob.keys.id()) && to.contains(&alice.keys.id()));
    }
    let bob_push = bob.chat().push_keys();
    eventually(|| {
        bob.texts().contains(&"before".into()) && alice.texts().contains(&"before".into())
    })
    .await;
    let bob_state = MembersState::from_json(
        &bob.chat().members_state().unwrap(),
        &space.owner,
        &space.chat_room(),
    );
    assert!(!bob_state.keys.is_empty());

    // What is on its way from before is let land first: Bob was a member when it was said.
    settle().await;
    let from = r.lock().unwrap().frames.len();
    let l = owner.chat().remove_member(&bob.keys.id()).unwrap();
    assert_eq!((l.epoch, l.out.clone()), (2, vec![bob.keys.id()]));
    eventually(|| bob.removed()).await;
    // Alice sends only once she holds the new epoch's key: until then her install rightly refuses to send.
    eventually(|| {
        MembersState::from_json(
            &alice.chat().members_state().unwrap(),
            &space.owner,
            &space.chat_room(),
        )
        .newest_key()
            == 2
    })
    .await;
    let hints_from = r.lock().unwrap().hints.len();
    let after_post = owner.chat().send("after").await.unwrap();
    alice.chat().send("after too").await.unwrap();
    eventually(|| alice.texts().contains(&"after".into())).await;
    // Threads at every depth, and reactions, are sealed under the epoch too.
    let comment = alice
        .chat()
        .send_with("a comment", None, Some(&before.id))
        .await
        .unwrap();
    eventually(|| owner.texts().contains(&"a comment".into())).await;
    owner
        .chat()
        .send_with("a reply", None, Some(&comment.id))
        .await
        .unwrap();
    owner.chat().react(&after_post.id, "👍").unwrap();
    eventually(|| {
        alice.texts().contains(&"a reply".into())
            && !alice.chat().reactions(&after_post.id).is_empty()
    })
    .await;
    let tree = alice.chat().tree(&before.id).unwrap();
    assert_eq!(
        tree.children[0].children[0].depth, 2,
        "a reply under a comment"
    );
    settle().await;

    // Pushes: Alice followed the key to its new scope; Bob is left where nobody hints, and opens none of them.
    let alice_push = alice.chat().push_keys();
    assert_ne!(alice_push.scope, bob_push.scope);
    let hints = r.lock().unwrap().hints[hints_from..].to_vec();
    assert!(!hints.is_empty(), "no hint after");
    for (scope, h, to) in &hints {
        assert!(!to.contains(&bob.keys.id()), "a hint wakes Bob");
        assert_eq!(scope, &alice_push.scope);
        assert!(
            uplink_core::push::open_hint_b64(&bob_push, h).is_none(),
            "a hint Bob opens"
        );
        assert!(uplink_core::push::open_hint_b64(&alice_push, h).is_some());
    }
    assert!(hints.iter().any(|(_, _, to)| to.contains(&alice.keys.id())));

    let mut tried: Vec<Vec<u8>> = vec![space.key().to_vec()];
    tried.extend(bob_state.keys.values().map(|k| k.key.to_vec()));
    let after = r.lock().unwrap().frames[from..].to_vec();
    assert!(!after.is_empty(), "nothing said");
    for (_, sender, payload) in after {
        let e = frame_epoch(&payload).unwrap();
        if e > 0 {
            for k in &tried {
                if let Some(c) = open_frame(k, &payload) {
                    panic!(
                        "epoch {e} opens for Bob: from {sender} (owner {}, alice {}, bob {}): {}",
                        owner.keys.id(),
                        alice.keys.id(),
                        bob.keys.id(),
                        String::from_utf8_lossy(&c)
                    );
                }
            }
            continue;
        }
        let o: Value =
            serde_json::from_slice(&open_frame(&space.key(), &payload).unwrap()).unwrap();
        let kind = s(&o, "t");
        assert!(
            ["members", "mpage", "mkeys", "mkeys?", "members?"].contains(&kind),
            "{kind} under the seed's key"
        );
        if kind == "mkeys" {
            for x in o["x"].as_array().unwrap() {
                let e = x[1].as_i64().unwrap();
                assert!(
                    open_box(
                        &bob.keys,
                        s(&o, "k"),
                        &space.chat_room(),
                        e,
                        x[2].as_str().unwrap()
                    )
                    .is_none(),
                    "a box Bob opens"
                );
            }
        }
    }
    assert!(
        !bob.texts().contains(&"after".into()),
        "Bob heard what was said after"
    );
}

async fn history_case(policy: HistoryPolicy) -> (Tester, Tester) {
    let (url, _r) = relay().await;
    let owner_keys = Keys::generate();
    let space = Space::create_members_only("History", &owner_keys);
    let mut owner = Tester::new(&url, Some(owner_keys)).await;
    owner.open(space, None).await;
    owner.chat().set_history_policy(policy).unwrap();
    let mut alice = Tester::new(&url, None).await;
    owner.chat().add_member(&alice.keys.public_hex()).unwrap();
    alice.open_invite().await;
    owner.chat().send("one").await.unwrap();
    owner.chat().rotate_keys().unwrap();
    settle().await;
    owner.chat().send("two").await.unwrap();
    settle().await;
    let mut carol = Tester::new(&url, None).await;
    owner.chat().add_member(&carol.keys.public_hex()).unwrap();
    carol.open_invite().await;
    settle().await;
    owner.chat().send("three").await.unwrap();
    eventually(|| carol.texts().contains(&"three".into())).await;
    settle().await;
    (owner, carol)
}

#[tokio::test]
async fn history_policy_all() {
    let (_, carol) = history_case(HistoryPolicy::All).await;
    assert_eq!(carol.texts(), ["one", "two", "three"]);
}

#[tokio::test]
async fn history_policy_from_join() {
    let (owner, carol) = history_case(HistoryPolicy::FromJoin).await;
    assert_eq!(owner.chat().member_list().unwrap().epoch, 4);
    assert_eq!(carol.texts(), ["three"]);
    let space = owner.chat().space();
    let st = MembersState::from_json(
        &carol.chat().members_state().unwrap(),
        &space.owner,
        &space.chat_room(),
    );
    assert_eq!(st.keys.keys().copied().collect::<Vec<_>>(), [4]);
}

#[test]
fn history_policy_last_days() {
    let owner = Keys::generate();
    let space = Space::create_members_only("Days", &owner);
    let mut st = MembersState::new(&owner.public_hex(), &space.chat_room());
    const T0: u64 = 1_700_000_000_000;
    let mut apply = |c: MembersChange, at: u64| {
        let u = plan_update(&st, &owner, c, at).unwrap();
        st.apply(&u);
        u
    };
    apply(
        MembersChange {
            policy: Some(HistoryPolicy::LastDays(3)),
            ..Default::default()
        },
        T0,
    );
    for d in 1..=5 {
        apply(
            MembersChange {
                rotate: true,
                ..Default::default()
            },
            T0 + d * DAY_MS,
        );
    }
    let carol = Keys::generate();
    let u = apply(
        MembersChange {
            add: vec![carol.public_hex()],
            ..Default::default()
        },
        T0 + 5 * DAY_MS + 3_600_000,
    );
    let mut got: Vec<i64> = u
        .boxes
        .iter()
        .filter(|b| b.id == carol.id())
        .map(|b| {
            assert!(open_box(
                &carol,
                &owner.public_hex(),
                &space.chat_room(),
                b.epoch,
                &b.sealed
            )
            .is_some());
            b.epoch
        })
        .collect();
    got.sort();
    assert_eq!((got, u.list.epoch), (vec![3, 4, 5, 6], 6));
}

#[test]
fn only_the_owner_and_the_lists_admins_sign_it() {
    let owner = Keys::generate();
    let space = Space::create_members_only("Rules", &owner);
    let room = space.chat_room();
    let stranger = Keys::generate();
    let st = MembersState::new(&owner.public_hex(), &room);
    assert!(plan_update(&st, &stranger, MembersChange::default(), 1).is_err());
    let u = plan_update(&st, &owner, MembersChange::default(), 1).unwrap();
    assert!(u.list.replaces(None, &space.owner, &room));
    // Signed by a stranger, as the owner's: not taken.
    let forged = MemberList::sign(
        &stranger,
        &room,
        2,
        1,
        1,
        HistoryPolicy::All,
        &[],
        &[],
        &BTreeMap::new(),
    );
    assert!(!forged.replaces(Some(&u.list), &space.owner, &room));
    // The owner's, for another room: not taken.
    let elsewhere = MemberList::sign(
        &owner,
        &"00".repeat(16),
        2,
        1,
        1,
        HistoryPolicy::All,
        &[],
        &[],
        &BTreeMap::new(),
    );
    assert!(!elsewhere.replaces(Some(&u.list), &space.owner, &room));
    let _ = members::MEMBERS_MOST;
}

#[tokio::test]
async fn an_open_space_says_what_it_always_did() {
    let (url, r) = relay().await;
    let keys = Keys::generate();
    let space = Space::create("Open", Some(&keys));
    let mut p = Tester::new(&url, Some(keys.clone())).await;
    p.open(space.clone(), None).await;
    p.chat().send("hello").await.unwrap();
    settle().await;
    let g = r.lock().unwrap();
    assert!(!g.frames.is_empty());
    for (_, _, payload) in &g.frames {
        assert!(
            crypto::open(&space.key(), payload).is_some(),
            "not sealed with the space's key alone"
        );
    }
    assert!(
        g.joins.iter().all(|j| j.get("mo").is_none()),
        "an open space's join is as it was"
    );
    drop(g);
    assert!(p.chat().member_list().is_none() && !space.link().is_empty());
    assert!(p.chat().add_member(&keys.public_hex()).is_err());
}
