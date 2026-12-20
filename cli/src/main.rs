//! `uplink`: make a space for your platform (its global chat, say), and run it from the command line or a server.
//!
//! ```sh
//! uplink new "Acme Lobby" --key-file owner.key    # save the key privately and print the link
//! export UPLINK_SPACE="paste the printed space link here"
//! uplink --key-file owner.key tail                    # the chat as JSON lines, what is held and then what comes
//! uplink --key-file owner.key send "Welcome!"
//! uplink --key-file owner.key role <id> moderator     # and admin, member, ban, unban, remove, mute, unmute, delete
//! uplink --key-file owner.key keep                    # stay in the room, so whoever comes is handed the history and the roster
//! ```
//!
//! The space and its owner's key come from `UPLINK_SPACE` and `UPLINK_KEY` (or `--space` and `--key-file`); the relay
//! from `UPLINK_HUB` (or `--hub`), else the relay the link names, else Uplink's own. The space's roster, once heard, is
//! kept in a file (`--state`), so a command run later starts from it and not from the space's first roles.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use serde_json::json;
use uplink_core::hub::ConnectOptions;
use uplink_core::{
    ChatEvent, Embed, EmbedAction, EmbedField, Error, Hub, Keys, Message, Roster, Space, SpaceChat,
    SpaceKind,
};

const USAGE: &str = r##"uplink: make a space for your platform and run its chat

Making one:
  uplink new <name> [--kind text|voice|files|open] [--relay <host>]
      Prints UPLINK_SPACE. A new owner key requires --key-file <new path>
      or an explicit --show-key. An existing key file is reused.
  uplink keys --key-file <new path>   Make a key for this account alone.
  --show-key     Print a newly generated key to stdout. Keep it out of logs.
  uplink id                    The name (id) of UPLINK_KEY: what others see you as.
  uplink info [<link>]         What a link holds.

In it (as UPLINK_KEY, in UPLINK_SPACE):
  uplink tail [--for <s>]      The chat as JSON lines: what is held, then what comes.
  uplink send <text> [--reply <id>] [--thread <id>] [--embed <json>]...
      --embed adds a card under the words (up to 4; the text may then be ""), e.g.
      '{"kind":"trade","title":"Long BTC","link":"https://…","color":"#22aa66",
        "fields":[{"name":"Entry","value":"64,200"}],
        "actions":[{"label":"Open trade","id":"open"}],"footer":"…","data":{"trade":42}}'
  uplink people                Who is there now.
  uplink roster                The roles, as the space's signed roster says them.
  uplink role <id> <role>      admin (the owner alone), moderator, member, or one of the space's own.
  uplink ban <id> | unban <id> | remove <id> | mute <id> | unmute <id> | delete <message id>
  uplink keep                  Stays in the room, coming back when the connection drops: hands
                               the history and the roster to whoever comes, and says the roster
                               again now and then so the relay keeps it. Run it on your server.

Options:
  --key-file <path> The key, in a file of its own: 64 hex digits, or a line UPLINK_KEY=<hex>.
                   Default: the key in UPLINK_KEY. (--key <hex> still works, but leaves the key in
                   the shell's history and the list of running programs.)
  --state <dir>    Where the space's roster is kept between runs. Default: UPLINK_STATE, else
                   beside --key-file, else ~/.local/state/uplink.
  --space <link>   The space's link. Default: UPLINK_SPACE.
  --hub <url>      The relay's hub. Default: UPLINK_HUB, else the relay the link names,
                   else wss://satellite.im/hub.
  --name <name>    The name written under. Default: UPLINK_NAME, else the space's name.
  --allow-v1       Sign in to a hub that offers only the older sign-in, which names no hub: that
                   hub could answer as you elsewhere. Also UPLINK_ALLOW_V1=1.
  --allow-insecure Take a ws:// hub that isn't on this machine.
"##;

/// What the command line said.
#[derive(Default)]
struct Args {
    words: Vec<String>,
    key: Option<String>,
    key_file: Option<PathBuf>,
    state: Option<PathBuf>,
    allow_v1: bool,
    show_key: bool,
    allow_insecure: bool,
    space: Option<String>,
    hub: Option<String>,
    name: Option<String>,
    kind: Option<String>,
    relay: Option<String>,
    secs: Option<u64>,
    reply: Option<String>,
    thread: Option<String>,
    embeds: Vec<String>,
}

fn parse(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    while let Some(w) = it.next() {
        let mut value = |flag: &str| it.next().ok_or(format!("{flag} needs a value"));
        match w.as_str() {
            "--key" => a.key = Some(value("--key")?),
            "--key-file" => a.key_file = Some(value("--key-file")?.into()),
            "--state" => a.state = Some(value("--state")?.into()),
            "--show-key" => a.show_key = true,
            "--allow-v1" => a.allow_v1 = true,
            "--allow-insecure" => a.allow_insecure = true,
            "--space" => a.space = Some(value("--space")?),
            "--hub" => a.hub = Some(value("--hub")?),
            "--name" => a.name = Some(value("--name")?),
            "--kind" => a.kind = Some(value("--kind")?),
            "--relay" => a.relay = Some(value("--relay")?),
            "--reply" => a.reply = Some(value("--reply")?),
            "--thread" => a.thread = Some(value("--thread")?),
            "--embed" => a.embeds.push(value("--embed")?),
            "--for" => {
                a.secs = Some(
                    value("--for")?
                        .parse()
                        .map_err(|_| "--for takes seconds".to_string())?,
                )
            }
            "-h" | "--help" => a.words.insert(0, "help".into()),
            f if f.starts_with("--") => return Err(format!("no option {f}")),
            _ => a.words.push(w),
        }
    }
    if a.show_key && (a.key.is_some() || a.key_file.is_some()) {
        return Err("use --show-key only for a newly generated key without a key file".into());
    }
    Ok(a)
}

fn configured_args(
    words: impl Iterator<Item = String>,
    legacy: Option<&str>,
) -> Result<Args, String> {
    let mut args = parse(words)?;
    args.allow_v1 = legacy_sign_in(args.allow_v1, legacy)?;
    Ok(args)
}

fn legacy_sign_in(flag: bool, setting: Option<&str>) -> Result<bool, String> {
    if flag {
        return Ok(true);
    }
    match setting.unwrap_or("").trim() {
        "1" => Ok(true),
        "" | "0" => Ok(false),
        v if v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off") => Ok(false),
        _ => Err("UPLINK_ALLOW_V1 must be 1 to opt in, or 0, false or off to disable".into()),
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

impl Args {
    fn keys(&self) -> Result<Keys, String> {
        if let Some(hex) = &self.key {
            return Keys::from_hex(hex.trim())
                .map_err(|_| "--key is not a key (64 hex digits)".into());
        }
        if let Some(path) = &self.key_file {
            let text =
                std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            warn_if_others_read(path);
            return key_in(&text)
                .ok_or_else(|| format!("{} holds no key (64 hex digits)", path.display()));
        }
        let hex = env("UPLINK_KEY").ok_or(
            "no key: set UPLINK_KEY (uplink new makes one) or pass --key-file".to_string(),
        )?;
        Keys::from_hex(hex.trim()).map_err(|_| "UPLINK_KEY is not a key (64 hex digits)".into())
    }

    /// Whether a key was given at all.
    fn has_key(&self) -> bool {
        self.key.is_some()
            || self
                .key_file
                .as_ref()
                .map_or_else(|| env("UPLINK_KEY").is_some(), |path| path.exists())
    }

    fn connect_options(&self) -> ConnectOptions {
        ConnectOptions {
            allow_v1: self.allow_v1,
            allow_insecure: self.allow_insecure,
        }
    }

    /// Where `space`'s roster is kept between runs.
    fn roster_file(&self, space: &Space) -> Option<PathBuf> {
        let dir = self
            .state
            .clone()
            .or_else(|| env("UPLINK_STATE").map(PathBuf::from))
            .or_else(|| {
                let dir = self.key_file.as_ref()?.parent()?;
                Some(if dir.as_os_str().is_empty() {
                    ".".into()
                } else {
                    dir.to_path_buf()
                })
            })
            .or_else(|| Some(PathBuf::from(env("HOME")?).join(".local/state/uplink")))?;
        Some(dir.join(format!("roster-{}.json", space.chat_room())))
    }

    /// The roster kept from an earlier run; the library believes it only where its signature checks out.
    fn held_roster(&self, space: &Space) -> Option<Roster> {
        let text = std::fs::read_to_string(self.roster_file(space)?).ok()?;
        Roster::from_json(&serde_json::from_str(&text).ok()?)
    }

    /// Keeps `roster` for the next run, where it is signed.
    fn keep_roster(&self, space: &Space, roster: &Roster) {
        let (Some(path), true) = (self.roster_file(space), roster.sig.is_some()) else {
            return;
        };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let part = path.with_extension("json.part");
            std::fs::write(&part, roster.to_json().to_string())?;
            std::fs::rename(&part, &path)
        };
        if let Err(e) = write() {
            eprintln!("# The roster was not kept ({}: {e}).", path.display());
        }
    }

    fn space(&self, given: Option<&String>) -> Result<Space, String> {
        let link = given
            .cloned()
            .or_else(|| self.space.clone())
            .or_else(|| env("UPLINK_SPACE"))
            .ok_or("no space: set UPLINK_SPACE (uplink new makes one) or pass --space")?;
        Space::from_link(link.trim()).map_err(|_| "UPLINK_SPACE is not a space's link".into())
    }

    fn hub_for(&self, space: &Space) -> String {
        self.hub
            .clone()
            .or_else(|| env("UPLINK_HUB"))
            .or_else(|| space.relay.as_ref().map(|r| format!("wss://{r}/hub")))
            .unwrap_or_else(|| "wss://satellite.im/hub".into())
    }

    fn name_for(&self, space: &Space) -> String {
        self.name
            .clone()
            .or_else(|| env("UPLINK_NAME"))
            .unwrap_or_else(|| space.name.clone())
    }
}

/// The key in a key file: a line of 64 hex digits, alone or after `UPLINK_KEY=`.
fn key_in(text: &str) -> Option<Keys> {
    text.lines().find_map(|l| {
        let l = l.trim();
        let hex = l
            .strip_prefix("export ")
            .unwrap_or(l)
            .strip_prefix("UPLINK_KEY=")
            .unwrap_or(l)
            .trim_matches(['"', '\'']);
        (hex.len() == 64).then(|| Keys::from_hex(hex).ok())?
    })
}

#[cfg(unix)]
fn warn_if_others_read(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(m) = std::fs::metadata(path) {
        if m.permissions().mode() & 0o077 != 0 {
            eprintln!("# {} can be read by others: chmod 600 it.", path.display());
        }
    }
}

#[cfg(not(unix))]
fn warn_if_others_read(_: &Path) {}

#[cfg(unix)]
fn private_key_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if f.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(std::io::Error::other(
            "cannot restrict the key file to its owner",
        ));
    }
    Ok(f)
}

#[cfg(windows)]
fn private_key_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::{LocalFree, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            CreateFileW, GetVolumeInformationByHandleW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL,
        },
        System::SystemServices::FILE_PERSISTENT_ACLS,
    };
    let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(std::io::Error::other("invalid key path"));
    }
    name.push(0);
    // Give only the file owner access, with parent ACL inheritance disabled from creation.
    let acl = windows_sys::core::w!("D:P(A;;FA;;;OW)");
    let mut descriptor = null_mut();
    // SAFETY: both strings are NUL terminated. The descriptor lives through CreateFileW
    // and the only successful handle is transferred to File, which closes it.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl,
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let h = CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            0,
            &attrs,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        let error = std::io::Error::last_os_error();
        LocalFree(descriptor);
        if h == INVALID_HANDLE_VALUE {
            return Err(error);
        }
        let f = std::fs::File::from_raw_handle(h);
        let mut flags = 0;
        if GetVolumeInformationByHandleW(
            h,
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        ) == 0
            || flags & FILE_PERSISTENT_ACLS == 0
        {
            return Err(std::io::Error::other(
                "cannot confirm support for key file permissions",
            ));
        }
        Ok(f)
    }
}

#[cfg(not(any(unix, windows)))]
fn private_key_file(_: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::Error::other(
        "private key file storage unsupported on this platform",
    ))
}

fn write_key(path: &Path, keys: &Keys) -> Result<(), String> {
    use std::io::Write;
    private_key_file(path)
        .and_then(|mut f| {
            writeln!(f, "UPLINK_KEY={}", keys.scalar_hex())?;
            f.sync_all()
        })
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn save_new_key(a: &Args, keys: &Keys) -> Result<(), String> {
    if let Some(path) = &a.key_file {
        write_key(path, keys)?;
        println!(
            "# New key saved in {}. Keep this file private.",
            path.display()
        );
    } else if a.show_key {
        println!("UPLINK_KEY={}", keys.scalar_hex());
    } else {
        return Err(
            "choose --key-file <new path> to save the key privately, or --show-key to print it"
                .into(),
        );
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match configured_args(std::env::args().skip(1), env("UPLINK_ALLOW_V1").as_deref()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("uplink: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("uplink: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(a: Args) -> Result<(), String> {
    if a.key.is_some() {
        eprintln!(
            "# --key leaves the key in the shell's history and the list of running programs: use --key-file or UPLINK_KEY."
        );
    }
    let words: Vec<&str> = a.words.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["help"] => {
            print!("{USAGE}");
            Ok(())
        }
        ["keys"] => {
            let k = Keys::generate();
            save_new_key(&a, &k)?;
            println!("# Its name (id): {}", k.id());
            Ok(())
        }
        ["new", name] => new_space(&a, name),
        ["new", ..] => Err("uplink new <name>: one name, in quotes where it has spaces".into()),
        ["id"] => {
            let k = a.keys()?;
            println!("{}", k.id());
            Ok(())
        }
        ["info"] => info(&a.space(None)?),
        ["info", link] => info(&a.space(Some(&link.to_string()))?),
        ["tail"] => tail(&a).await,
        ["send", text] => {
            let embeds = a
                .embeds
                .iter()
                .map(|j| embed_arg(j))
                .collect::<Result<Vec<_>, _>>()?;
            let chat = Open::new(&a).await?;
            let m = chat
                .chat
                .send_full(text, &embeds, a.reply.as_deref(), a.thread.as_deref())
                .await
                .map_err(say)?;
            println!("{}", message_json(&m));
            chat.done().await
        }
        ["send", ..] => Err("uplink send <text>: one text, in quotes".into()),
        ["people"] => {
            let chat = Open::new(&a).await?;
            for p in chat.chat.people() {
                println!(
                    "{}",
                    json!({"id": p.id, "name": p.name, "username": p.username})
                );
            }
            chat.done().await
        }
        ["roster"] => {
            let chat = Open::new(&a).await?;
            let r = chat.chat.roster();
            if r.sig.is_none() {
                eprintln!("# No signed roster was heard: these are the space's first roles.");
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&r.to_json()).unwrap_or_default()
            );
            chat.done().await
        }
        [verb @ ("role" | "ban" | "unban" | "remove" | "mute" | "unmute" | "delete"), rest @ ..] => {
            moderate(&a, verb, rest).await
        }
        ["keep"] => keep(&a).await,
        [other, ..] => Err(format!("no command {other}; uplink help lists them")),
    }
}

fn say(e: Error) -> String {
    e.to_string()
}

fn new_space(a: &Args, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a space needs a name".into());
    }
    let made = !a.has_key();
    let keys = if made { Keys::generate() } else { a.keys()? };
    let kind = match a.kind.as_deref() {
        None | Some("text") => SpaceKind::Text,
        Some("voice") => SpaceKind::Voice,
        Some("files") => SpaceKind::Files,
        Some("open") => SpaceKind::Open,
        Some(k) => return Err(format!("no kind {k}: text, voice, files or open")),
    };
    let mut space = Space::create(name, Some(&keys)).with_kind(kind);
    if let Some(r) = &a.relay {
        space = space.on_relay(r);
    }
    if made {
        save_new_key(a, &keys)?;
    } else {
        println!(
            "# {name}: a space owned by the key you gave ({}).",
            keys.id()
        );
    }
    println!("# UPLINK_SPACE is its link: anyone who opens it, in Uplink or a browser, can join.");
    println!("UPLINK_SPACE={}", space.link());
    Ok(())
}

fn info(s: &Space) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "name": s.name,
            "kind": s.kind.wire(),
            "owner": if s.owner.is_empty() { None } else { Some(&s.owner) },
            "ownerId": s.owner_id(),
            "relay": s.relay,
            "chatRoom": s.chat_room(),
            "link": s.link(),
        }))
        .unwrap_or_default()
    );
    Ok(())
}

fn message_json(m: &Message) -> serde_json::Value {
    let mut j = json!({"type": "message", "id": m.id, "from": m.from, "name": m.name, "text": m.text, "at": m.at,
           "edited": m.edited, "replyTo": m.reply_to, "thread": m.thread, "signed": m.signed});
    if !m.embeds.is_empty() {
        j["embeds"] = m.embeds.iter().map(embed_json).collect();
    }
    j
}

/// A card as `--embed` takes it and `tail` writes it: the long names, not the message's short ones.
fn embed_json(e: &Embed) -> serde_json::Value {
    json!({
        "kind": e.kind, "title": e.title, "description": e.description, "link": e.link, "color": e.color,
        "fields": e.fields.iter().map(|f| json!({"name": f.name, "value": f.value})).collect::<Vec<_>>(),
        "actions": e.actions.iter().map(|a| json!({"label": a.label, "link": a.link, "id": a.id})).collect::<Vec<_>>(),
        "footer": e.footer, "data": e.data,
    })
}

/// `--embed`'s JSON as a card, checked as the library checks one before it is sent.
fn embed_arg(s: &str) -> Result<Embed, String> {
    let j: serde_json::Value =
        serde_json::from_str(s).map_err(|e| format!("--embed is not JSON: {e}"))?;
    let o = j.as_object().ok_or("--embed is a JSON object")?;
    if let Some(k) = o.keys().find(|k| {
        ![
            "kind",
            "title",
            "description",
            "link",
            "color",
            "fields",
            "actions",
            "footer",
            "data",
        ]
        .contains(&k.as_str())
    }) {
        return Err(format!("--embed has no {k:?}"));
    }
    let text = |v: &serde_json::Value, k: &str| -> Result<Option<String>, String> {
        match v.get(k) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(format!("--embed's {k} is a string")),
        }
    };
    let mut e = Embed::new(&text(&j, "kind")?.unwrap_or_else(|| "card".into()));
    e.title = text(&j, "title")?.unwrap_or_default();
    e.description = text(&j, "description")?.unwrap_or_default();
    e.footer = text(&j, "footer")?.unwrap_or_default();
    e.link = text(&j, "link")?;
    e.color = text(&j, "color")?;
    for f in j
        .get("fields")
        .and_then(|f| f.as_array())
        .into_iter()
        .flatten()
    {
        e.fields.push(EmbedField {
            name: text(f, "name")?.unwrap_or_default(),
            value: text(f, "value")?.unwrap_or_default(),
        });
    }
    for a in j
        .get("actions")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
    {
        e.actions.push(EmbedAction {
            label: text(a, "label")?.unwrap_or_default(),
            link: text(a, "link")?,
            id: text(a, "id")?,
        });
    }
    e.data = j.get("data").filter(|d| !d.is_null()).cloned();
    e.check()?;
    Ok(e)
}

fn event_json(e: &ChatEvent) -> Option<serde_json::Value> {
    Some(match e {
        ChatEvent::Message(m) => message_json(m),
        ChatEvent::Edited { id, from, text } => {
            json!({"type": "edited", "id": id, "from": from, "text": text})
        }
        ChatEvent::Deleted { id, from } => json!({"type": "deleted", "id": id, "from": from}),
        ChatEvent::Hello(p) => {
            json!({"type": "hello", "id": p.id, "name": p.name, "username": p.username})
        }
        ChatEvent::Left { id } => json!({"type": "left", "id": id}),
        ChatEvent::Typing { .. } => return None,
        ChatEvent::Roster(r) => {
            json!({"type": "roster", "epoch": r.epoch, "version": r.version})
        }
        ChatEvent::Removed { banned } => json!({"type": "removed", "banned": banned}),
        ChatEvent::Hidden { id, from, on, by } => {
            json!({"type": "hidden", "id": id, "from": from, "on": on, "by": by})
        }
        ChatEvent::Timeout {
            member,
            until,
            channel,
        } => json!({"type": "timeout", "member": member, "until": until, "channel": channel}),
        ChatEvent::Banned { member, on } => json!({"type": "banned", "member": member, "on": on}),
        ChatEvent::Report(_) => return None,
        ChatEvent::Closed { code } => json!({"type": "closed", "code": code}),
        ChatEvent::Members(l) => {
            json!({"type": "members", "version": l.version, "epoch": l.epoch, "count": l.count})
        }
        ChatEvent::Reaction {
            id,
            from,
            emoji,
            on,
        } => json!({"type": "reaction", "id": id, "from": from, "emoji": emoji, "on": on}),
        ChatEvent::Pins(ids) => json!({"type": "pins", "ids": ids}),
        ChatEvent::Comments { id, open } => json!({"type": "comments", "id": id, "open": open}),
        ChatEvent::Channels(cs) => json!({"type": "channels",
            "channels": cs.iter().map(uplink_core::Channel::to_value).collect::<Vec<_>>()}),
        ChatEvent::Profile(p) => json!({"type": "profile", "profile": p.to_value()}),
        // The scope only: the keys themselves are the app's to keep.
        ChatEvent::PushKeys(k) => json!({"type": "pushKeys", "scope": k.scope}),
        ChatEvent::Held { .. } | ChatEvent::Released { .. } | ChatEvent::Automod(_) => return None,
    })
}

/// The space's chat, open, once what the relay kept and the catching up have come in.
struct Open {
    hub: Hub,
    chat: SpaceChat,
}

impl Open {
    async fn new(a: &Args) -> Result<Open, String> {
        let space = a.space(None)?;
        let keys = a.keys()?;
        let url = a.hub_for(&space);
        let name = a.name_for(&space);
        let hub = Hub::connect_with(&url, keys, "cli", a.connect_options())
            .await
            .map_err(|e| format!("{url}: {e}"))?;
        let chat = SpaceChat::open_with_roster(&hub, space.clone(), &name, a.held_roster(&space))
            .await
            .map_err(say)?;
        settle(&chat).await;
        a.keep_roster(&space, &chat.roster());
        Ok(Open { hub, chat })
    }

    /// Leaves, once what was said has gone out.
    async fn done(self) -> Result<(), String> {
        self.chat.close();
        self.hub.close();
        tokio::time::sleep(Duration::from_millis(400)).await;
        Ok(())
    }
}

/// Waits until the room has gone quiet for a moment (what the hub kept, and the answer to catching up, come in a
/// burst after the join), six seconds at most.
async fn settle(chat: &SpaceChat) {
    let mut rx = chat.events();
    let until = Instant::now() + Duration::from_secs(6);
    while Instant::now() < until {
        match tokio::time::timeout(Duration::from_millis(1200), rx.recv()).await {
            Ok(Ok(ChatEvent::Closed { .. })) | Err(_) => break,
            _ => {}
        }
    }
}

async fn tail(a: &Args) -> Result<(), String> {
    let space = a.space(None)?;
    let url = a.hub_for(&space);
    let hub = Hub::connect_with(&url, a.keys()?, "cli", a.connect_options())
        .await
        .map_err(|e| format!("{url}: {e}"))?;
    let held = a.held_roster(&space);
    let chat = SpaceChat::open_with_roster(&hub, space.clone(), &a.name_for(&space), held)
        .await
        .map_err(say)?;
    let mut rx = chat.events();
    // What was held when the join answered; what comes after is printed as it comes, caught up on or new.
    for m in chat.messages() {
        println!("{}", message_json(&m));
    }
    let run = async {
        loop {
            match rx.recv().await {
                Ok(e) => {
                    if let ChatEvent::Roster(r) = &e {
                        a.keep_roster(&space, r);
                    }
                    if let Some(j) = event_json(&e) {
                        println!("{j}");
                    }
                    if matches!(e, ChatEvent::Closed { .. } | ChatEvent::Removed { .. }) {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
    };
    match a.secs {
        Some(s) => {
            let _ = tokio::time::timeout(Duration::from_secs(s), run).await;
        }
        None => {
            tokio::select! {
                _ = run => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
    }
    chat.close();
    hub.close();
    tokio::time::sleep(Duration::from_millis(200)).await;
    Ok(())
}

async fn moderate(a: &Args, verb: &str, rest: &[&str]) -> Result<(), String> {
    let (id, role) = match (verb, rest) {
        ("role", [id, role]) => (id.to_string(), Some(role.to_string())),
        ("role", _) => return Err("uplink role <id> <role>".into()),
        (_, [id]) => (id.to_string(), None),
        _ => return Err(format!("uplink {verb} <id>")),
    };
    let open = Open::new(a).await?;
    let chat = &open.chat;
    if verb != "delete" && verb != "remove" && chat.roster().sig.is_none() {
        eprintln!(
            "# No signed roster was heard or kept, so this starts from the space's first roles. If one was made before and \
             has gone from the relay, run `uplink keep` on a server so it is always there."
        );
    }
    let done = match verb {
        "role" => chat.set_role(&id, role.as_deref().unwrap_or("member")),
        "ban" => chat.ban(&id),
        "unban" => chat.unban(&id),
        "remove" => chat.remove(&id),
        "mute" => chat.mute(&id, true),
        "unmute" => chat.mute(&id, false),
        "delete" => chat.delete(&id),
        _ => unreachable!(),
    };
    done.map_err(say)?;
    let r = chat.roster();
    a.keep_roster(&chat.space(), &r);
    println!(
        "{}",
        json!({"ok": true, "did": verb, "id": id, "role": role, "rosterVersion": r.version})
    );
    open.done().await
}

/// Stays in the room for good: hands history and the roster to whoever comes (the library answers their catching
/// up), and says the roster again, kept, after every 150 kept packets heard and every six hours, so it never falls out
/// of the ones the relay keeps. Comes back when the connection drops, waiting longer each time up to a minute.
async fn keep(a: &Args) -> Result<(), String> {
    let space = a.space(None)?;
    let keys = a.keys()?;
    let url = a.hub_for(&space);
    let name = a.name_for(&space);
    let mut wait = 1u64;
    loop {
        let session = async {
            let hub = Hub::connect_with(&url, keys.clone(), "keeper", a.connect_options())
                .await
                .map_err(|e| format!("{url}: {e}"))?;
            let held = a.held_roster(&space);
            let chat = SpaceChat::open_with_roster(&hub, space.clone(), &name, held)
                .await
                .map_err(say)?;
            let mut rx = chat.events();
            settle(&chat).await;
            let r = chat.roster();
            a.keep_roster(&space, &r);
            eprintln!(
                "uplink keep: in {} on {url} as {} ({} messages held, roster version {})",
                space.name,
                keys.id(),
                chat.messages().len(),
                r.version
            );
            let _ = chat.announce_roster();
            let mut since = 0u32;
            let mut said_at = Instant::now();
            loop {
                let heard = tokio::time::timeout(Duration::from_secs(600), rx.recv()).await;
                match heard {
                    Ok(Ok(ChatEvent::Closed { .. })) => break,
                    Ok(Ok(
                        ChatEvent::Message(_)
                        | ChatEvent::Edited { .. }
                        | ChatEvent::Deleted { .. },
                    )) => since += 1,
                    Ok(Ok(ChatEvent::Roster(r))) => {
                        a.keep_roster(&space, &r);
                        since = 0;
                        said_at = Instant::now();
                    }
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                    _ => {}
                }
                if since >= 150 || said_at.elapsed() > Duration::from_secs(6 * 3600) {
                    let _ = chat.announce_roster();
                    since = 0;
                    said_at = Instant::now();
                }
            }
            Ok::<(), String>(())
        };
        tokio::select! {
            r = session => {
                match r {
                    Ok(()) => { eprintln!("uplink keep: the connection closed; coming back"); wait = 1; }
                    Err(e) => eprintln!("uplink keep: {e}; trying again in {wait}s"),
                }
            }
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
        tokio::time::sleep(Duration::from_secs(wait)).await;
        wait = (wait * 2).min(60);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Args {
        parse(words.iter().map(|w| w.to_string())).unwrap()
    }

    #[test]
    fn legacy_requires_deliberate_opt_in() {
        let options = |flag: bool, value: Option<&str>| {
            let mut config = vec!["tail".to_string()];
            if flag {
                config.push("--allow-v1".to_string());
            }
            configured_args(config.into_iter(), value).map(|args| args.connect_options().allow_v1)
        };
        for value in [
            None,
            Some(""),
            Some("  "),
            Some("0"),
            Some(" 0 "),
            Some("false"),
            Some("OFF"),
        ] {
            assert!(!options(false, value).unwrap());
            assert!(options(true, value).unwrap());
        }
        assert!(options(false, Some("1")).unwrap());
        assert!(options(false, Some("yes")).is_err());
        assert!(options(true, Some("invalid")).unwrap());
        assert!(!args(&["tail"]).connect_options().allow_v1);
        assert!(args(&["tail", "--allow-v1"]).connect_options().allow_v1);
    }

    #[test]
    fn a_key_file_holds_a_key_and_a_new_one_is_its_owners_alone() {
        let dir = std::env::temp_dir().join(format!("uplink-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("owner.key");
        let k = Keys::generate();
        write_key(&path, &k).unwrap();
        assert!(
            write_key(&path, &k).is_err(),
            "never over one that is there"
        );
        let a = args(&["id", "--key-file", path.to_str().unwrap()]);
        assert_eq!(a.keys().unwrap().id(), k.id());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        #[cfg(windows)]
        {
            let acl = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", r#"
                    $ErrorActionPreference = 'Stop'
                    # Windows PowerShell can inherit a module path for a different PowerShell version.
                    $acl = [System.IO.File]::GetAccessControl($env:UPLINK_TEST_KEY_PATH)
                    $rules = $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])
                    if (!$acl.AreAccessRulesProtected -or $rules.Count -ne 1 -or
                        $rules[0].IdentityReference.Value -ne 'S-1-3-4' -or
                        $rules[0].AccessControlType -ne 'Allow') { exit 1 }
                "#])
                .env("UPLINK_TEST_KEY_PATH", &path)
                .status().unwrap();
            assert!(
                acl.success(),
                "key file must have an owner-only protected ACL"
            );
        }
        assert_eq!(
            key_in(&format!("# note\n{}\n", k.scalar_hex()))
                .unwrap()
                .id(),
            k.id()
        );
        assert!(key_in("nothing here").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_roster_is_kept_between_runs() {
        let dir = std::env::temp_dir().join(format!("uplink-cli-roster-{}", std::process::id()));
        let owner = Keys::generate();
        let space = Space::create("Kept", Some(&owner));
        let a = args(&["roster", "--state", dir.to_str().unwrap()]);
        assert!(a.held_roster(&space).is_none());
        let r = Roster::first_in(&space.owner, space.kind, &space.chat_room())
            .next_by(&owner.id())
            .unwrap()
            .signed_by(&owner);
        a.keep_roster(&space, &r);
        let held = a.held_roster(&space).unwrap();
        assert!(held == r && held.trusted_in(&space.owner, &space.chat_room()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
