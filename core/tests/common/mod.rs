//! A relay in this process for the integration tests, and someone on it (`Tester`).
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as Ws;
use uplink_core::members::MembersState;
use uplink_core::{ChatEvent, Hub, Invite, Keys, Space, SpaceChat};

// --- a relay in this process ---

#[derive(Default)]
pub struct Relay {
    pub conns: HashMap<u64, (String, mpsc::UnboundedSender<Ws>)>,
    pub rooms: HashMap<String, HashSet<u64>>,
    pub kept: HashMap<String, Vec<Vec<u8>>>,
    pub held: HashMap<String, Vec<Vec<u8>>>,
    /// Every room packet said: room, sender, payload.
    pub frames: Vec<(String, String, Vec<u8>)>,
    pub joins: Vec<Value>,
    /// Push registrations, by scope: who is registered there.
    pub regs: HashMap<String, HashSet<String>>,
    /// Every hint handed in: its scope, its sealed `h`, and who it would wake.
    pub hints: Vec<(String, String, Vec<String>)>,
    pub next: u64,
}

pub type Shared = Arc<Mutex<Relay>>;

pub async fn relay() -> (String, Shared) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/hub", listener.local_addr().unwrap());
    let r: Shared = Arc::default();
    let r2 = r.clone();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve(sock, r2.clone()));
        }
    });
    (url, r)
}

async fn serve(sock: tokio::net::TcpStream, r: Shared) {
    let Ok(ws) = tokio_tungstenite::accept_async(sock).await else {
        return;
    };
    let (mut sink, mut stream) = ws.split();
    let hello = json!({"hello": "ab".repeat(16), "v2": true, "one": true, "push": true});
    if sink.send(Ws::Text(hello.to_string())).await.is_err() {
        return;
    }
    let id = loop {
        match stream.next().await {
            Some(Ok(Ws::Text(t))) => {
                break serde_json::from_str::<Value>(&t).unwrap()["id"]
                    .as_str()
                    .unwrap()
                    .to_string()
            }
            Some(Ok(_)) => continue,
            _ => return,
        }
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<Ws>();
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(m).await.is_err() {
                break;
            }
        }
    });
    let _ = tx.send(Ws::Text(json!({"ok": true}).to_string()));
    let me = {
        let mut g = r.lock().unwrap();
        g.next += 1;
        let me = g.next;
        g.conns.insert(me, (id.clone(), tx.clone()));
        for p in g.held.remove(&id).unwrap_or_default() {
            let _ = tx.send(Ws::Binary(p));
        }
        me
    };
    while let Some(Ok(m)) = stream.next().await {
        let mut g = r.lock().unwrap();
        match m {
            Ws::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                if let Some(about) = v["push"].as_str() {
                    let scope = v["s"].as_str().unwrap_or_default().to_string();
                    match about {
                        "reg" => {
                            g.regs.entry(scope.clone()).or_default().insert(id.clone());
                        }
                        "unreg" => {
                            if let Some(set) = g.regs.get_mut(&scope) {
                                set.remove(&id);
                            }
                        }
                        "hint" => {
                            let to: Vec<String> = g
                                .regs
                                .get(&scope)
                                .map(|r| r.iter().filter(|x| **x != id).cloned().collect())
                                .unwrap_or_default();
                            let h = v["h"].as_str().unwrap_or_default().to_string();
                            g.hints.push((scope.clone(), h, to));
                        }
                        _ => {}
                    }
                    let _ = tx.send(Ws::Text(
                        json!({"push": "ok", "about": about, "s": v["s"]}).to_string(),
                    ));
                } else if let Some(room) = v["join"].as_str() {
                    g.joins.push(v.clone());
                    g.rooms.entry(room.into()).or_default().insert(me);
                    let _ = tx.send(Ws::Text(
                        json!({"room": room, "ok": true, "members": []}).to_string(),
                    ));
                    for k in g.kept.get(room).cloned().unwrap_or_default() {
                        let _ = tx.send(Ws::Binary(k));
                    }
                } else if let Some(room) = v["leave"].as_str() {
                    if let Some(set) = g.rooms.get_mut(room) {
                        set.remove(&me);
                    }
                }
            }
            Ws::Binary(b) => match b[0] {
                0x02 | 0x03 | 0x09 => {
                    let room = hex::encode(&b[1..17]);
                    let (to, payload) = if b[0] == 0x09 {
                        (Some(hex::encode(&b[17..33])), b[33..].to_vec())
                    } else {
                        (None, b[17..].to_vec())
                    };
                    if !g.rooms.get(&room).is_some_and(|s| s.contains(&me)) {
                        continue;
                    }
                    let mut f = vec![0x02];
                    f.extend(&b[1..17]);
                    f.extend(hex::decode(&id).unwrap());
                    f.extend(&payload);
                    g.frames.push((room.clone(), id.clone(), payload));
                    if b[0] == 0x03 {
                        g.kept.entry(room.clone()).or_default().push(f.clone());
                    }
                    for c in g.rooms[&room].clone() {
                        let (cid, ctx) = &g.conns[&c];
                        if c != me && to.as_ref().is_none_or(|t| t == cid) {
                            let _ = ctx.send(Ws::Binary(f.clone()));
                        }
                    }
                }
                0x01 => {
                    let to = hex::encode(&b[5..21]);
                    let mut f = vec![0x01];
                    f.extend(hex::decode(&id).unwrap());
                    f.extend(&b[21..]);
                    let mut there = false;
                    for (cid, ctx) in g.conns.values() {
                        if *cid == to {
                            let _ = ctx.send(Ws::Binary(f.clone()));
                            there = true;
                        }
                    }
                    if !there {
                        g.held.entry(to).or_default().push(f);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    let mut g = r.lock().unwrap();
    g.conns.remove(&me);
    for set in g.rooms.values_mut() {
        set.remove(&me);
    }
}

pub struct Tester {
    pub keys: Keys,
    pub hub: Hub,
    pub invites: Arc<Mutex<Vec<Invite>>>,
    pub chat: Option<SpaceChat>,
    pub events: Arc<Mutex<Vec<ChatEvent>>>,
}

impl Tester {
    pub async fn new(url: &str, keys: Option<Keys>) -> Tester {
        let keys = keys.unwrap_or_else(Keys::generate);
        let hub = Hub::connect(url, keys.clone(), "t").await.unwrap();
        let invites: Arc<Mutex<Vec<Invite>>> = Arc::default();
        let i2 = invites.clone();
        SpaceChat::on_invite(&hub, move |i| i2.lock().unwrap().push(i));
        Tester {
            keys,
            hub,
            invites,
            chat: None,
            events: Arc::default(),
        }
    }

    pub async fn open(&mut self, space: Space, st: Option<MembersState>) {
        let chat = SpaceChat::open_with(&self.hub, space, "x", None, st)
            .await
            .unwrap();
        let mut rx = chat.events();
        let ev = self.events.clone();
        tokio::spawn(async move {
            while let Ok(e) = rx.recv().await {
                ev.lock().unwrap().push(e);
            }
        });
        self.chat = Some(chat);
    }

    pub async fn open_invite(&mut self) {
        let invites = self.invites.clone();
        eventually(|| !invites.lock().unwrap().is_empty()).await;
        let i = self.invites.lock().unwrap().last().cloned().unwrap();
        self.open(i.space, Some(i.members)).await;
    }

    pub fn chat(&self) -> &SpaceChat {
        self.chat.as_ref().unwrap()
    }

    pub fn texts(&self) -> Vec<String> {
        self.chat().messages().into_iter().map(|m| m.text).collect()
    }

    pub fn removed(&self) -> bool {
        self.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ChatEvent::Removed { .. }))
    }
}

pub async fn eventually(ok: impl Fn() -> bool) {
    for _ in 0..300 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("not in time");
}

pub async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

/// Hands `payload` (sealed) to everyone in `room` as if `from` (an id) said it.
pub fn inject(r: &Shared, room: &str, from: &str, payload: &[u8]) {
    let g = r.lock().unwrap();
    let mut f = vec![0x02];
    f.extend(hex::decode(room).unwrap());
    f.extend(hex::decode(from).unwrap());
    f.extend(payload);
    for c in g.rooms.get(room).cloned().unwrap_or_default() {
        let _ = g.conns[&c].1.send(Ws::Binary(f.clone()));
    }
}
