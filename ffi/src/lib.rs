//! The C interface to Uplink for game engines: what `include/uplink.h` declares, over `uplink-core`.
//!
//! Everything the network does runs on a Tokio runtime the client owns, and is queued as [Ev]s that `uplink_poll`
//! hands over on the game's main thread: the library never calls into the game.
//!
//! Voice is stubbed (see `README.md`): the call's room, its members and their flags are real; sound is not sent or
//! received, as WebRTC and Opus are not in the Rust core yet. The microphone drives the talking flag, and loopback plays
//! it back under this client's own id.

#![allow(non_camel_case_types)]
#![allow(clippy::missing_safety_doc)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::{c_char, c_int, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::runtime::Runtime;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;
use uplink_core::{
    crypto, AutomodAction, ChatEvent, Error, Hub, HubEvent, Keys, Message, Perm, Roster, Space, SpaceChat, SpaceKind,
    Verdict,
};

pub const ABI_VERSION: u32 = 1;

// --- results and the last error -------------------------------------------------------------------------------------

pub type uplink_result = c_int;
pub const UPLINK_OK: c_int = 0;
pub const UPLINK_ERR_ARGUMENT: c_int = 1;
pub const UPLINK_ERR_STATE: c_int = 2;
pub const UPLINK_ERR_NOT_ALLOWED: c_int = 3;
pub const UPLINK_ERR_BLOCKED: c_int = 4;
pub const UPLINK_ERR_BUFFER: c_int = 5;
pub const UPLINK_ERR_UNSUPPORTED: c_int = 6;
pub const UPLINK_ERR_INTERNAL: c_int = 7;

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

fn set_error(message: impl Into<String>) {
    let c = cstring(message.into());
    LAST_ERROR.with(|e| *e.borrow_mut() = c);
}

fn fail(code: c_int, message: impl Into<String>) -> c_int {
    set_error(message);
    code
}

fn code_of(e: &Error) -> c_int {
    match e {
        Error::BadKey | Error::BadLink => UPLINK_ERR_ARGUMENT,
        Error::NotAllowed(_) => UPLINK_ERR_NOT_ALLOWED,
        Error::Blocked(_) => UPLINK_ERR_BLOCKED,
        Error::Closed => UPLINK_ERR_STATE,
        _ => UPLINK_ERR_INTERNAL,
    }
}

fn from_error(e: Error) -> c_int {
    fail(code_of(&e), e.to_string())
}

/// Runs `f`, turning a panic into UPLINK_ERR_INTERNAL (or `otherwise`): a panic must not cross into C.
fn guard<R>(otherwise: R, f: impl FnOnce() -> R) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => {
            set_error("the library panicked");
            otherwise
        }
    }
}

fn cstring(s: String) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

unsafe fn text_in(p: *const c_char) -> Result<String, c_int> {
    if p.is_null() {
        return Err(fail(UPLINK_ERR_ARGUMENT, "a string was NULL"));
    }
    CStr::from_ptr(p)
        .to_str()
        .map(String::from)
        .map_err(|_| fail(UPLINK_ERR_ARGUMENT, "a string wasn't UTF-8"))
}

unsafe fn text_or_none(p: *const c_char) -> Result<Option<String>, c_int> {
    if p.is_null() {
        return Ok(None);
    }
    let s = text_in(p)?;
    Ok(if s.is_empty() { None } else { Some(s) })
}

/// Writes `s` and a NUL into `out`, of `len` bytes.
unsafe fn write_out(s: &str, out: *mut c_char, len: usize) -> c_int {
    if out.is_null() || len < s.len() + 1 {
        return fail(UPLINK_ERR_BUFFER, format!("{} bytes are needed", s.len() + 1));
    }
    std::ptr::copy_nonoverlapping(s.as_ptr(), out as *mut u8, s.len());
    *out.add(s.len()) = 0;
    UPLINK_OK
}

// --- events ---------------------------------------------------------------------------------------------------------

pub const EV_CONNECTED: u32 = 1;
pub const EV_DISCONNECTED: u32 = 2;
pub const EV_SPACE_JOINED: u32 = 3;
pub const EV_SPACE_FAILED: u32 = 4;
pub const EV_SPACE_LEFT: u32 = 5;
pub const EV_MESSAGE: u32 = 6;
pub const EV_EDITED: u32 = 7;
pub const EV_DELETED: u32 = 8;
pub const EV_HELD: u32 = 9;
pub const EV_RELEASED: u32 = 10;
pub const EV_SEND_FAILED: u32 = 11;
pub const EV_MEMBER_JOINED: u32 = 12;
pub const EV_MEMBER_LEFT: u32 = 13;
pub const EV_TYPING: u32 = 14;
pub const EV_ROSTER: u32 = 15;
pub const EV_CALL_JOINED: u32 = 16;
pub const EV_CALL_LEFT: u32 = 17;
pub const EV_CALL_MEMBER_JOINED: u32 = 18;
pub const EV_CALL_MEMBER_LEFT: u32 = 19;
pub const EV_CALL_MEMBER: u32 = 20;
pub const EV_TALKING: u32 = 21;
pub const EV_CALL_MUTED: u32 = 22;

pub const FLAG_MINE: u32 = 1 << 0;
pub const FLAG_SIGNED: u32 = 1 << 1;
pub const FLAG_EDITED: u32 = 1 << 2;
pub const FLAG_HELD: u32 = 1 << 3;
pub const FLAG_BANNED: u32 = 1 << 4;
pub const FLAG_TYPING: u32 = 1 << 5;
pub const FLAG_TALKING: u32 = 1 << 6;
pub const FLAG_MUTED: u32 = 1 << 7;
pub const FLAG_SILENCED: u32 = 1 << 8;
pub const FLAG_REPLY: u32 = 1 << 9;

/// `uplink_event`, as C sees it.
#[repr(C)]
pub struct uplink_event {
    pub type_: u32,
    pub flags: u32,
    pub space: u64,
    pub member_id: *const c_char,
    pub name: *const c_char,
    pub message_id: *const c_char,
    pub text: *const c_char,
    pub reply_to: *const c_char,
    pub link: *const c_char,
    pub at: u64,
    pub edited_at: u64,
    pub code: i32,
    pub automod_action: u32,
    pub automod_severity: u32,
    pub automod_category: *const c_char,
    pub automod_matched: *const c_char,
}

/// An event while it waits: owned.
#[derive(Clone, Debug, Default)]
struct Ev {
    ty: u32,
    flags: u32,
    space: u64,
    member_id: String,
    name: String,
    message_id: String,
    text: String,
    reply_to: String,
    link: String,
    at: u64,
    edited_at: u64,
    code: i32,
    automod_action: u32,
    automod_severity: u32,
    automod_category: String,
    automod_matched: String,
}

impl Ev {
    fn new(ty: u32, space: u64) -> Ev {
        Ev { ty, space, ..Ev::default() }
    }

    fn who(mut self, id: &str) -> Ev {
        self.member_id = id.to_string();
        self
    }

    fn text(mut self, t: impl Into<String>) -> Ev {
        self.text = t.into();
        self
    }

    fn flag(mut self, f: u32, on: bool) -> Ev {
        if on {
            self.flags |= f;
        }
        self
    }

    fn verdict(mut self, v: &Verdict) -> Ev {
        self.automod_action = action_code(v.action);
        self.automod_severity = v.severity as u32;
        if let Some(r) = v.reasons.first() {
            self.automod_category = r.category.clone();
            self.automod_matched = r.matched.clone();
        }
        self
    }

    fn message(space: u64, ty: u32, m: &Message, me: &str) -> Ev {
        let mut e = Ev::new(ty, space).who(&m.from).text(m.text.clone());
        e.name = m.name.clone();
        e.message_id = m.id.clone();
        e.at = m.at;
        e.edited_at = m.edited.unwrap_or(0);
        e.reply_to = m.reply_to.clone().unwrap_or_default();
        e = e
            .flag(FLAG_MINE, m.from == me)
            .flag(FLAG_SIGNED, m.signed)
            .flag(FLAG_EDITED, m.edited.is_some())
            .flag(FLAG_REPLY, m.reply_to.is_some());
        if let Some(v) = &m.automod {
            e = e.verdict(v).flag(FLAG_HELD, v.action == AutomodAction::Hold);
        }
        e
    }
}

fn action_code(a: AutomodAction) -> u32 {
    match a {
        AutomodAction::Allow => 0,
        AutomodAction::Hold => 1,
        AutomodAction::Block => 2,
    }
}

// --- the client -----------------------------------------------------------------------------------------------------

/// How loud the microphone must be (RMS, 0 to 1) to count as talking, and how long that holds after: as the TS call's.
const LOUD: f32 = 0.015;
const HOLD: Duration = Duration::from_millis(450);
/// Sound is held at this rate inside.
const RATE: u32 = 48_000;
/// The most loopback sound held: half a second.
const LOOP_MOST: usize = RATE as usize / 2;

#[derive(Default)]
struct CallMember {
    name: String,
    muted: bool,
    silenced: bool,
}

#[derive(Default)]
struct Voice {
    joining: bool,
    in_call: bool,
    /// This client's join, new each time it comes in, and when: for `moved` (PROTOCOL.md, "Calls").
    join: String,
    since: u64,
    muted: bool,
    /// May not speak: muted for everyone, or a role that doesn't speak.
    locked: bool,
    push_to_talk: bool,
    key_down: bool,
    loopback: bool,
    members: BTreeMap<String, CallMember>,
    /// Muted by this client alone.
    local_mutes: HashSet<String>,
    loud_at: Option<Instant>,
    talking: bool,
    level: f32,
    looped: VecDeque<f32>,
}

impl Voice {
    fn sending(&self) -> bool {
        self.in_call && !self.muted && !self.locked && (!self.push_to_talk || self.key_down)
    }
}

/// A space on a client.
struct Sp {
    handle: u64,
    space: Space,
    chat: Mutex<Option<SpaceChat>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    voice: Mutex<Voice>,
}

impl Sp {
    fn has_call(&self) -> bool {
        matches!(self.space.kind, SpaceKind::Voice | SpaceKind::Open)
    }

    fn chat(&self) -> Result<SpaceChat, c_int> {
        self.chat
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| fail(UPLINK_ERR_STATE, "the space isn't joined yet"))
    }
}

struct Shared {
    keys: Keys,
    id: String,
    device: String,
    hub: Mutex<Option<Hub>>,
    hub_task: Mutex<Option<JoinHandle<()>>>,
    queue: Mutex<VecDeque<Ev>>,
    spaces: Mutex<HashMap<u64, Arc<Sp>>>,
    next: AtomicU64,
    blocked: Mutex<HashSet<String>>,
}

impl Shared {
    fn push(&self, e: Ev) {
        self.queue.lock().unwrap().push_back(e);
    }

    fn space(&self, handle: u64) -> Result<Arc<Sp>, c_int> {
        self.spaces
            .lock()
            .unwrap()
            .get(&handle)
            .cloned()
            .ok_or_else(|| fail(UPLINK_ERR_STATE, "no such space on this client"))
    }

    fn hub(&self) -> Result<Hub, c_int> {
        self.hub
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| fail(UPLINK_ERR_STATE, "not connected"))
    }

    fn is_blocked(&self, id: &str) -> bool {
        self.blocked.lock().unwrap().contains(id)
    }

    /// Forgets a space: its tasks stop, and the hub's rooms are left.
    fn drop_space(&self, handle: u64) -> Option<Arc<Sp>> {
        let sp = self.spaces.lock().unwrap().remove(&handle)?;
        for t in sp.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        let in_call = std::mem::take(&mut *sp.voice.lock().unwrap()).in_call;
        if let Some(hub) = self.hub.lock().unwrap().clone() {
            if in_call {
                let _ = hub.leave(&sp.space.room());
            }
        }
        if let Some(chat) = sp.chat.lock().unwrap().take() {
            chat.close();
        }
        Some(sp)
    }
}

/// `uplink_client`. Every field is safe to reach from two threads at once (the main thread and the engine's audio
/// thread), so every function takes it by shared reference.
pub struct uplink_client {
    shared: Arc<Shared>,
    rt: Option<Runtime>,
    id_c: CString,
    /// The strings of the event last handed over.
    event_strings: Mutex<Vec<CString>>,
    /// The members as of the last uplink_member_count, and the strings of the one last handed over.
    members: Mutex<Vec<MemberSnap>>,
    member_strings: Mutex<Vec<CString>>,
}

impl uplink_client {
    fn rt(&self) -> &Runtime {
        self.rt.as_ref().expect("runtime")
    }
}

unsafe fn client<'a>(p: *const uplink_client) -> Result<&'a uplink_client, c_int> {
    p.as_ref().ok_or_else(|| fail(UPLINK_ERR_ARGUMENT, "the client was NULL"))
}

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(code) => return code,
        }
    };
}

// --- version, keys --------------------------------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn uplink_abi_version() -> u32 {
    ABI_VERSION
}

#[no_mangle]
pub extern "C" fn uplink_last_error() -> *const c_char {
    LAST_ERROR.with(|e| e.borrow().as_ptr())
}

#[no_mangle]
pub unsafe extern "C" fn uplink_keys_generate(out: *mut c_char, out_len: usize) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || write_out(&Keys::generate().scalar_hex(), out, out_len))
}

#[no_mangle]
pub unsafe extern "C" fn uplink_keys_id(secret_hex: *const c_char, out: *mut c_char, out_len: usize) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let secret = tri!(text_in(secret_hex));
        let keys = tri!(Keys::from_hex(&secret).map_err(from_error));
        write_out(&keys.id(), out, out_len)
    })
}

// --- the client -----------------------------------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn uplink_client_new(
    secret_hex: *const c_char,
    device: *const c_char,
    out: *mut *mut uplink_client,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        if out.is_null() {
            return fail(UPLINK_ERR_ARGUMENT, "out was NULL");
        }
        let secret = tri!(text_in(secret_hex));
        let device = tri!(text_in(device));
        let keys = tri!(Keys::from_hex(&secret).map_err(from_error));
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("uplink")
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => return fail(UPLINK_ERR_INTERNAL, format!("no runtime: {e}")),
        };
        let id = keys.id();
        let c = Box::new(uplink_client {
            id_c: cstring(id.clone()),
            shared: Arc::new(Shared {
                keys,
                id,
                device,
                hub: Mutex::new(None),
                hub_task: Mutex::new(None),
                queue: Mutex::new(VecDeque::new()),
                spaces: Mutex::new(HashMap::new()),
                next: AtomicU64::new(1),
                blocked: Mutex::new(HashSet::new()),
            }),
            rt: Some(rt),
            event_strings: Mutex::new(Vec::new()),
            members: Mutex::new(Vec::new()),
            member_strings: Mutex::new(Vec::new()),
        });
        *out = Box::into_raw(c);
        UPLINK_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_client_free(p: *mut uplink_client) {
    if p.is_null() {
        return;
    }
    guard((), || {
        let mut c = Box::from_raw(p);
        let handles: Vec<u64> = c.shared.spaces.lock().unwrap().keys().copied().collect();
        for h in handles {
            c.shared.drop_space(h);
        }
        if let Some(t) = c.shared.hub_task.lock().unwrap().take() {
            t.abort();
        }
        if let Some(hub) = c.shared.hub.lock().unwrap().take() {
            hub.close();
        }
        if let Some(rt) = c.rt.take() {
            rt.shutdown_background();
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_client_id(p: *const uplink_client) -> *const c_char {
    match p.as_ref() {
        Some(c) => c.id_c.as_ptr(),
        None => c"".as_ptr(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn uplink_connected(p: *const uplink_client) -> c_int {
    match p.as_ref() {
        Some(c) => c.shared.hub.lock().unwrap().is_some() as c_int,
        None => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn uplink_connect(p: *const uplink_client, url: *const c_char) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let url = tri!(text_in(url));
        if c.shared.hub.lock().unwrap().is_some() {
            return fail(UPLINK_ERR_STATE, "already connected");
        }
        let shared = c.shared.clone();
        let task = c.rt().spawn(async move {
            let hub = match Hub::connect(&url, shared.keys.clone(), &shared.device).await {
                Ok(h) => h,
                Err(e) => {
                    shared.push(Ev::new(EV_DISCONNECTED, 0).text(e.to_string()));
                    return;
                }
            };
            let events = hub.events();
            *shared.hub.lock().unwrap() = Some(hub.clone());
            shared.push(Ev::new(EV_CONNECTED, 0));
            hear_hub(shared, hub, events).await;
        });
        if let Some(old) = c.shared.hub_task.lock().unwrap().replace(task) {
            old.abort();
        }
        UPLINK_OK
    })
}

/// What the hub says that the chat doesn't hear: the call rooms' comings, goings and packets, and the connection closing.
async fn hear_hub(shared: Arc<Shared>, hub: Hub, mut events: tokio::sync::broadcast::Receiver<HubEvent>) {
    loop {
        let e = match events.recv().await {
            Ok(e) => e,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => HubEvent::Closed { code: None },
        };
        match e {
            HubEvent::Closed { code } => {
                *shared.hub.lock().unwrap() = None;
                let handles: Vec<u64> = shared.spaces.lock().unwrap().keys().copied().collect();
                for h in handles {
                    if let Some(sp) = shared.spaces.lock().unwrap().get(&h).cloned() {
                        if sp.voice.lock().unwrap().in_call {
                            shared.push(Ev::new(EV_CALL_LEFT, h).text("closed"));
                        }
                    }
                    // The hub is gone, so dropping leaves nothing on it.
                    shared.drop_space(h);
                    shared.push(Ev::new(EV_SPACE_LEFT, h).text("closed"));
                }
                let mut ev = Ev::new(EV_DISCONNECTED, 0).text("the connection closed");
                ev.code = code.map(i32::from).unwrap_or(0);
                shared.push(ev);
                return;
            }
            HubEvent::RoomCame { room, id } => {
                let Some(sp) = call_of(&shared, &room) else { continue };
                if id == shared.id {
                    continue;
                }
                let roster = sp.chat.lock().unwrap().as_ref().map(|c| c.roster());
                if roster.as_ref().is_some_and(|r| r.banned.contains(&id)) {
                    continue;
                }
                let silenced = roster.as_ref().map(|r| silenced(r, &id)).unwrap_or(false);
                let fresh = {
                    let mut v = sp.voice.lock().unwrap();
                    let fresh = !v.members.contains_key(&id);
                    v.members.entry(id.clone()).or_default().silenced = silenced;
                    fresh
                };
                if fresh {
                    shared.push(Ev::new(EV_CALL_MEMBER_JOINED, sp.handle).who(&id).flag(FLAG_SILENCED, silenced));
                }
                // To a newcomer, who this is.
                say_me(&hub, &sp, Some(&id));
            }
            HubEvent::RoomWent { room, id } => {
                let Some(sp) = call_of(&shared, &room) else { continue };
                if sp.voice.lock().unwrap().members.remove(&id).is_some() {
                    shared.push(Ev::new(EV_CALL_MEMBER_LEFT, sp.handle).who(&id));
                }
            }
            HubEvent::RoomPacket { room, from, payload } => {
                let Some(sp) = call_of(&shared, &room) else { continue };
                let Some(clear) = crypto::open(&sp.space.key(), &payload) else { continue };
                let Ok(said) = serde_json::from_slice::<Value>(&clear) else { continue };
                heard_in_call(&shared, &hub, &sp, &from, &said);
            }
            _ => {}
        }
    }
}

/// The space whose call (in it, or coming in) is `room`.
fn call_of(shared: &Shared, room: &str) -> Option<Arc<Sp>> {
    shared
        .spaces
        .lock()
        .unwrap()
        .values()
        .find(|sp| {
            let v = sp.voice.lock().unwrap();
            (v.in_call || v.joining) && sp.space.room() == room
        })
        .cloned()
}

fn silenced(r: &Roster, id: &str) -> bool {
    r.muted.contains(id) || !r.can(id, Perm::Speak)
}

/// Says `what` sealed under the space's key in its call's room, to `to` alone where given.
fn say_in_call(hub: &Hub, sp: &Sp, what: Value, to: Option<&str>) {
    let Ok(sealed) = crypto::seal(&sp.space.key(), what.to_string().as_bytes()) else { return };
    let room = sp.space.room();
    let _ = match to {
        Some(to) => hub.send_room_to(&room, to, &sealed),
        None => hub.send_room(&room, &sealed, false),
    };
}

fn say_me(hub: &Hub, sp: &Sp, to: Option<&str>) {
    let name = sp.chat.lock().unwrap().as_ref().map(|c| c.name()).unwrap_or_default();
    let muted = {
        let v = sp.voice.lock().unwrap();
        if !v.in_call {
            return;
        }
        v.muted || v.locked
    };
    let mut me = json!({"t": "me", "n": name, "m": muted, "v": false});
    if let Some(to) = to {
        me["to"] = to.into();
    }
    say_in_call(hub, sp, me, to);
}

/// What somebody said in a call: who they are (`me`), or that this key came in elsewhere (`moved`). Offers, answers
/// and ways to connect are for WebRTC, which isn't here yet (the stub): they are passed over.
fn heard_in_call(shared: &Shared, hub: &Hub, sp: &Sp, from: &str, said: &Value) {
    if let Some(to) = said["to"].as_str() {
        if to != shared.id {
            return;
        }
    }
    match said["t"].as_str() {
        Some("me") if from != shared.id => {
            let name: String = said["n"].as_str().unwrap_or("").chars().take(64).collect();
            let muted = said["m"].as_bool().unwrap_or(false);
            let roster = sp.chat.lock().unwrap().as_ref().map(|c| c.roster());
            if roster.as_ref().is_some_and(|r| r.banned.contains(from)) {
                return;
            }
            let mut v = sp.voice.lock().unwrap();
            let fresh = !v.members.contains_key(from);
            let m = v.members.entry(from.to_string()).or_default();
            m.name = name.clone();
            m.muted = muted;
            if let Some(r) = &roster {
                m.silenced = silenced(r, from);
            }
            let mut e = Ev::new(if fresh { EV_CALL_MEMBER_JOINED } else { EV_CALL_MEMBER }, sp.handle)
                .who(from)
                .flag(FLAG_MUTED, muted)
                .flag(FLAG_SILENCED, m.silenced);
            e.name = name;
            drop(v);
            shared.push(e);
        }
        Some("moved") if from == shared.id => {
            // Another device of this key came in: the later of the two stays.
            let at = said["at"].as_u64().unwrap_or(0);
            let j = said["j"].as_str().unwrap_or("").to_string();
            let leave = {
                let v = sp.voice.lock().unwrap();
                v.in_call && j != v.join && (at, j.as_str()) > (v.since, v.join.as_str())
            };
            if leave {
                leave_call(shared, hub, sp, "elsewhere");
            }
        }
        _ => {}
    }
}

fn leave_call(shared: &Shared, hub: &Hub, sp: &Sp, why: &str) {
    let was = {
        let mut v = sp.voice.lock().unwrap();
        let was = v.in_call || v.joining;
        v.in_call = false;
        v.joining = false;
        v.members.clear();
        v.talking = false;
        v.loud_at = None;
        v.looped.clear();
        was
    };
    if was {
        let _ = hub.leave(&sp.space.room());
        shared.push(Ev::new(EV_CALL_LEFT, sp.handle).text(why));
    }
}

// --- polling --------------------------------------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn uplink_poll(p: *const uplink_client, out: *mut uplink_event) -> c_int {
    guard(0, || {
        let Some(c) = p.as_ref() else { return 0 };
        if out.is_null() {
            return 0;
        }
        talk_timers(&c.shared);
        let Some(e) = c.shared.queue.lock().unwrap().pop_front() else {
            c.event_strings.lock().unwrap().clear();
            return 0;
        };
        let mut strings = c.event_strings.lock().unwrap();
        strings.clear();
        let mut s = |v: String| -> *const c_char {
            strings.push(cstring(v));
            strings.last().unwrap().as_ptr()
        };
        *out = uplink_event {
            type_: e.ty,
            flags: e.flags,
            space: e.space,
            member_id: s(e.member_id),
            name: s(e.name),
            message_id: s(e.message_id),
            text: s(e.text),
            reply_to: s(e.reply_to),
            link: s(e.link),
            at: e.at,
            edited_at: e.edited_at,
            code: e.code,
            automod_action: e.automod_action,
            automod_severity: e.automod_severity,
            automod_category: s(e.automod_category),
            automod_matched: s(e.automod_matched),
        };
        1
    })
}

/// Whether this client is talking: loud lately while its microphone is sent.
fn talk_timers(shared: &Shared) {
    let spaces: Vec<Arc<Sp>> = shared.spaces.lock().unwrap().values().cloned().collect();
    for sp in spaces {
        let mut v = sp.voice.lock().unwrap();
        let on = v.sending() && v.loud_at.is_some_and(|t| t.elapsed() < HOLD);
        if on != v.talking {
            v.talking = on;
            drop(v);
            shared.push(Ev::new(EV_TALKING, sp.handle).who(&shared.id).flag(FLAG_TALKING, on));
        }
    }
}

// --- spaces and chat ------------------------------------------------------------------------------------------------

fn open_space(c: &uplink_client, space: Space, name: String, out: *mut u64) -> c_int {
    let hub = tri!(c.shared.hub());
    let handle = c.shared.next.fetch_add(1, Ordering::Relaxed);
    let sp = Arc::new(Sp {
        handle,
        space: space.clone(),
        chat: Mutex::new(None),
        tasks: Mutex::new(Vec::new()),
        voice: Mutex::new(Voice::default()),
    });
    c.shared.spaces.lock().unwrap().insert(handle, sp.clone());
    let shared = c.shared.clone();
    let task = c.rt().spawn(async move {
        let chat = match SpaceChat::open(&hub, space.clone(), &name).await {
            Ok(chat) => chat,
            Err(e) => {
                shared.spaces.lock().unwrap().remove(&handle);
                shared.push(Ev::new(EV_SPACE_FAILED, handle).text(e.to_string()));
                return;
            }
        };
        let events = chat.events();
        *sp.chat.lock().unwrap() = Some(chat.clone());
        let mut joined = Ev::new(EV_SPACE_JOINED, handle);
        joined.link = space.link();
        joined.name = space.name.clone();
        shared.push(joined);
        hear_chat(shared, sp, chat, events).await;
    });
    // The task may already have ended (a refusal): then its handle is let go with the space.
    if let Some(sp) = c.shared.spaces.lock().unwrap().get(&handle) {
        sp.tasks.lock().unwrap().push(task);
    }
    unsafe {
        if !out.is_null() {
            *out = handle;
        }
    }
    UPLINK_OK
}

async fn hear_chat(
    shared: Arc<Shared>,
    sp: Arc<Sp>,
    chat: SpaceChat,
    mut events: tokio::sync::broadcast::Receiver<ChatEvent>,
) {
    let me = shared.id.clone();
    let h = sp.handle;
    // What was held before hearing began, then what comes; an id handed over once.
    let mut seen: HashSet<String> = HashSet::new();
    for m in chat.messages() {
        seen.insert(m.id.clone());
        if !shared.is_blocked(&m.from) {
            shared.push(Ev::message(h, EV_MESSAGE, &m, &me));
        }
    }
    for p in chat.people() {
        let mut e = Ev::new(EV_MEMBER_JOINED, h).who(&p.id);
        e.name = p.name.clone();
        shared.push(e);
    }
    loop {
        let e = match events.recv().await {
            Ok(e) => e,
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        match e {
            ChatEvent::Message(m) => {
                if !seen.insert(m.id.clone()) && m.automod.is_none() {
                    continue;
                }
                if !shared.is_blocked(&m.from) {
                    shared.push(Ev::message(h, EV_MESSAGE, &m, &me));
                }
            }
            ChatEvent::Edited { id, from, text } => {
                if !shared.is_blocked(&from) {
                    let mut e = Ev::new(EV_EDITED, h).who(&from).text(text);
                    e.message_id = id;
                    shared.push(e);
                }
            }
            ChatEvent::Deleted { id, from } => {
                seen.remove(&id);
                let mut e = Ev::new(EV_DELETED, h).who(&from);
                e.message_id = id;
                shared.push(e);
            }
            ChatEvent::Hello(p) => {
                let mut e = Ev::new(EV_MEMBER_JOINED, h).who(&p.id);
                e.name = p.name;
                shared.push(e);
            }
            ChatEvent::Left { id } => shared.push(Ev::new(EV_MEMBER_LEFT, h).who(&id)),
            ChatEvent::Typing { id, on } => {
                if !shared.is_blocked(&id) {
                    shared.push(Ev::new(EV_TYPING, h).who(&id).flag(FLAG_TYPING, on));
                }
            }
            ChatEvent::Roster(r) => {
                shared.push(Ev::new(EV_ROSTER, h));
                held_to_roster(&shared, &sp, &r);
            }
            ChatEvent::Held { message, verdict } => {
                if !shared.is_blocked(&message.from) {
                    shared.push(Ev::message(h, EV_HELD, &message, &me).verdict(&verdict).flag(FLAG_HELD, true));
                }
            }
            ChatEvent::Released { id, by } => {
                let mut e = Ev::new(EV_RELEASED, h).who(&by);
                e.message_id = id.clone();
                // Its message follows as a new one.
                seen.remove(&id);
                shared.push(e);
            }
            ChatEvent::Removed { banned } => {
                if sp.voice.lock().unwrap().in_call {
                    shared.push(Ev::new(EV_CALL_LEFT, h).text(if banned { "banned" } else { "removed" }));
                }
                shared.push(Ev::new(EV_SPACE_LEFT, h).flag(FLAG_BANNED, banned).text(if banned {
                    "banned"
                } else {
                    "removed"
                }));
                // This very task is among those aborted, so it is the last thing done.
                shared.drop_space(h);
                return;
            }
            ChatEvent::Automod(_) | ChatEvent::Closed { .. } => {}
        }
    }
}

/// Holds the call to a new roster: who is banned goes, who may not speak is silenced, and this client too.
fn held_to_roster(shared: &Shared, sp: &Sp, r: &Roster) {
    let h = sp.handle;
    let mut v = sp.voice.lock().unwrap();
    if !v.in_call {
        return;
    }
    if r.banned.contains(&shared.id) {
        drop(v);
        if let Ok(hub) = shared.hub() {
            leave_call(shared, &hub, sp, "banned");
        }
        return;
    }
    let mut out = Vec::new();
    v.members.retain(|id, _| {
        let keep = !r.banned.contains(id);
        if !keep {
            out.push(Ev::new(EV_CALL_MEMBER_LEFT, h).who(id));
        }
        keep
    });
    for (id, m) in v.members.iter_mut() {
        let now = silenced(r, id);
        if now != m.silenced {
            m.silenced = now;
            let mut e = Ev::new(EV_CALL_MEMBER, h).who(id).flag(FLAG_MUTED, m.muted).flag(FLAG_SILENCED, now);
            e.name = m.name.clone();
            out.push(e);
        }
    }
    let locked = silenced(r, &shared.id);
    if locked != v.locked {
        v.locked = locked;
        // Let speak again: muted until they unmute, as nobody should find their microphone on without asking.
        if !locked {
            v.muted = true;
        }
        out.push(Ev::new(EV_CALL_MUTED, h).flag(FLAG_MUTED, v.muted).flag(FLAG_SILENCED, locked));
    }
    drop(v);
    for e in out {
        shared.push(e);
    }
}

fn kind_of(k: u32) -> Option<SpaceKind> {
    match k {
        0 => Some(SpaceKind::Voice),
        1 => Some(SpaceKind::Text),
        2 => Some(SpaceKind::Open),
        _ => None,
    }
}

#[no_mangle]
pub unsafe extern "C" fn uplink_space_create(
    p: *const uplink_client,
    title: *const c_char,
    kind: u32,
    name: *const c_char,
    out: *mut u64,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let title = tri!(text_in(title));
        let name = tri!(text_in(name));
        let Some(kind) = kind_of(kind) else { return fail(UPLINK_ERR_ARGUMENT, "not a kind of space") };
        let space = Space::create(&title, Some(&c.shared.keys)).with_kind(kind);
        open_space(c, space, name, out)
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_space_join(
    p: *const uplink_client,
    link: *const c_char,
    name: *const c_char,
    out: *mut u64,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let link = tri!(text_in(link));
        let name = tri!(text_in(name));
        let space = tri!(Space::from_link(link.trim()).map_err(from_error));
        open_space(c, space, name, out)
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_space_leave(p: *const uplink_client, space: u64) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        match c.shared.drop_space(space) {
            Some(_) => UPLINK_OK,
            None => fail(UPLINK_ERR_STATE, "no such space on this client"),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_space_link(
    p: *const uplink_client,
    space: u64,
    out: *mut c_char,
    out_len: usize,
    needed: *mut usize,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let sp = tri!(c.shared.space(space));
        let link = sp.space.link();
        if !needed.is_null() {
            *needed = link.len() + 1;
        }
        write_out(&link, out, out_len)
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_set_name(p: *const uplink_client, space: u64, name: *const c_char) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let name = tri!(text_in(name));
        let sp = tri!(c.shared.space(space));
        tri!(sp.chat()).rename(&name);
        if let Ok(hub) = c.shared.hub() {
            say_me(&hub, &sp, None);
        }
        UPLINK_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_send(
    p: *const uplink_client,
    space: u64,
    text: *const c_char,
    reply_to: *const c_char,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let text = tri!(text_in(text));
        let reply_to = tri!(text_or_none(reply_to));
        let sp = tri!(c.shared.space(space));
        let chat = tri!(sp.chat());
        let shared = c.shared.clone();
        c.rt().spawn(async move {
            // The message comes back through the chat's events, as everyone's does.
            if let Err(e) = chat.send_with(&text, reply_to.as_deref(), None).await {
                let mut ev = Ev::new(EV_SEND_FAILED, space).text(e.to_string());
                if let Error::Blocked(category) = &e {
                    ev.automod_action = action_code(AutomodAction::Block);
                    ev.automod_category = category.clone();
                }
                shared.push(ev);
            }
        });
        UPLINK_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_edit(
    p: *const uplink_client,
    space: u64,
    message_id: *const c_char,
    text: *const c_char,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let id = tri!(text_in(message_id));
        let text = tri!(text_in(text));
        let chat = tri!(tri!(c.shared.space(space)).chat());
        match chat.edit(&id, &text) {
            Ok(()) => UPLINK_OK,
            Err(e) => from_error(e),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_delete(p: *const uplink_client, space: u64, message_id: *const c_char) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let id = tri!(text_in(message_id));
        let chat = tri!(tri!(c.shared.space(space)).chat());
        match chat.delete(&id) {
            Ok(()) => UPLINK_OK,
            Err(e) => from_error(e),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_typing(p: *const uplink_client, space: u64, on: c_int) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let chat = tri!(tri!(c.shared.space(space)).chat());
        match chat.typing(on != 0) {
            Ok(()) => UPLINK_OK,
            Err(e) => from_error(e),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_may_review(p: *const uplink_client, space: u64) -> c_int {
    guard(0, || {
        let Ok(c) = client(p) else { return 0 };
        let Ok(sp) = c.shared.space(space) else { return 0 };
        let Ok(chat) = sp.chat() else { return 0 };
        chat.may_review() as c_int
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_approve(p: *const uplink_client, space: u64, message_id: *const c_char) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let id = tri!(text_in(message_id));
        let chat = tri!(tri!(c.shared.space(space)).chat());
        match chat.approve(&id) {
            Ok(()) => UPLINK_OK,
            Err(e) => from_error(e),
        }
    })
}

// --- members --------------------------------------------------------------------------------------------------------

#[repr(C)]
pub struct uplink_member {
    pub id: *const c_char,
    pub name: *const c_char,
    pub role: *const c_char,
    pub flags: u32,
    pub in_call: i32,
    pub blocked: i32,
}

struct MemberSnap {
    id: String,
    name: String,
    role: String,
    flags: u32,
    in_call: bool,
    blocked: bool,
}

#[no_mangle]
pub unsafe extern "C" fn uplink_member_count(p: *const uplink_client, space: u64) -> usize {
    guard(0, || {
        let Ok(c) = client(p) else { return 0 };
        let Ok(sp) = c.shared.space(space) else { return 0 };
        let chat = sp.chat.lock().unwrap().clone();
        let roster = chat.as_ref().map(|c| c.roster());
        let mut by_id: BTreeMap<String, MemberSnap> = BTreeMap::new();
        let blocked = c.shared.blocked.lock().unwrap().clone();
        let snap = |id: &str, name: &str| MemberSnap {
            id: id.to_string(),
            name: name.to_string(),
            role: roster.as_ref().map(|r| r.role_of(id).id).unwrap_or_default(),
            flags: 0,
            in_call: false,
            blocked: blocked.contains(id),
        };
        if let Some(chat) = &chat {
            for person in chat.people() {
                by_id.insert(person.id.clone(), snap(&person.id, &person.name));
            }
        }
        {
            let v = sp.voice.lock().unwrap();
            for (id, m) in &v.members {
                let e = by_id.entry(id.clone()).or_insert_with(|| snap(id, &m.name));
                if e.name.is_empty() {
                    e.name = m.name.clone();
                }
                e.in_call = true;
                if m.muted {
                    // They said they are muted; for a member, MUTED means this client muted them: so SILENCED isn't
                    // set by it, and their own mute is left to CALL_MEMBER events.
                }
                if v.local_mutes.contains(id) {
                    e.flags |= FLAG_MUTED;
                }
            }
            if v.in_call {
                let me = by_id.entry(c.shared.id.clone()).or_insert_with(|| snap(&c.shared.id, ""));
                me.in_call = true;
                if v.talking {
                    me.flags |= FLAG_TALKING;
                }
            }
        }
        if let Some(r) = &roster {
            for m in by_id.values_mut() {
                if silenced(r, &m.id) {
                    m.flags |= FLAG_SILENCED;
                }
                if r.banned.contains(&m.id) {
                    m.flags |= FLAG_BANNED;
                }
            }
        }
        let list: Vec<MemberSnap> = by_id.into_values().collect();
        let n = list.len();
        *c.members.lock().unwrap() = list;
        n
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_member_at(
    p: *const uplink_client,
    space: u64,
    index: usize,
    out: *mut uplink_member,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let _ = space;
        if out.is_null() {
            return fail(UPLINK_ERR_ARGUMENT, "out was NULL");
        }
        let list = c.members.lock().unwrap();
        let Some(m) = list.get(index) else { return fail(UPLINK_ERR_ARGUMENT, "no member at that index") };
        let mut strings = c.member_strings.lock().unwrap();
        strings.clear();
        strings.push(cstring(m.id.clone()));
        strings.push(cstring(m.name.clone()));
        strings.push(cstring(m.role.clone()));
        *out = uplink_member {
            id: strings[0].as_ptr(),
            name: strings[1].as_ptr(),
            role: strings[2].as_ptr(),
            flags: m.flags,
            in_call: m.in_call as i32,
            blocked: m.blocked as i32,
        };
        UPLINK_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_block(p: *const uplink_client, member_id: *const c_char, on: c_int) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let id = tri!(text_in(member_id));
        let mut b = c.shared.blocked.lock().unwrap();
        if on != 0 {
            b.insert(id);
        } else {
            b.remove(&id);
        }
        UPLINK_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_mute_member(
    p: *const uplink_client,
    space: u64,
    member_id: *const c_char,
    on: c_int,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let id = tri!(text_in(member_id));
        let sp = tri!(c.shared.space(space));
        let mut v = sp.voice.lock().unwrap();
        if on != 0 {
            v.local_mutes.insert(id);
        } else {
            v.local_mutes.remove(&id);
        }
        UPLINK_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_mute_for_everyone(
    p: *const uplink_client,
    space: u64,
    member_id: *const c_char,
    on: c_int,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let id = tri!(text_in(member_id));
        let chat = tri!(tri!(c.shared.space(space)).chat());
        match chat.mute(&id, on != 0) {
            Ok(()) => UPLINK_OK,
            Err(e) => from_error(e),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_ban(p: *const uplink_client, space: u64, member_id: *const c_char, on: c_int) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let id = tri!(text_in(member_id));
        let chat = tri!(tri!(c.shared.space(space)).chat());
        let r = if on != 0 { chat.ban(&id) } else { chat.unban(&id) };
        match r {
            Ok(()) => UPLINK_OK,
            Err(e) => from_error(e),
        }
    })
}

// --- voice ----------------------------------------------------------------------------------------------------------

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_join(p: *const uplink_client, space: u64, muted: c_int) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let sp = tri!(c.shared.space(space));
        if !sp.has_call() {
            return fail(UPLINK_ERR_STATE, "this space has no voice: make it a voice or open space");
        }
        let chat = tri!(sp.chat());
        let hub = tri!(c.shared.hub());
        {
            let mut v = sp.voice.lock().unwrap();
            if v.in_call || v.joining {
                return fail(UPLINK_ERR_STATE, "already in the call");
            }
            v.joining = true;
            v.muted = muted != 0;
        }
        let shared = c.shared.clone();
        c.rt().spawn(async move {
            let there = match hub.join(&sp.space.room(), &sp.space.token(), None).await {
                Ok(m) => m,
                Err(e) => {
                    sp.voice.lock().unwrap().joining = false;
                    shared.push(Ev::new(EV_CALL_LEFT, sp.handle).text(e.to_string()));
                    return;
                }
            };
            let roster = chat.roster();
            let mut out = vec![Ev::new(EV_CALL_JOINED, sp.handle)];
            let join;
            let since;
            {
                let mut v = sp.voice.lock().unwrap();
                if !v.joining {
                    // Left while coming in.
                    drop(v);
                    let _ = hub.leave(&sp.space.room());
                    return;
                }
                v.joining = false;
                v.in_call = true;
                v.since = now_ms();
                v.join = hex::encode(crypto::random_bytes(8));
                v.locked = silenced(&roster, &shared.id);
                join = v.join.clone();
                since = v.since;
                for id in there.iter().filter(|id| **id != shared.id && !roster.banned.contains(*id)) {
                    let s = silenced(&roster, id);
                    v.members.insert(id.clone(), CallMember { silenced: s, ..CallMember::default() });
                    out.push(Ev::new(EV_CALL_MEMBER_JOINED, sp.handle).who(id).flag(FLAG_SILENCED, s));
                }
                out.push(Ev::new(EV_CALL_MUTED, sp.handle).flag(FLAG_MUTED, v.muted).flag(FLAG_SILENCED, v.locked));
            }
            for e in out {
                shared.push(e);
            }
            say_in_call(&hub, &sp, json!({"t": "moved", "at": since, "j": join}), None);
            say_me(&hub, &sp, None);
        });
        UPLINK_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_leave(p: *const uplink_client, space: u64) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        let sp = tri!(c.shared.space(space));
        let hub = tri!(c.shared.hub());
        leave_call(&c.shared, &hub, &sp, "left");
        UPLINK_OK
    })
}

/// Changes something of this client's own voice, and says so where it is heard.
fn change_voice(c: &uplink_client, space: u64, f: impl FnOnce(&mut Voice)) -> c_int {
    let sp = tri!(c.shared.space(space));
    let (said_muted_before, said_muted, flags) = {
        let mut v = sp.voice.lock().unwrap();
        let before = v.muted || v.locked;
        f(&mut v);
        (before, v.muted || v.locked, (v.muted, v.locked, v.in_call))
    };
    let (muted, locked, in_call) = flags;
    if in_call && said_muted != said_muted_before {
        if let Ok(hub) = c.shared.hub() {
            say_me(&hub, &sp, None);
        }
        c.shared
            .push(Ev::new(EV_CALL_MUTED, space).flag(FLAG_MUTED, muted).flag(FLAG_SILENCED, locked));
    }
    UPLINK_OK
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_set_muted(p: *const uplink_client, space: u64, muted: c_int) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        change_voice(c, space, |v| v.muted = muted != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_set_push_to_talk(p: *const uplink_client, space: u64, on: c_int) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        change_voice(c, space, |v| v.push_to_talk = on != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_set_talk_key(p: *const uplink_client, space: u64, down: c_int) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        change_voice(c, space, |v| v.key_down = down != 0)
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_set_loopback(p: *const uplink_client, space: u64, on: c_int) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        change_voice(c, space, |v| {
            v.loopback = on != 0;
            v.looped.clear();
        })
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_talking(p: *const uplink_client, space: u64, member_id: *const c_char) -> c_int {
    guard(0, || {
        let Ok(c) = client(p) else { return 0 };
        let Ok(id) = text_in(member_id) else { return 0 };
        let Ok(sp) = c.shared.space(space) else { return 0 };
        let v = sp.voice.lock().unwrap();
        // Only this client's own talking is known: nobody else's sound comes yet (the stub).
        (id == c.shared.id && v.talking) as c_int
    })
}

/// `samples` at `from` Hz, as `RATE`, by straight lines between them.
fn to_rate(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || samples.is_empty() || from == 0 {
        return samples.to_vec();
    }
    let n = (samples.len() as u64 * to as u64 / from as u64) as usize;
    let step = from as f64 / to as f64;
    (0..n)
        .map(|i| {
            let x = i as f64 * step;
            let a = x.floor() as usize;
            let b = (a + 1).min(samples.len() - 1);
            let t = (x - a as f64) as f32;
            samples[a.min(samples.len() - 1)] * (1.0 - t) + samples[b] * t
        })
        .collect()
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_push_microphone(
    p: *const uplink_client,
    space: u64,
    samples: *const f32,
    frames: usize,
    rate: u32,
) -> uplink_result {
    guard(UPLINK_ERR_INTERNAL, || {
        let c = tri!(client(p));
        if samples.is_null() && frames > 0 {
            return fail(UPLINK_ERR_ARGUMENT, "samples was NULL");
        }
        if rate == 0 {
            return fail(UPLINK_ERR_ARGUMENT, "a rate of 0");
        }
        let sp = tri!(c.shared.space(space));
        let input = if frames == 0 { &[][..] } else { std::slice::from_raw_parts(samples, frames) };
        let mut v = sp.voice.lock().unwrap();
        if !v.sending() {
            v.level = 0.0;
            return UPLINK_OK;
        }
        let rms = if input.is_empty() {
            0.0
        } else {
            (input.iter().map(|s| s * s).sum::<f32>() / input.len() as f32).sqrt()
        };
        v.level = rms.min(1.0);
        if rms > LOUD {
            v.loud_at = Some(Instant::now());
        }
        // STUB: here the sound would be Opus-encoded and sent to everyone in the call. Only loopback hears it.
        if v.loopback {
            let at48 = to_rate(input, rate, RATE);
            v.looped.extend(at48);
            let over = v.looped.len().saturating_sub(LOOP_MOST);
            v.looped.drain(..over);
        }
        UPLINK_OK
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_pull_speaker(
    p: *const uplink_client,
    space: u64,
    member_id: *const c_char,
    out: *mut f32,
    frames: usize,
    rate: u32,
) -> usize {
    guard(0, || {
        if out.is_null() || frames == 0 {
            return 0;
        }
        let out = std::slice::from_raw_parts_mut(out, frames);
        out.fill(0.0);
        let Ok(c) = client(p) else { return 0 };
        let Ok(id) = text_in(member_id) else { return 0 };
        if rate == 0 || c.shared.is_blocked(&id) {
            return 0;
        }
        let Ok(sp) = c.shared.space(space) else { return 0 };
        let mut v = sp.voice.lock().unwrap();
        if v.local_mutes.contains(&id) {
            return 0;
        }
        // STUB: anyone else's sound would come from their connection, decoded from Opus. Only loopback is heard.
        if id != c.shared.id || !v.loopback {
            return 0;
        }
        let want48 = ((frames as u64 * RATE as u64).div_ceil(rate as u64)) as usize;
        let take = want48.min(v.looped.len());
        if take == 0 {
            return 0;
        }
        let chunk: Vec<f32> = v.looped.drain(..take).collect();
        let at_rate = to_rate(&chunk, RATE, rate);
        let n = at_rate.len().min(frames);
        out[..n].copy_from_slice(&at_rate[..n]);
        n
    })
}

#[no_mangle]
pub unsafe extern "C" fn uplink_call_speaker_level(p: *const uplink_client, space: u64, member_id: *const c_char) -> f32 {
    guard(0.0, || {
        let Ok(c) = client(p) else { return 0.0 };
        let Ok(id) = text_in(member_id) else { return 0.0 };
        let Ok(sp) = c.shared.space(space) else { return 0.0 };
        let v = sp.voice.lock().unwrap();
        if id == c.shared.id {
            v.level
        } else {
            0.0
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_by_length() {
        let s = vec![0.5f32; 441];
        assert_eq!(to_rate(&s, 44_100, 48_000).len(), 480);
        assert_eq!(to_rate(&s, 48_000, 48_000).len(), 441);
    }

    #[test]
    fn keys_and_a_client_without_a_hub() {
        unsafe {
            let mut secret = [0 as c_char; 65];
            assert_eq!(uplink_keys_generate(secret.as_mut_ptr(), secret.len()), UPLINK_OK);
            let mut id = [0 as c_char; 33];
            assert_eq!(uplink_keys_id(secret.as_ptr(), id.as_mut_ptr(), id.len()), UPLINK_OK);
            let mut c: *mut uplink_client = std::ptr::null_mut();
            assert_eq!(uplink_client_new(secret.as_ptr(), c"test".as_ptr(), &mut c), UPLINK_OK);
            assert_eq!(CStr::from_ptr(uplink_client_id(c)), CStr::from_ptr(id.as_ptr()));
            let mut e = std::mem::zeroed::<uplink_event>();
            assert_eq!(uplink_poll(c, &mut e), 0);
            let mut s = 0u64;
            assert_eq!(uplink_space_create(c, c"t".as_ptr(), 0, c"me".as_ptr(), &mut s), UPLINK_ERR_STATE);
            uplink_client_free(c);
        }
    }
}
