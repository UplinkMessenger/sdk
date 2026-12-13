//! Groups and channels, and group profiles: held to ../vectors/groups.json, and run against a relay in this process: a
//! group's channels share its roster, and a members-only group's one list and one removal cover every channel.

use std::collections::HashMap;

use serde_json::Value;
use uplink_core::groups::{channel_epoch_key, channel_room, channel_seed, open_group_profile};
use uplink_core::members::members_base;
use uplink_core::{
    crypto, Channel, ChatEvent, GroupProfile, Keys, ProfileLink, Role, SendOptions, Space,
    SpaceChat,
};

mod common;
use common::*;

fn vectors() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../vectors/groups.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_else(|| panic!("no {k}"))
}

fn made(sp: &Space) -> Value {
    serde_json::json!({"chatRoom": sp.chat_room(), "chatToken": sp.chat_token(), "key": hex::encode(sp.key()),
        "room": sp.room(), "token": sp.token()})
}

#[test]
fn what_is_made_from_the_seeds_is_as_the_vectors_say() {
    let v = vectors();
    let d = &v["derived"];
    let group = Space::from_link(s(&v, "link")).unwrap();
    let mut want = made(&group);
    want["seed"] = group.seed.clone().into();
    assert_eq!(want, d["group"]);
    for (id, w) in d["channels"].as_object().unwrap() {
        let c = Space::channel(&group, id, id).unwrap();
        let mut got = made(&c);
        got["seed"] = channel_seed(&group.seed, id).into();
        got["roomFrom"] = channel_room(&group.chat_room(), id).into();
        assert_eq!(&got, w, "{id}");
        assert_eq!(c.roster_room(), group.chat_room());
        assert_eq!(c.link(), "", "a channel has no link of its own");
    }
    let m = &d["membersOnly"];
    let mg = Space {
        seed: s(m, "seed").into(),
        name: "Members".into(),
        owner: s(m, "owner").into(),
        kind: Default::default(),
        relay: None,
        members_only: true,
        channel_of: None,
    };
    assert_eq!(members_base(&mg.seed), s(m, "base"));
    assert_eq!(mg.chat_room(), s(m, "chatRoom"));
    let c = Space::channel(&mg, s(m, "channel"), "x").unwrap();
    assert_eq!(c.chat_room(), s(m, "channelRoom"));
    assert_eq!(c.members_join().unwrap(), m["join"]);
    let gk: [u8; 32] = hex::decode(s(m, "groupEpochKey"))
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(
        hex::encode(channel_epoch_key(&gk, s(m, "channel"))),
        s(m, "channelEpochKey")
    );
    for o in v["outside"].as_array().unwrap() {
        let got = open_group_profile(s(o, "packet"), s(o, "room"), s(o, "owner")).is_some();
        assert_eq!(got, o["ok"] == true, "{}", s(o, "about"));
    }
}

#[tokio::test]
async fn the_vectors_channels_a_profile_and_what_a_channel_takes_by_the_groups_roster_and_list() {
    let v = vectors();
    let group = Space::from_link(s(&v, "link")).unwrap();
    let (url, r) = relay().await;
    let mut reader = Tester::new(&url, None).await;
    reader.open(group.clone(), None).await;
    let mut chats: HashMap<String, SpaceChat> = HashMap::new();
    chats.insert("group".into(), reader.chat().clone());
    let packets = v["packets"].as_array().unwrap();
    let mut next = 0;
    for c in v["checks"].as_array().unwrap() {
        let after = c["after"].as_u64().unwrap() as usize;
        while next <= after {
            let p = &packets[next];
            let at = s(p, "in");
            if !chats.contains_key(at) {
                settle().await;
                let ch = reader.chat().open_channel(at).await.unwrap();
                chats.insert(at.into(), ch);
            }
            let sp = if at == "group" {
                group.clone()
            } else {
                Space::channel(&group, at, at).unwrap()
            };
            let sealed = crypto::seal(&sp.key(), s(p, "text").as_bytes()).unwrap();
            inject(&r, &sp.chat_room(), s(p, "from"), &sealed);
            next += 1;
        }
        settle().await;
        let about = s(c, "about");
        let x = &chats[s(c, "in")];
        let shown: Vec<String> = x.messages().into_iter().map(|m| m.id).collect();
        if let Some(want) = c.get("channels") {
            let got: Vec<Value> = x.channels().iter().map(Channel::to_value).collect();
            assert_eq!(&Value::Array(got), want, "channels: {about}");
        }
        if let Some(want) = c.get("profile") {
            assert_eq!(&x.profile().unwrap().to_value(), want, "profile: {about}");
        }
        for id in c["shown"].as_array().into_iter().flatten() {
            assert!(shown.iter().any(|m| m == id), "{id} shown: {about}");
        }
        for id in c["hidden"].as_array().into_iter().flatten() {
            assert!(!shown.iter().any(|m| m == id), "{id} not shown: {about}");
        }
        for (id, open) in c["open"].as_object().into_iter().flatten() {
            assert_eq!(
                x.comments_open(id),
                open == true,
                "comments on {id}: {about}"
            );
        }
    }
}

fn ids(ms: Vec<uplink_core::Message>) -> Vec<String> {
    ms.into_iter().map(|m| m.id).collect()
}

#[tokio::test]
async fn a_group_lists_channels_and_a_profile_and_each_channel_goes_by_the_groups_roster() {
    let (url, _r) = relay().await;
    let owner_keys = Keys::generate();
    let group = Space::create("A club", Some(&owner_keys));
    let mut owner = Tester::new(&url, Some(owner_keys)).await;
    owner.open(group.clone(), None).await;
    let mut member = Tester::new(&url, None).await;
    member
        .open(Space::from_link(&group.link()).unwrap(), None)
        .await;
    settle().await;
    let ch = |id: &str, name: &str, kind: &str| Channel {
        kind: kind.into(),
        ..Channel::new(id, name)
    };
    assert!(member.chat().set_channels(&[ch("x", "X", "chat")]).is_err());
    assert!(owner
        .chat()
        .set_channels(&[ch("Not ok", "X", "chat")])
        .is_err());
    let mut qa = ch("qa", "Q&A", "posts");
    qa.no_comments = true;
    qa.place = 2;
    let mut news = ch("news", "News", "posts");
    news.place = 1;
    owner
        .chat()
        .set_channels(&[ch("general", "General", "chat"), news, qa])
        .unwrap();
    owner
        .chat()
        .set_profile(&GroupProfile {
            name: Some("A club".into()),
            description: Some("For people who like things".into()),
            topics: vec!["things".into(), "stuff".into()],
            links: vec![ProfileLink {
                kind: "web".into(),
                url: "https://club.example".into(),
            }],
            ..Default::default()
        })
        .unwrap();
    let m = member.chat().clone();
    eventually(|| m.channels().len() == 3 && m.profile().is_some()).await;
    assert_eq!(
        m.channels()
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        ["general", "news", "qa"]
    );
    let packet = owner.chat().profile_packet().unwrap();
    let opened = open_group_profile(&packet, &group.chat_room(), &group.owner).unwrap();
    assert_eq!(opened.profile.topics, ["things", "stuff"]);

    let o_news = owner.chat().open_channel("news").await.unwrap();
    let m_news = m.open_channel("news").await.unwrap();
    let o_qa = owner.chat().open_channel("qa").await.unwrap();
    let m_qa = m.open_channel("qa").await.unwrap();
    assert!(m.open_channel("nope").await.is_err());
    assert_eq!(m_news.channel().unwrap().name, "News");
    // In a channel for posts, only those who lead the group post; everyone comments.
    let err = m_news.send("my news").await.unwrap_err().to_string();
    assert!(err.contains("only those who lead the group post"), "{err}");
    let post = o_news.send("Big news").await.unwrap();
    settle().await;
    let opts = |thread: &str| SendOptions {
        thread: Some(thread.into()),
        ..Default::default()
    };
    let c = m_news.send_options("Nice", &opts(&post.id)).await.unwrap();
    let on = o_news.clone();
    let pid = post.id.clone();
    eventually(|| ids(on.children(&pid)) == [c.id.clone()]).await;
    // In one with comments off, they wait for a switch.
    let q = o_qa
        .send("Ask me anything, once I turn comments on")
        .await
        .unwrap();
    settle().await;
    assert!(!m_qa.comments_open(&q.id));
    let err = m_qa
        .send_options("first!", &opts(&q.id))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("comments are turned off"), "{err}");
    o_qa.set_comments(&q.id, true).unwrap();
    settle().await;
    m_qa.send_options("a question", &opts(&q.id)).await.unwrap();
    let oq = o_qa.clone();
    let qid = q.id.clone();
    eventually(|| oq.children(&qid).len() == 1).await;

    // A role given from a channel is given in the group, and every channel holds it.
    let mid = member.keys.id();
    o_news.set_role(&mid, Role::MODERATOR).unwrap();
    let (a, b, c2) = (m.clone(), m_news.clone(), m_qa.clone());
    let mid2 = mid.clone();
    eventually(move || {
        [&a, &b, &c2]
            .iter()
            .all(|x| x.roster().role_of(&mid2).id == Role::MODERATOR)
    })
    .await;
    m_news.send("my news, as a moderator").await.unwrap();
    let on = o_news.clone();
    eventually(|| {
        on.messages()
            .iter()
            .any(|x| x.text == "my news, as a moderator")
    })
    .await;

    // A newcomer is handed the channels and the profile with the group's history.
    let mut late = Tester::new(&url, None).await;
    late.open(Space::from_link(&group.link()).unwrap(), None)
        .await;
    let l = late.chat().clone();
    eventually(|| {
        l.channels().len() == 3
            && l.profile()
                .is_some_and(|p| p.name.as_deref() == Some("A club"))
    })
    .await;
    // A plain space opened as a channel is refused.
    assert!(SpaceChat::open(
        &late.hub,
        Space::channel(&group, "general", "g").unwrap(),
        "x"
    )
    .await
    .is_err());
}

#[tokio::test]
async fn a_members_only_group_one_list_covers_every_channel_and_a_removal_shuts_the_removed_out_of_all(
) {
    let (url, r) = relay().await;
    let owner_keys = Keys::generate();
    let group = Space::create_members_only("Members", &owner_keys);
    let mut host = Tester::new(&url, Some(owner_keys)).await;
    host.open(group.clone(), None).await;
    let mut alice = Tester::new(&url, None).await;
    host.chat().add_members(&[alice.keys.public_hex()]).unwrap();
    host.chat()
        .set_channels(&[
            Channel::new("general", "General"),
            Channel::new("news", "News"),
        ])
        .unwrap();
    alice.open_invite().await;
    let a = alice.chat().clone();
    eventually(|| a.channels().len() == 2).await;
    let host_general = host.chat().open_channel("general").await.unwrap();
    let alice_general = a.open_channel("general").await.unwrap();
    let mut removed = alice_general.events();
    host_general.send("welcome").await.unwrap();
    settle().await;
    alice_general.send("thanks").await.unwrap();
    let (hg, ag) = (host_general.clone(), alice_general.clone());
    let texts = |c: &SpaceChat| c.messages().into_iter().map(|m| m.text).collect::<Vec<_>>();
    eventually(|| texts(&hg) == ["welcome", "thanks"] && texts(&ag) == ["welcome", "thanks"]).await;
    // What is said in a channel is sealed with the channel's own key of the epoch, not the group's.
    let room = Space::channel(&group, "general", "g").unwrap().chat_room();
    let group_keys: Vec<[u8; 32]> = {
        let st = host.chat().members_state().unwrap();
        st["x"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| {
                hex::decode(k[1].as_str().unwrap())
                    .unwrap()
                    .try_into()
                    .unwrap()
            })
            .collect()
    };
    let frames: Vec<Vec<u8>> = r
        .lock()
        .unwrap()
        .frames
        .iter()
        .filter(|f| f.0 == room)
        .map(|f| f.2.clone())
        .collect();
    assert!(!frames.is_empty());
    for f in &frames {
        assert!(uplink_core::members::frame_epoch(f).unwrap() > 0);
        for k in &group_keys {
            assert!(uplink_core::members::open_frame(k, f).is_none());
        }
    }
    // Removed: out of the group and every channel at once, and nothing said after opens with what they held.
    let held: Vec<[u8; 32]> = group_keys
        .iter()
        .map(|k| channel_epoch_key(k, "general"))
        .collect();
    host.chat().remove_member(&alice.keys.id()).unwrap();
    let mut out = false;
    for _ in 0..300 {
        while let Ok(e) = removed.try_recv() {
            out |= matches!(e, ChatEvent::Removed { .. });
        }
        if out && alice.removed() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        out && alice.removed(),
        "removed from the group and its channel"
    );
    let from = r.lock().unwrap().frames.len();
    host_general.send("after").await.unwrap();
    settle().await;
    for f in r.lock().unwrap().frames[from..]
        .iter()
        .filter(|f| f.0 == room)
    {
        for k in &held {
            assert!(uplink_core::members::open_frame(k, &f.2).is_none());
        }
    }
}
