//! A connection to a relay's hub (`wss://<host>/hub`): signing in with an install's key, rooms, packets to one
//! person and to a room, presence, and the directory. The protocol is the docs' "The hub"
//! (satellite.im/docs/developer/hub/); the relay's side is `relay/lib/hub.dart`, the app's `lib/net/hub_carrier.dart`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as Ws;

use crate::crypto::Keys;
use crate::Error;

/// Binary frames' first byte.
pub mod kind {
    /// A packet to one person.
    pub const TO_PEER: u8 = 0x01;
    /// A packet to a room.
    pub const TO_ROOM: u8 = 0x02;
    /// A packet to a room that the hub keeps for whoever joins later. Handed on as [TO_ROOM].
    pub const TO_ROOM_KEPT: u8 = 0x03;
    /// A reaction in a room, 512 bytes at most.
    pub const TO_ROOM_REACTION: u8 = 0x04;
    /// A packet a name sent itself, with the device that sent it.
    pub const FROM_DEVICE: u8 = 0x07;
    /// A packet to one in a room alone. Arrives as [TO_ROOM].
    pub const TO_ROOM_ONE: u8 = 0x09;
}

/// The TLS a `wss://` hub is reached over. Its cryptography is named here, as rustls has none of its own by default and
/// stops the program when a build holds none, or two: what else a program is built with must not decide that.
#[allow(deprecated)] // ring lacks post-quantum TLS; what is said is sealed end to end before TLS, and ring builds anywhere
fn tls() -> Result<tokio_tungstenite::Connector, Error> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| Error::Other(format!("tls: {e}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(tokio_tungstenite::Connector::Rustls(Arc::new(config)))
}

/// What the hub says, as it says it.
#[derive(Clone, Debug)]
pub enum HubEvent {
    /// A sealed packet from one person.
    Packet { from: String, payload: Vec<u8> },
    /// A sealed packet said in a room.
    RoomPacket {
        room: String,
        from: String,
        payload: Vec<u8>,
    },
    /// A reaction said in a room.
    RoomReaction {
        room: String,
        from: String,
        payload: Vec<u8>,
    },
    /// A name's first device came into a room.
    RoomCame { room: String, id: String },
    /// A name's last device left a room.
    RoomWent { room: String, id: String },
    /// A watched name came, went, was put away or became busy.
    Presence {
        id: String,
        here: bool,
        at: Option<u64>,
    },
    /// An answer from the directory (`{"dir": …}`).
    Dir(Value),
    /// Any other text frame.
    Text(Value),
    /// The connection closed: `code` is the close code the hub gave (4409: a newer connection took its place, from the
    /// same name and device, or any where the name has too many), `None` where this side closed it or none was given.
    Closed { code: Option<u16> },
}

/// What the hub said of itself in its hello.
#[derive(Clone, Debug, Default)]
pub struct HubInfo {
    /// It takes reactions ([kind::TO_ROOM_REACTION]).
    pub react: bool,
    /// It takes a packet to one in a room ([kind::TO_ROOM_ONE]).
    pub room_one: bool,
    /// It sends push notifications: it takes registrations and hints (`PROTOCOL.md`, "Push").
    pub push: bool,
    /// The sign-in bound to a host.
    pub v2: bool,
    /// Its clock and when it started, in milliseconds.
    pub now: u64,
    pub since: u64,
    /// How many packets it held for this name, handed over right after signing in.
    pub held: u64,
}

struct Inner {
    keys: Keys,
    id: String,
    device: String,
    info: HubInfo,
    out: mpsc::UnboundedSender<Ws>,
    events: broadcast::Sender<HubEvent>,
    joins: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    seq: AtomicU32,
    closing: AtomicBool,
}

/// A signed-in connection to a hub. Cheap to clone: every clone is the same connection.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("id", &self.inner.id)
            .field("device", &self.inner.device)
            .finish()
    }
}

/// How to connect, where the defaults won't do.
#[derive(Clone, Debug, Default)]
pub struct ConnectOptions {
    /// Sign in to a hub that offers only the v1 sign-in, which names no hub: a hub answering it could sign in with
    /// the answer, as this install, at any other v1 hub. Off by default: such a hub is refused.
    pub allow_v1: bool,
    /// Take `ws://` (no TLS) for a host that isn't this machine. Off by default.
    pub allow_insecure: bool,
}

/// The largest message taken from a hub: what it holds is 64 KB a packet; its other answers are bigger.
const MESSAGE_MOST: usize = 16 << 20;
/// The fewest bytes a hub's number may have: with fewer, a signature over it could be used twice.
const NONCE_LEAST: usize = 16;

/// The host a v2 sign-in names: lower case, with its port where it is not the scheme's own (`ws` 80, `wss` 443).
fn host_of(url: &url::Url) -> Result<String, Error> {
    let host = url.host_str().unwrap_or_default().to_lowercase();
    let own = match url.scheme() {
        "wss" | "https" => Some(443),
        "ws" | "http" => Some(80),
        _ => None,
    };
    let host = match url.port() {
        Some(p) if Some(p) != own => format!("{host}:{p}"),
        _ => host,
    };
    if host.len() > 255 {
        return Err(Error::Other("a hub's host is 255 bytes at most".into()));
    }
    Ok(host)
}

/// Whether `url` is on this machine: where `ws://` is taken without asking.
fn is_local(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(a)) => a.is_loopback(),
        Some(url::Host::Ipv6(a)) => a.is_loopback(),
        None => false,
    }
}

/// What an install signs to sign in: `ghost-hub v1 ` and the hub's number, or with `v2` the host bound in.
pub fn sign_in_message(nonce: &[u8], host: Option<&str>) -> Vec<u8> {
    match host {
        Some(h) => {
            let h = h.to_lowercase();
            let mut m = b"ghost-hub v2 ".to_vec();
            m.push(h.len() as u8);
            m.extend_from_slice(h.as_bytes());
            m.extend_from_slice(nonce);
            m
        }
        None => [b"ghost-hub v1 ".as_slice(), nonce].concat(),
    }
}

impl Hub {
    /// Opens `url` (`wss://satellite.im/hub`, or `ws://127.0.0.1:8787/hub` for a relay of your own) and signs in as
    /// `keys`, as the device `device` (64 characters at most; one name may be signed in from 8 devices at once).
    ///
    /// Refuses a hub that offers only the v1 sign-in, and `ws://` to another machine: [Hub::connect_with] for those.
    pub async fn connect(url: &str, keys: Keys, device: &str) -> Result<Hub, Error> {
        Hub::connect_with(url, keys, device, ConnectOptions::default()).await
    }

    /// [Hub::connect] with options.
    pub async fn connect_with(
        url: &str,
        keys: Keys,
        device: &str,
        options: ConnectOptions,
    ) -> Result<Hub, Error> {
        let parsed =
            url::Url::parse(url).map_err(|e| Error::Other(format!("not an address: {e}")))?;
        if parsed.scheme() == "ws" && !options.allow_insecure && !is_local(&parsed) {
            return Err(Error::Other(
                "ws:// (no TLS) is taken only for this machine: use wss://, or allow_insecure"
                    .into(),
            ));
        }
        let host = host_of(&parsed)?;
        let mut config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
        config.max_message_size = Some(MESSAGE_MOST);
        config.max_frame_size = Some(MESSAGE_MOST);
        let (ws, _) = tokio_tungstenite::connect_async_tls_with_config(
            url,
            Some(config),
            false,
            Some(tls()?),
        )
        .await?;
        let (mut sink, mut stream) = ws.split();

        // The hub speaks first, with a number made for this connection.
        let hello = next_json(&mut stream).await?;
        let nonce = hello["hello"]
            .as_str()
            .and_then(|h| hex::decode(h).ok())
            .ok_or_else(|| Error::Other("no hello".into()))?;
        if nonce.len() < NONCE_LEAST {
            return Err(Error::Other("the hub's number is too short to sign".into()));
        }
        let v2 = hello["v2"] == true;
        if !v2 && !options.allow_v1 {
            return Err(Error::Refused(
                "this hub offers only the v1 sign-in, which another hub could answer as this install (allow_v1 takes it)"
                    .into(),
            ));
        }
        let sig = keys.sign(&sign_in_message(&nonce, v2.then_some(host.as_str())));
        let mut sign_in = json!({"id": keys.id(), "key": B64.encode(keys.public()), "sig": B64.encode(sig), "device": device});
        if v2 {
            sign_in["v"] = 2.into();
            sign_in["host"] = host.into();
        }
        sink.send(Ws::Text(sign_in.to_string())).await?;

        let answer = next_json(&mut stream).await?;
        if answer["ok"] != true {
            return Err(Error::Refused(
                answer["err"].as_str().unwrap_or("signing in").to_string(),
            ));
        }
        let info = HubInfo {
            react: hello["react"] == true,
            room_one: answer["one"] == true || hello["one"] == true,
            push: hello["push"] == true || answer["push"] == true,
            v2,
            now: answer["now"].as_u64().unwrap_or(0),
            since: answer["since"].as_u64().unwrap_or(0),
            held: answer["held"].as_u64().unwrap_or(0),
        };

        let (out, mut out_rx) = mpsc::unbounded_channel::<Ws>();
        let (events, _) = broadcast::channel(4096);
        let inner = Arc::new(Inner {
            id: keys.id(),
            keys,
            device: device.to_string(),
            info,
            out,
            events,
            joins: Mutex::new(HashMap::new()),
            seq: AtomicU32::new(1),
            closing: AtomicBool::new(false),
        });

        // The writer: everything said goes out in order.
        tokio::spawn(async move {
            while let Some(m) = out_rx.recv().await {
                let close = matches!(m, Ws::Close(_));
                if sink.send(m).await.is_err() || close {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        // The reader.
        let weak = Arc::downgrade(&inner);
        tokio::spawn(async move {
            let mut code = None;
            while let Some(Ok(m)) = stream.next().await {
                let Some(inner) = weak.upgrade() else { break };
                match m {
                    Ws::Binary(b) => {
                        if let Some(e) = read_binary(&b) {
                            let _ = inner.events.send(e);
                        }
                    }
                    Ws::Text(t) => {
                        if let Ok(v) = serde_json::from_str::<Value>(&t) {
                            inner.read_text(v);
                        }
                    }
                    Ws::Close(frame) => {
                        code = frame.map(|f| u16::from(f.code));
                        break;
                    }
                    _ => {}
                }
            }
            if let Some(inner) = weak.upgrade() {
                let code = code.filter(|_| !inner.closing.load(Ordering::Relaxed));
                let _ = inner.events.send(HubEvent::Closed { code });
            }
        });

        Ok(Hub { inner })
    }

    /// This install's name on the hub.
    pub fn id(&self) -> &str {
        &self.inner.id
    }

    /// This install's keys.
    pub fn keys(&self) -> &Keys {
        &self.inner.keys
    }

    /// Which device this connection is.
    pub fn device(&self) -> &str {
        &self.inner.device
    }

    /// What the hub said of itself.
    pub fn info(&self) -> &HubInfo {
        &self.inner.info
    }

    /// Everything the hub says from now on.
    pub fn events(&self) -> broadcast::Receiver<HubEvent> {
        self.inner.events.subscribe()
    }

    fn text(&self, v: Value) -> Result<(), Error> {
        self.inner
            .out
            .send(Ws::Text(v.to_string()))
            .map_err(|_| Error::Closed)
    }

    fn binary(&self, b: Vec<u8>) -> Result<(), Error> {
        self.inner
            .out
            .send(Ws::Binary(b))
            .map_err(|_| Error::Closed)
    }

    /// Sends any JSON frame as it is: for the parts of the protocol this crate has no method for yet.
    pub fn send_json(&self, v: Value) -> Result<(), Error> {
        self.text(v)
    }

    /// Joins `room` (32 hex digits) with `token` (64 hex digits): the first to join sets the token. `read_only` is
    /// the `ro` object of a read-only room. Answers the names of the others in it.
    pub async fn join(
        &self,
        room: &str,
        token: &str,
        read_only: Option<Value>,
    ) -> Result<Vec<String>, Error> {
        let mut fields = serde_json::Map::new();
        if let Some(ro) = read_only {
            fields.insert("ro".into(), ro);
        }
        let answer = self.join_with(room, token, fields).await?;
        Ok(answer["members"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Joins `room` with `token` and `fields` besides (`mo` for a members-only room, say), and answers the hub's whole
    /// answer: `members`, and `mo: true` where the hub checks a members-only room's list.
    pub async fn join_with(
        &self,
        room: &str,
        token: &str,
        fields: serde_json::Map<String, Value>,
    ) -> Result<Value, Error> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .joins
            .lock()
            .unwrap()
            .insert(room.to_string(), tx);
        let mut j = json!({"join": room, "token": token});
        for (k, v) in fields {
            j[k] = v;
        }
        self.text(j)?;
        let answer = tokio::time::timeout(Duration::from_secs(15), rx)
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Closed)?;
        if answer["ok"] != true {
            return Err(Error::Refused(
                answer["err"].as_str().unwrap_or("join").to_string(),
            ));
        }
        Ok(answer)
    }

    /// Leaves `room`.
    pub fn leave(&self, room: &str) -> Result<(), Error> {
        self.text(json!({"leave": room}))
    }

    /// Says `payload` (already sealed) to everyone else in `room`; with `keep` the hub also keeps it for whoever
    /// joins later (300 frames, 7 days or more as the relay is set).
    pub fn send_room(&self, room: &str, payload: &[u8], keep: bool) -> Result<(), Error> {
        let mut f = vec![if keep {
            kind::TO_ROOM_KEPT
        } else {
            kind::TO_ROOM
        }];
        f.extend(hex::decode(room).map_err(|_| Error::Other("bad room".into()))?);
        f.extend_from_slice(payload);
        self.binary(f)
    }

    /// Says `payload` in `room` to the devices of `to` alone, where the hub takes that ([HubInfo::room_one]); to
    /// everyone otherwise, as the app does.
    pub fn send_room_to(&self, room: &str, to: &str, payload: &[u8]) -> Result<(), Error> {
        if !self.inner.info.room_one {
            return self.send_room(room, payload, false);
        }
        let mut f = vec![kind::TO_ROOM_ONE];
        f.extend(hex::decode(room).map_err(|_| Error::Other("bad room".into()))?);
        f.extend(hex::decode(to).map_err(|_| Error::Other("bad name".into()))?);
        f.extend_from_slice(payload);
        self.binary(f)
    }

    /// A reaction in `room`: 512 bytes at most, kept, and the one thing a reader in a read-only room may say to all.
    pub fn send_reaction(&self, room: &str, payload: &[u8]) -> Result<(), Error> {
        let mut f = vec![if self.inner.info.react {
            kind::TO_ROOM_REACTION
        } else {
            kind::TO_ROOM_KEPT
        }];
        f.extend(hex::decode(room).map_err(|_| Error::Other("bad room".into()))?);
        f.extend_from_slice(payload);
        self.binary(f)
    }

    /// A packet (already sealed) to every device of the name `to`; held for them while they are away. Answers the
    /// number the hub's ack will carry.
    pub fn send_to(&self, to: &str, payload: &[u8]) -> Result<u32, Error> {
        let seq = self.inner.seq.fetch_add(1, Ordering::Relaxed);
        let mut f = vec![kind::TO_PEER];
        f.extend_from_slice(&seq.to_be_bytes());
        f.extend(hex::decode(to).map_err(|_| Error::Other("bad name".into()))?);
        f.extend_from_slice(payload);
        self.binary(f)?;
        Ok(seq)
    }

    /// Asks to be told when these names come and go (500 at most for a connection).
    pub fn watch(&self, ids: &[&str]) -> Result<(), Error> {
        self.text(json!({"watch": ids}))
    }

    /// Who holds a username: their name and public key (base64), or `None`.
    pub async fn whois(&self, username: &str) -> Result<Option<(String, String)>, Error> {
        let mut rx = self.events();
        let name = username.trim().trim_start_matches('@').to_lowercase();
        self.text(json!({"dir": "whois", "name": name}))?;
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match rx.recv().await {
                    Ok(HubEvent::Dir(v)) if v["dir"] == "whois" && v["name"] == name.as_str() => {
                        return Ok(v)
                    }
                    Ok(HubEvent::Dir(v)) if v["dir"] == "err" && v["about"] == "whois" => {
                        return Err(Error::Refused(
                            v["err"].as_str().unwrap_or("whois").to_string(),
                        ))
                    }
                    Ok(HubEvent::Closed { .. }) => return Err(Error::Closed),
                    Err(broadcast::error::RecvError::Closed) => return Err(Error::Closed),
                    _ => {}
                }
            }
        })
        .await
        .map_err(|_| Error::Timeout)??;
        if answer["none"] == true {
            return Ok(None);
        }
        Ok(Some((
            answer["id"].as_str().unwrap_or_default().into(),
            answer["key"].as_str().unwrap_or_default().into(),
        )))
    }

    /// Closes the connection.
    pub fn close(&self) {
        self.inner.closing.store(true, Ordering::Relaxed);
        let _ = self.inner.out.send(Ws::Close(None));
    }
}

impl Inner {
    fn read_text(&self, v: Value) {
        if let Some(room) = v["room"].as_str() {
            if v.get("ok").is_some() {
                if let Some(tx) = self.joins.lock().unwrap().remove(room) {
                    let _ = tx.send(v);
                }
                return;
            }
            if let Some(id) = v["came"].as_str() {
                let _ = self.events.send(HubEvent::RoomCame {
                    room: room.into(),
                    id: id.into(),
                });
                return;
            }
            if let Some(id) = v["went"].as_str() {
                let _ = self.events.send(HubEvent::RoomWent {
                    room: room.into(),
                    id: id.into(),
                });
                return;
            }
        }
        if v.get("dir").is_some() {
            let _ = self.events.send(HubEvent::Dir(v));
            return;
        }
        if let Some(id) = v["came"].as_str() {
            let _ = self.events.send(HubEvent::Presence {
                id: id.into(),
                here: true,
                at: None,
            });
            return;
        }
        if let Some(id) = v["went"].as_str() {
            let _ = self.events.send(HubEvent::Presence {
                id: id.into(),
                here: false,
                at: v["at"].as_u64(),
            });
            return;
        }
        let _ = self.events.send(HubEvent::Text(v));
    }
}

/// The next text frame, as JSON, within ten seconds.
async fn next_json<S>(stream: &mut S) -> Result<Value, Error>
where
    S: futures_util::Stream<Item = Result<Ws, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(m) = stream.next().await {
            if let Ws::Text(t) = m? {
                return serde_json::from_str(&t).map_err(|e| Error::Other(e.to_string()));
            }
        }
        Err(Error::Closed)
    })
    .await
    .map_err(|_| Error::Timeout)?
}

fn read_binary(b: &[u8]) -> Option<HubEvent> {
    match *b.first()? {
        kind::TO_PEER if b.len() > 17 => Some(HubEvent::Packet {
            from: hex::encode(&b[1..17]),
            payload: b[17..].to_vec(),
        }),
        kind::FROM_DEVICE if b.len() > 18 => {
            let n = b[17] as usize;
            let start = 18 + n;
            (b.len() > start).then(|| HubEvent::Packet {
                from: hex::encode(&b[1..17]),
                payload: b[start..].to_vec(),
            })
        }
        kind::TO_ROOM if b.len() > 33 => Some(HubEvent::RoomPacket {
            room: hex::encode(&b[1..17]),
            from: hex::encode(&b[17..33]),
            payload: b[33..].to_vec(),
        }),
        kind::TO_ROOM_REACTION if b.len() > 33 => Some(HubEvent::RoomReaction {
            room: hex::encode(&b[1..17]),
            from: hex::encode(&b[17..33]),
            payload: b[33..].to_vec(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_keeps_its_port_where_it_is_not_the_schemes_own() {
        let of = |u: &str| host_of(&url::Url::parse(u).unwrap());
        assert_eq!(of("wss://Satellite.IM/hub").unwrap(), "satellite.im");
        assert_eq!(of("wss://satellite.im:443/hub").unwrap(), "satellite.im");
        assert_eq!(of("ws://h:443/hub").unwrap(), "h:443");
        assert_eq!(of("ws://127.0.0.1:8787/hub").unwrap(), "127.0.0.1:8787");
        assert!(of(&format!("wss://{}/hub", "a.".repeat(140))).is_err());
    }

    #[tokio::test]
    async fn plain_ws_is_for_this_machine() {
        for u in [
            "ws://localhost:1/",
            "ws://dev.localhost/",
            "ws://127.3.2.1/",
            "ws://[::1]/",
        ] {
            assert!(is_local(&url::Url::parse(u).unwrap()), "{u}");
        }
        let e = Hub::connect("ws://relay.example/hub", Keys::generate(), "t")
            .await
            .unwrap_err();
        assert!(e.to_string().contains("ws://"), "{e}");
    }

    #[test]
    fn v2_message_binds_the_host() {
        let m = sign_in_message(&[7u8; 32], Some("Satellite.im"));
        assert_eq!(&m[..13], b"ghost-hub v2 ");
        assert_eq!(m[13], 12);
        assert_eq!(&m[14..26], b"satellite.im");
        assert_eq!(m.len(), 26 + 32);
    }
}
