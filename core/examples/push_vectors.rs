//! Writes vectors/push.json: what every Uplink library's pushes must do (`PROTOCOL.md`, "Push"), from fixed inputs, so
//! the file is the same each time it is written. `cargo run --example push_vectors > vectors/push.json`.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Map, Value};
use uplink_core::chat::sign_packet;
use uplink_core::crypto::{self, Keys};
use uplink_core::push::{self, Hint, Platform, PushKeys, PushKind, PushRegistration};
use uplink_core::{Role, Roster, Space, SpaceKind};

fn hint_json(h: &Hint) -> Value {
    json!({
        "id": h.id, "from": h.from, "n": h.name, "at": h.at,
        "kinds": h.kinds.iter().map(|k| k.name()).collect::<Vec<_>>(),
        "to": h.to, "rp": h.reply_to, "th": h.thread,
    })
}

/// A hint as the vectors give it to be sealed: without `from`, which is the signer's.
fn hint_input(h: &Hint) -> Value {
    let mut v = hint_json(h);
    v.as_object_mut().unwrap().remove("from");
    v
}

fn fields(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn main() {
    let a = Keys::from_hex(&"11".repeat(32)).unwrap(); // the owner
    let b = Keys::from_hex(&"22".repeat(32)).unwrap(); // banned
    let c = Keys::from_hex(&"33".repeat(32)).unwrap(); // a leader in the feed
    let d = Keys::from_hex(&"44".repeat(32)).unwrap(); // a reader in the feed: comments only
    let e = Keys::from_hex(&"55".repeat(32)).unwrap(); // a member, then a moderator, of an open chat
    let space = Space {
        seed: "3c".repeat(32),
        name: "Global chat".into(),
        owner: a.public_hex(),
        kind: SpaceKind::Text,
        relay: None,
        members_only: false,
        channel_of: None,
    };
    let other = Space {
        seed: "4d".repeat(32),
        ..space.clone()
    };
    let p = PushKeys::of(&space.key());
    let wrong = PushKeys::of(&other.key());
    let nonce = |n: u8| [n; 12];
    let at = 1_765_000_000_000u64;
    let now = at + 300_000;

    // A feed: newcomers comment, the leader (a member) and the owner post; b is banned.
    let mut feed = Roster::first(&a.public_hex(), SpaceKind::Text).next();
    feed.roles.push(
        Role::from_json(
            &json!({"id": "commenter", "n": "Commenter", "p": ["invite", "comment"], "r": 5}),
        )
        .unwrap(),
    );
    feed.newcomer = "commenter".into();
    feed.assigned.insert(c.id(), "member".into());
    feed.banned.insert(b.id());
    let feed = feed.signed_by(&a);
    // An open chat: everyone posts; e is a moderator.
    let mut open = Roster::first(&a.public_hex(), SpaceKind::Text).next();
    let open_member = open.clone().signed_by(&a);
    open.assigned.insert(e.id(), "moderator".into());
    let open_mod = open.signed_by(&a);

    let hint = |id: &str,
                name: &str,
                kinds: &[PushKind],
                to: &[&Keys],
                rp: Option<&str>,
                th: Option<&str>| Hint {
        id: id.into(),
        from: String::new(),
        name: name.into(),
        at,
        kinds: kinds.to_vec(),
        to: to.iter().map(|k| k.id()).collect(),
        reply_to: rp.map(String::from),
        thread: th.map(String::from),
    };
    use PushKind::{LeaderPost as LP, ReplyToMe as RM};

    // --- hints sealed byte for byte -----------------------------------------------------------------------------------
    let post = hint("1111111111111111", "Leader", &[LP], &[], None, None);
    let comment = hint(
        "2222222222222222",
        "Reader",
        &[RM],
        &[&c],
        Some("1111111111111111"),
        Some("1111111111111111"),
    );
    let quote = hint(
        "3333333333333333",
        "  Léa ✓  ",
        &[RM, LP, RM],
        &[&d, &a, &d],
        Some("2222222222222222"),
        None,
    );
    let long = hint("4444444444444444", &"n".repeat(70), &[LP], &[], None, None);
    let sealed_cases = [
        ("a leader's post", &c, &post, 1u8),
        ("a comment answering the leader", &d, &comment, 2),
        ("a post that quotes two people: replies first as given, each once; names sorted, each once; the name trimmed", &c, &quote, 3),
        ("a name cut at 64 characters", &a, &long, 4),
    ];
    let mut sealed = Vec::new();
    let mut by_about = std::collections::HashMap::new();
    for (about, signer, h, n) in sealed_cases {
        let s = push::seal_hint_with_nonce(&p, signer, h, &nonce(n));
        let opened = push::open_hint(&p, &s).unwrap();
        by_about.insert(h.id.clone(), B64.encode(&s));
        sealed.push(json!({
            "about": about,
            "signer": signer.scalar_hex(),
            "nonce": hex::encode(nonce(n)),
            "hint": hint_input(h),
            "h": B64.encode(&s),
            "frame": push::hint_frame(&p, h, &s),
            "opened": hint_json(&opened),
        }));
    }

    // --- what opens ---------------------------------------------------------------------------------------------------
    let pad = |mut t: String| {
        let n = (push::HINT_PAD - t.len() % push::HINT_PAD) % push::HINT_PAD;
        t.push_str(&" ".repeat(n));
        t
    };
    let raw =
        |keys: &PushKeys, signer: &Keys, room: &str, kind: &str, f: Value, n: u8, padded: bool| {
            let t = sign_packet(signer, room, kind, fields(f));
            let t = if padded { pad(t) } else { t };
            B64.encode(crypto::seal_with_nonce(&keys.hint_key, &nonce(n), t.as_bytes()).unwrap())
        };
    let good = json!({"id": "5555555555555555", "at": at, "n": "Leader", "w": ["lp"], "to": []});
    let with = |k: &str, v: Value| {
        let mut g = good.clone();
        g[k] = v;
        g
    };
    let without = |k: &str| {
        let mut g = good.clone();
        g.as_object_mut().unwrap().remove(k);
        g
    };
    let many: Vec<String> = (0..9).map(|i| format!("{i:032x}")).collect();
    let eight: Vec<String> = many[..8].to_vec();
    let opens_raw: Vec<(&str, String)> = vec![
        (
            "as sealed",
            raw(&p, &c, &p.scope, "push", good.clone(), 20, true),
        ),
        (
            "not padded: opens all the same",
            raw(&p, &c, &p.scope, "push", good.clone(), 21, false),
        ),
        (
            "sealed with another space's keys",
            raw(&wrong, &c, &p.scope, "push", good.clone(), 22, true),
        ),
        (
            "signed for another space's scope",
            raw(&p, &c, &wrong.scope, "push", good.clone(), 23, true),
        ),
        (
            "signed as a message, not a hint",
            raw(&p, &c, &p.scope, "msg", good.clone(), 24, true),
        ),
        (
            "a kind nobody knows, and nothing else",
            raw(&p, &c, &p.scope, "push", with("w", json!(["zz"])), 25, true),
        ),
        (
            "a kind nobody knows beside one known: the known one",
            raw(
                &p,
                &c,
                &p.scope,
                "push",
                with("w", json!(["zz", "rm", "lp", "rm"])),
                26,
                true,
            ),
        ),
        (
            "no kinds",
            raw(&p, &c, &p.scope, "push", with("w", json!([])), 27, true),
        ),
        (
            "eight people named",
            raw(&p, &c, &p.scope, "push", with("to", json!(eight)), 28, true),
        ),
        (
            "nine people named",
            raw(&p, &c, &p.scope, "push", with("to", json!(many)), 29, true),
        ),
        (
            "somebody named who is no id",
            raw(
                &p,
                &c,
                &p.scope,
                "push",
                with("to", json!(["ABABABABABABABABABABABABABABABAB"])),
                30,
                true,
            ),
        ),
        (
            "no message id",
            raw(&p, &c, &p.scope, "push", with("id", json!("")), 31, true),
        ),
        (
            "a message id of 65 characters",
            raw(
                &p,
                &c,
                &p.scope,
                "push",
                with("id", json!("i".repeat(65))),
                32,
                true,
            ),
        ),
        (
            "a time written 1.0",
            raw(&p, &c, &p.scope, "push", with("at", json!(1.0)), 33, true),
        ),
        (
            "no name",
            raw(&p, &c, &p.scope, "push", without("n"), 34, true),
        ),
        (
            "no list of people",
            raw(&p, &c, &p.scope, "push", without("to"), 35, true),
        ),
        (
            "a reply's id of 65 characters, and a thread that is no string: neither",
            raw(
                &p,
                &c,
                &p.scope,
                "push",
                with("rp", json!("r".repeat(65)))
                    .as_object()
                    .map(|o| {
                        let mut o = o.clone();
                        o.insert("th".into(), json!(7));
                        Value::Object(o)
                    })
                    .unwrap(),
                36,
                true,
            ),
        ),
        (
            "a fields' order of the writer's own: what is signed is what is read",
            raw(
                &p,
                &c,
                &p.scope,
                "push",
                json!({"to": [], "w": ["lp"], "n": "Leader", "at": at, "id": "5555555555555555"}),
                37,
                true,
            ),
        ),
        ("a line feed after the signed text", {
            let t = sign_packet(&c, &p.scope, "push", fields(good.clone())) + "\n";
            B64.encode(crypto::seal_with_nonce(&p.hint_key, &nonce(38), t.as_bytes()).unwrap())
        }),
        (
            "not UTF-8",
            B64.encode(
                crypto::seal_with_nonce(&p.hint_key, &nonce(39), &[0xff, 0xfe, b'{']).unwrap(),
            ),
        ),
        ("not base64", "!!!".into()),
        (
            "cut short",
            B64.encode(&B64.decode(by_about["1111111111111111"].as_bytes()).unwrap()[..40]),
        ),
    ];
    let opens: Vec<Value> = opens_raw
        .into_iter()
        .map(|(about, h)| {
            let opened = push::open_hint_b64(&p, &h)
                .map(|x| hint_json(&x))
                .unwrap_or(Value::Null);
            json!({"about": about, "h": h, "opened": opened})
        })
        .collect();

    // --- what shows, to whom ------------------------------------------------------------------------------------------
    let seal = |signer: &Keys, h: &Hint, n: u8| {
        B64.encode(push::seal_hint_with_nonce(&p, signer, h, &nonce(n)))
    };
    let all = ["leaderPost", "replyToMe"];
    let late = Hint {
        at: now + 300_001,
        ..post.clone()
    };
    let just = Hint {
        at: now + 300_000,
        ..post.clone()
    };
    let leader_in_thread = hint(
        "6666666666666666",
        "Leader",
        &[LP],
        &[],
        None,
        Some("1111111111111111"),
    );
    let shows_cases: Vec<(&str, &Roster, &Keys, Vec<&str>, String, Value)> = vec![
        (
            "a leader's post, to a reader who wants posts",
            &feed,
            &d,
            all.to_vec(),
            seal(&c, &post, 40),
            "leaderPost".into(),
        ),
        (
            "a leader's post, to a reader who wants only replies",
            &feed,
            &d,
            vec!["replyToMe"],
            seal(&c, &post, 40),
            Value::Null,
        ),
        (
            "a leader's own post, to the leader",
            &feed,
            &c,
            all.to_vec(),
            seal(&c, &post, 40),
            Value::Null,
        ),
        (
            "a reader's hint that says it is a leader's post",
            &feed,
            &a,
            all.to_vec(),
            seal(&d, &post, 41),
            Value::Null,
        ),
        (
            "a leader's post hint for a message in a thread",
            &feed,
            &d,
            all.to_vec(),
            seal(&c, &leader_in_thread, 42),
            Value::Null,
        ),
        (
            "a comment answering the leader, to the leader",
            &feed,
            &c,
            vec!["replyToMe"],
            seal(&d, &comment, 43),
            "replyToMe".into(),
        ),
        (
            "a comment answering the leader, to the leader, who wants only posts",
            &feed,
            &c,
            vec!["leaderPost"],
            seal(&d, &comment, 43),
            Value::Null,
        ),
        (
            "a comment answering the leader, to the owner, whom it doesn't name",
            &feed,
            &a,
            all.to_vec(),
            seal(&d, &comment, 43),
            Value::Null,
        ),
        (
            "a leader's post answering a reader, to the reader: a reply first",
            &feed,
            &d,
            all.to_vec(),
            seal(&c, &quote, 44),
            "replyToMe".into(),
        ),
        (
            "a leader's post answering a reader, to somebody it doesn't name",
            &feed,
            &e,
            all.to_vec(),
            seal(&c, &quote, 44),
            "leaderPost".into(),
        ),
        (
            "a banned writer's post",
            &feed,
            &d,
            all.to_vec(),
            seal(&b, &post, 45),
            Value::Null,
        ),
        (
            "the owner's post",
            &feed,
            &d,
            all.to_vec(),
            seal(&a, &post, 46),
            "leaderPost".into(),
        ),
        (
            "a post dated more than 5 minutes ahead",
            &feed,
            &d,
            all.to_vec(),
            seal(&c, &late, 47),
            Value::Null,
        ),
        (
            "a post dated 5 minutes ahead",
            &feed,
            &d,
            all.to_vec(),
            seal(&c, &just, 48),
            "leaderPost".into(),
        ),
        (
            "an open chat: a member's post",
            &open_member,
            &d,
            all.to_vec(),
            seal(&e, &post, 49),
            Value::Null,
        ),
        (
            "an open chat: a moderator's post",
            &open_mod,
            &d,
            all.to_vec(),
            seal(&e, &post, 49),
            "leaderPost".into(),
        ),
    ];
    let shows: Vec<Value> = shows_cases
        .into_iter()
        .map(|(about, roster, me, wants, h, expect)| {
            // Checked here as each library will.
            let opened = push::open_hint_b64(&p, &h).unwrap();
            let w: Vec<PushKind> = wants.iter().map(|k| PushKind::from_name(k).unwrap()).collect();
            let got = push::hint_shows(&opened, &me.id(), roster, &w, now);
            assert_eq!(got.map(|k| Value::from(k.name())).unwrap_or(Value::Null), expect, "{about}");
            json!({"about": about, "roster": roster.to_json(), "me": me.id(), "wants": wants, "h": h, "shows": expect})
        })
        .collect();

    // --- the frames ---------------------------------------------------------------------------------------------------
    let reg = |platform: Platform,
               token: &str,
               wants: &[PushKind],
               env: Option<&str>,
               app: Option<&str>,
               ios: Option<&str>| PushRegistration {
        platform,
        token: token.into(),
        wants: wants.to_vec(),
        env: env.map(String::from),
        app: app.map(String::from),
        ios: ios.map(String::from),
    };
    let fcm = "fcm-token:APA91bE_example-0123456789";
    let apns = "ab".repeat(32);
    let regs = [
        (
            "FCM, posts and replies: with the reply bucket",
            reg(Platform::Fcm, fcm, &[LP, RM], None, None, None),
        ),
        (
            "APNs, posts only: no bucket",
            reg(
                Platform::Apns,
                &apns,
                &[LP],
                Some("sandbox"),
                Some("com.hellotrade.app"),
                Some("nse"),
            ),
        ),
        (
            "kinds said twice and out of order",
            reg(Platform::Fcm, fcm, &[RM, LP, RM], None, None, None),
        ),
        ("no token", reg(Platform::Fcm, "", &[LP], None, None, None)),
        (
            "a token with a space",
            reg(Platform::Fcm, "abc def", &[LP], None, None, None),
        ),
        (
            "nothing wanted",
            reg(Platform::Fcm, fcm, &[], None, None, None),
        ),
    ];
    let registrations: Vec<Value> = regs
        .iter()
        .map(|(about, r)| {
            let frame = push::reg_frame(&p, r, &d.id()).ok().unwrap_or(Value::Null);
            let mut input = json!({
                "platform": r.platform.wire(), "token": r.token,
                "wants": r.wants.iter().map(|k| k.name()).collect::<Vec<_>>(),
            });
            for (k, v) in [("env", &r.env), ("app", &r.app), ("ios", &r.ios)] {
                if let Some(v) = v {
                    input[k] = v.clone().into();
                }
            }
            json!({"about": about, "me": d.id(), "reg": input, "frame": frame})
        })
        .collect();

    let buckets: Vec<Value> = [&a, &b, &c, &d, &e]
        .iter()
        .map(|k| json!({"id": k.id(), "bucket": p.bucket(&k.id())}))
        .collect();

    // The keys as an app keeps them for its background push handler, and forms that must be refused.
    let saved = p.to_json();
    let with = |k: &str, v: Value| {
        let mut j = saved.clone();
        j[k] = v;
        j
    };
    let without = |k: &str| {
        let mut j = saved.clone();
        j.as_object_mut().unwrap().shift_remove(k);
        j
    };
    let s = saved["s"].as_str().unwrap();
    let t = saved["t"].as_str().unwrap();
    let refused: Vec<(&str, Value)> = vec![
        ("not an object", json!([1, s, t])),
        ("version 2", with("v", json!(2))),
        ("version as text", with("v", json!("1"))),
        ("no version", without("v")),
        ("no reply key", without("r")),
        ("a scope of 15 bytes", with("s", json!(&s[..30]))),
        ("a scope in capitals", with("s", json!(s.to_uppercase()))),
        ("a token of 33 bytes", with("t", json!(format!("{t}00")))),
        (
            "a hint key that isn't hex",
            with("h", json!("zz".repeat(32))),
        ),
        ("a reply key as a number", with("r", json!(7))),
        (
            "a field it doesn't have",
            with("k", json!(hex::encode(space.key()))),
        ),
    ];
    let kept = json!({
        "json": saved,
        "text": serde_json::to_string(&saved).unwrap(),
        "refused": refused.iter().map(|(about, j)| json!({"about": about, "json": j})).collect::<Vec<_>>(),
    });
    assert_eq!(PushKeys::from_json(&kept["json"]), Some(p.clone()));
    for (about, j) in &refused {
        assert_eq!(PushKeys::from_json(j), None, "{about}");
    }

    let out = json!({
        "about": "What every Uplink library's pushes must do (PROTOCOL.md, \"Push\"). `key` is the space's key, from `space_link`; the scope, its token, the hint key and the reply key are made from it, and each id's reply bucket. `sealed`: hints each library seals byte for byte from the signer's key, the nonce and the hint (signatures are deterministic, RFC 6979), the frame that carries one, and what opening it gives. `opens`: what opens, and what doesn't (null). `shows`: whether a device shows a hint, as what, by the roster it holds, at `now`. `registrations`: the frame that registers a device (null: refused). `kept`: the push keys as an app keeps them (`json`, and `text`, the same written out, byte for byte), and forms that must be refused. Frames are compared as JSON, not as text.",
        "space_link": space.link(),
        "key": hex::encode(space.key()),
        "scope": p.scope,
        "token": p.token,
        "hint_key": hex::encode(p.hint_key),
        "reply_key": hex::encode(p.reply_key),
        "buckets": buckets,
        "now": now,
        "sealed": sealed,
        "opens": opens,
        "shows": shows,
        "registrations": registrations,
        "unreg": push::unreg_frame(Some(&p.scope)),
        "unreg_all": push::unreg_frame(None),
        "kept": kept,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
