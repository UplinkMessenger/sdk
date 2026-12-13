//! A chat's side of pushes (`PROTOCOL.md`, "Push") against a hub of the test's own: one room for everyone in it, push
//! registrations answered ok where it says it takes pushes, and every frame with "push" kept with who sent it. The
//! vectors are in `src/push.rs`'s tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as Ws;
use uplink_core::push::{self, PushKind, PushRegistration};
use uplink_core::{ChatEvent, Error, Hub, Keys, Platform, Space, SpaceChat};

#[derive(Clone, Default)]
struct PushHub {
    frames: Arc<Mutex<Vec<Value>>>,
    conns: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Ws>>>>,
}

impl PushHub {
    async fn start(push: bool) -> (PushHub, String) {
        let hub = PushHub::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "ws://127.0.0.1:{}/hub",
            listener.local_addr().unwrap().port()
        );
        let h = hub.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tokio::spawn(h.clone().serve(tcp, push));
            }
        });
        (hub, url)
    }

    async fn serve(self, tcp: tokio::net::TcpStream, push: bool) {
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let (mut sink, mut stream) = ws.split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<Ws>();
        tokio::spawn(async move {
            while let Some(m) = out_rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
        });
        let mut hello = json!({"hello": "ab".repeat(16), "v2": true});
        if push {
            hello["push"] = true.into();
        }
        let _ = out.send(Ws::Text(hello.to_string()));
        let mut id = String::new();
        while let Some(Ok(m)) = stream.next().await {
            match m {
                Ws::Text(t) if id.is_empty() => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    id = v["id"].as_str().unwrap().to_string();
                    self.conns.lock().unwrap().insert(id.clone(), out.clone());
                    let _ = out.send(Ws::Text(json!({"ok": true}).to_string()));
                }
                Ws::Binary(b) if b.len() > 17 => {
                    // A packet to the room: to everyone else in it, from this name.
                    let payload = if b[0] == 0x09 { &b[33..] } else { &b[17..] };
                    let mut f = vec![0x02];
                    f.extend_from_slice(&b[1..17]);
                    f.extend_from_slice(&hex::decode(&id).unwrap());
                    f.extend_from_slice(payload);
                    for (other, tx) in self.conns.lock().unwrap().iter() {
                        if *other != id {
                            let _ = tx.send(Ws::Binary(f.clone()));
                        }
                    }
                }
                Ws::Text(t) => {
                    let mut v: Value = serde_json::from_str(&t).unwrap();
                    if let Some(room) = v["join"].as_str() {
                        let _ = out.send(Ws::Text(
                            json!({"room": room, "ok": true, "members": []}).to_string(),
                        ));
                        continue;
                    }
                    let Some(kind) = v["push"].as_str().map(String::from) else {
                        continue;
                    };
                    v["by"] = id.clone().into();
                    self.frames.lock().unwrap().push(v.clone());
                    if push && (kind == "reg" || kind == "unreg") {
                        let mut a = json!({"push": "ok", "about": kind});
                        if let Some(s) = v.get("s") {
                            a["s"] = s.clone();
                        }
                        let _ = out.send(Ws::Text(a.to_string()));
                    }
                }
                _ => {}
            }
        }
    }

    fn sent(&self, by: &str, kind: &str) -> Vec<Value> {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .filter(|f| f["by"] == by && f["push"] == kind)
            .cloned()
            .collect()
    }

    fn count(&self) -> usize {
        self.frames.lock().unwrap().len()
    }
}

async fn eventually(what: &str, ok: impl Fn() -> bool) {
    for _ in 0..300 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

async fn chat(url: &str, keys: &Keys, space: &Space, name: &str) -> SpaceChat {
    let hub = Hub::connect(url, keys.clone(), "t").await.unwrap();
    SpaceChat::open(&hub, space.clone(), name).await.unwrap()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[tokio::test]
async fn a_leaders_post_and_a_reply_hand_the_relay_hints_that_say_nothing_but_whom_to_wake() {
    let (hub, url) = PushHub::start(true).await;
    let (owner, reader) = (Keys::generate(), Keys::generate());
    let space = Space::create("Signals", Some(&owner));
    let chat_o = chat(&url, &owner, &space, "Leader").await;
    let chat_r = chat(&url, &reader, &space, "Reader").await;
    let p = chat_o.push_keys();

    chat_o
        .register_push(&PushRegistration {
            platform: Platform::Fcm,
            token: "tok-1".into(),
            wants: vec![PushKind::LeaderPost, PushKind::ReplyToMe],
            env: None,
            app: None,
            ios: None,
        })
        .await
        .unwrap();
    assert_eq!(
        hub.sent(&owner.id(), "reg"),
        vec![
            json!({"by": owner.id(), "push": "reg", "s": p.scope, "st": p.token, "p": "fcm", "tok": "tok-1", "w": ["lp", "rm"], "rb": p.bucket(&owner.id())})
        ]
    );

    let post = chat_o.send("Long BTC at 97k").await.unwrap();
    eventually("the post's hint", || {
        hub.sent(&owner.id(), "hint").len() == 1
    })
    .await;
    let lp = &hub.sent(&owner.id(), "hint")[0];
    // The sealed hint (h) is random base64, which may hold any three letters: only the rest is looked at for words.
    let mut bare = lp.clone();
    bare.as_object_mut().unwrap().remove("h");
    assert!(!bare.to_string().contains("97k"));
    assert_eq!((&lp["w"], lp.get("rb")), (&json!(["lp"]), None));
    let opened = push::open_hint_b64(&p, lp["h"].as_str().unwrap()).unwrap();
    assert_eq!(
        (&opened.id, &opened.from, &opened.kinds, opened.to.len()),
        (&post.id, &owner.id(), &vec![PushKind::LeaderPost], 0)
    );
    assert_eq!(
        push::hint_shows(
            &opened,
            &reader.id(),
            &chat_r.roster(),
            &[PushKind::LeaderPost],
            now()
        ),
        Some(PushKind::LeaderPost)
    );

    eventually("the post, heard", || {
        chat_r.messages().iter().any(|m| m.id == post.id)
    })
    .await;
    let comment = chat_r
        .send_with("Why 97?", None, Some(&post.id))
        .await
        .unwrap();
    eventually("the comment's hint", || {
        hub.sent(&reader.id(), "hint").len() == 1
    })
    .await;
    let rm = &hub.sent(&reader.id(), "hint")[0];
    assert_eq!(rm["rb"], json!([p.bucket(&owner.id())]));
    let reply = push::open_hint_b64(&p, rm["h"].as_str().unwrap()).unwrap();
    assert_eq!(
        (&reply.id, &reply.to, reply.thread.as_deref()),
        (&comment.id, &vec![owner.id()], Some(post.id.as_str()))
    );
    assert_eq!(
        push::hint_shows(
            &reply,
            &owner.id(),
            &chat_o.roster(),
            &[PushKind::ReplyToMe],
            now()
        ),
        Some(PushKind::ReplyToMe)
    );

    // A reply to a comment wakes the comment's writer: the parent's, at any depth.
    eventually("the comment, heard", || {
        chat_o.messages().iter().any(|m| m.id == comment.id)
    })
    .await;
    let answer = chat_o
        .send_with("Support", Some(&comment.id), Some(&post.id))
        .await
        .unwrap();
    eventually("the answer's hint", || {
        hub.sent(&owner.id(), "hint").len() == 2
    })
    .await;
    let back =
        push::open_hint_b64(&p, hub.sent(&owner.id(), "hint")[1]["h"].as_str().unwrap()).unwrap();
    assert_eq!(
        (&back.id, &back.to, &back.kinds),
        (&answer.id, &vec![reader.id()], &vec![PushKind::ReplyToMe])
    );

    // A member's own post wakes nobody; nor a comment answering oneself; nor what the automod holds.
    let before = hub.count();
    chat_r.send("gm").await.unwrap();
    chat_o
        .send_with("me again", Some(&post.id), Some(&post.id))
        .await
        .unwrap();
    let held = chat_r
        .send_with("you are a stupid bitch", None, Some(&post.id))
        .await
        .unwrap();
    assert_eq!(
        held.automod.map(|v| v.action),
        Some(uplink_core::AutomodAction::Hold)
    );
    let blocked = chat_r
        .send_with("kill yourself", None, Some(&post.id))
        .await;
    assert!(matches!(&blocked, Err(Error::Blocked(_))), "{blocked:?}");
    assert!(blocked
        .unwrap_err()
        .to_string()
        .starts_with("blocked by the automod: "));
    chat_o.unregister_push().await.unwrap();
    assert_eq!(hub.count(), before + 1);
    assert_eq!(
        hub.sent(&owner.id(), "unreg"),
        vec![json!({"by": owner.id(), "push": "unreg", "s": p.scope})]
    );
}

#[tokio::test]
async fn put_out_of_the_space_a_device_takes_itself_off_its_pushes() {
    let (hub, url) = PushHub::start(true).await;
    let (owner, reader) = (Keys::generate(), Keys::generate());
    let space = Space::create("Kick", Some(&owner));
    let chat_o = chat(&url, &owner, &space, "Owner").await;
    let chat_r = chat(&url, &reader, &space, "Reader").await;
    let mut rx = chat_r.events();
    chat_o.remove(&reader.id()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(rx.recv().await, Ok(ChatEvent::Removed { .. })) {}
    })
    .await
    .unwrap();
    eventually("the unregistering", || {
        hub.sent(&reader.id(), "unreg").len() == 1
    })
    .await;
    assert_eq!(
        hub.sent(&reader.id(), "unreg")[0]["s"],
        chat_r.push_keys().scope
    );
}

#[tokio::test]
async fn a_relay_that_sends_no_pushes_is_told_nothing() {
    let (hub, url) = PushHub::start(false).await;
    let owner = Keys::generate();
    let c = chat(
        &url,
        &owner,
        &Space::create("Plain", Some(&owner)),
        "Leader",
    )
    .await;
    c.send("A post").await.unwrap();
    let reg = PushRegistration {
        platform: Platform::Apns,
        token: "ab".repeat(32),
        wants: vec![PushKind::LeaderPost],
        env: None,
        app: None,
        ios: None,
    };
    let refused = c.register_push(&reg).await;
    assert!(
        matches!(&refused, Err(Error::Refused(why)) if why.contains("sends no pushes")),
        "{refused:?}"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(hub.count(), 0);
}
