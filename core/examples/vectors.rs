//! Writes vectors/core.json: what every Uplink library must reproduce byte for byte. Every value comes from fixed
//! inputs, so the file is the same each time it is written. `cargo run --example vectors > vectors/core.json`.

use serde_json::json;
use uplink_core::chat::{open_signed, sign_packet};
use uplink_core::crypto::{self, Keys};
use uplink_core::hub::sign_in_message;
use uplink_core::{Embed, Message, Perm, Role, Roster, Space, SpaceKind};

fn main() {
    let a = Keys::from_hex(&"11".repeat(32)).unwrap();
    let b = Keys::from_hex(&"22".repeat(32)).unwrap();
    let seed = "3c".repeat(32);
    let space = Space {
        seed: seed.clone(),
        name: "Global chat".into(),
        owner: a.public_hex(),
        kind: SpaceKind::Text,
        relay: None,
        members_only: false,
        channel_of: None,
    };
    let ro = space.read_only_room().unwrap();
    let nonce = [9u8; 12];
    let clear = json!({"t": "msg", "id": "0123456789abcdef", "x": "Hello, Uplink — ünïcödé ✓", "at": 1765000000000u64, "n": "Platform"}).to_string();
    let key = space.key();
    let mut roster = Roster::first(&a.public_hex(), SpaceKind::Text).next();
    roster.banned.insert(b.id());
    roster.grant_admin(&a, &"ab".repeat(16));
    let roster = roster.signed_by(&a);

    // A feed: newcomers comment under posts, members (the leaders) post. What each may write, and which messages every
    // library takes from whom.
    let mut feed = Roster::first(&a.public_hex(), SpaceKind::Text).next();
    feed.roles.push(
        Role::from_json(
            &json!({"id": "commenter", "n": "Commenter", "p": ["invite", "comment"], "r": 5}),
        )
        .unwrap(),
    );
    feed.newcomer = "commenter".into();
    let leader = "cd".repeat(16);
    let reader = "ef".repeat(16);
    feed.assigned.insert(leader.clone(), "member".into());
    feed.banned.insert(b.id());
    let feed = feed.signed_by(&a);
    let post = |id: &str, th: Option<&str>| {
        let mut m =
            json!({"id": id, "x": "Long BTC at 97k", "at": 1765000000000u64, "n": "Leader"});
        if let Some(t) = th {
            m["th"] = t.into();
        }
        m
    };
    let feed_cases: Vec<_> = [
        (&leader, post("1111111111111111", None)),
        (&reader, post("2222222222222222", None)),
        (&reader, post("3333333333333333", Some("1111111111111111"))),
        (&leader, post("4444444444444444", Some("1111111111111111"))),
        (&b.id(), post("5555555555555555", Some("1111111111111111"))),
        (&a.id(), post("6666666666666666", None)),
    ]
    .into_iter()
    .map(|(from, m)| {
        let msg = Message::from_json(&m, from).unwrap();
        let taken = feed.can(from, Perm::to_write(msg.thread.is_some()));
        json!({"from": from, "json": m, "taken": taken})
    })
    .collect();
    let feed_can: Vec<_> = [a.id(), leader.clone(), reader.clone(), b.id()]
        .iter()
        .map(|id| json!({"id": id, "chat": feed.can(id, Perm::Chat), "comment": feed.can(id, Perm::Comment)}))
        .collect();
    let hub_nonce = [5u8; 32];

    // Cards as they may come, and as every library reads them (src/embed.rs has the rules).
    let trade = json!({
        "k": "trade", "ti": "BTC/USDT long", "ds": "Swing entry on the 4h retest", "u": "https://trade.example/t/123",
        "c": "#16a34a", "fl": [{"n": "Entry", "v": "64,200"}, {"n": "Stop", "v": "63,100"}, {"n": "Target", "v": "66,000"}],
        "ac": [{"l": "Open trade", "u": "https://trade.example/t/123/open", "id": "open"}, {"l": "Follow", "id": "follow:123"}],
        "ft": "Pro signals", "d": {"trade": "123", "symbol": "BTCUSDT", "side": "long", "size": 0.25, "tags": ["swing", "4h"]}
    });
    let many_fields: Vec<_> = (0..10)
        .map(|i| json!({"n": format!("F{i}"), "v": format!("{i}")}))
        .collect();
    let messy = json!({
        "k": "Trade!", "ti": format!("  📈 {}  ", "✓".repeat(130)), "ds": "  words\nand more  ", "u": "http://trade.example/t/1",
        "c": "#ABCDEF", "fl": [{"n": "Empty", "v": "  "}, {"v": "no name"}, {"n": 5, "v": "x"}, "not a field"],
        "ac": [{"l": "No target"}, {"l": "Bad link", "u": "javascript:alert(1)", "id": "ok.id"}, {"l": "", "id": "x"},
               {"l": "Bad id", "id": "has space"}, {"l": "Spaced link", "u": "https://a.example/b c"},
               {"l": "One", "id": "1"}, {"l": "Two", "id": "2"}, {"l": "Three", "id": "3"}],
        "ft": 7, "d": ["not", "an", "object"]
    });
    let cases = [
        json!([trade.clone()]),
        json!([messy]),
        json!([{"k": "trade", "fl": many_fields, "c": "red", "d": {"big": "x".repeat(2100)}}]),
        json!([{"k": "trade"}, {"k": "only-kind", "c": "#000000"}, "nope", 5, {"u": "https://only.example/link", "k": "UPPER"}]),
        json!([
            trade.clone(),
            trade.clone(),
            trade.clone(),
            trade.clone(),
            trade.clone(),
            trade.clone()
        ]),
        json!({"not": "a list"}),
    ];
    let embed_cases: Vec<_> = cases
        .iter()
        .map(|em| json!({"em": em, "read": Embed::list_from_json(Some(em)).iter().map(Embed::to_json).collect::<Vec<_>>()}))
        .collect();
    let card = Embed::from_json(&trade).unwrap();
    let with_card = Message {
        id: "0123456789abcdef".into(),
        from: b.id(),
        name: "Signals".into(),
        text: "New signal".into(),
        at: 1765000000000,
        edited: None,
        reply_to: None,
        thread: None,
        parent: None,
        depth: 0,
        embeds: vec![card.clone()],
        no_comments: false,
        raw: serde_json::Value::Null,
        signed: false,
        packet: None,
        edit_packet: None,
        automod: None,
        hidden: None,
    };
    let card_only = Message {
        text: String::new(),
        embeds: vec![card.clone(), Embed::new("note").title("Second card")],
        ..with_card.clone()
    };

    // Signed packets (PROTOCOL.md): the same fields, key order and signature give the same text in every library.
    let room = space.chat_room();
    let object = |v: serde_json::Value| v.as_object().unwrap().clone();
    let said = json!({"id": "0123456789abcdef", "x": "Hello, Uplink — ünïcödé ✓", "at": 1765000000000u64, "n": "Platform"});
    let packets = [
        ("msg", said.clone()),
        (
            "edit",
            json!({"id": "0123456789abcdef", "x": "Hello again", "ed": 1765000001000u64}),
        ),
        ("del", json!({"id": "0123456789abcdef"})),
        ("kick", json!({"to": b.id()})),
    ]
    .map(|(kind, fields)| {
        let text = sign_packet(&a, &room, kind, object(fields.clone()));
        assert_eq!(open_signed(&text, kind, &room).unwrap().1, a.id());
        json!({"kind": kind, "fields": fields, "packet": text, "writer": a.id()})
    });
    let good = sign_packet(&a, &room, "msg", object(said.clone()));
    let with_t = {
        let mut f = object(said.clone());
        f.insert("t".into(), "msg".into());
        f.insert("k".into(), a.public_hex().into());
        let body = serde_json::Value::Object(f).to_string();
        let sig = hex::encode(a.sign(&uplink_core::chat::signed_message(&room, "msg", &body)));
        format!("{{\"t\":\"msg\",\"sg\":\"{sig}\",{}", &body[1..])
    };
    let packet_reads = [
        (good.clone(), "msg", room.clone(), true),
        (good.replace("Hello, Uplink", "Goodbye, Uplink"), "msg", room.clone(), false),
        (good.clone(), "msg", "cd".repeat(16), false),
        (good.clone(), "edit", room.clone(), false),
        (good.replacen("{\"t\"", "{ \"t\"", 1), "msg", room.clone(), false),
        (with_t, "msg", room.clone(), false),
    ]
    .map(|(packet, kind, room, reads)| json!({"packet": packet, "kind": kind, "room": room, "reads": reads}));

    // Rosters of form 2: the owner's first (epoch 1) and an admin's after it, each good in this space alone.
    // With the roles a new space had before its moderators could ban, as these vectors were written.
    let mut two = Roster {
        roles: Role::defaults_for(SpaceKind::Text),
        ..Roster::first_in(&a.public_hex(), SpaceKind::Text, &room)
    }
    .next_by(&a.id())
    .unwrap();
    two.banned.insert("cd".repeat(16));
    two.grant_admin(&a, &b.id());
    let two = two.signed_by(&a);
    let mut three = two.next_by(&b.id()).unwrap();
    three.muted.insert("ef".repeat(16));
    let three = three.signed_by(&b);
    let rosters: Vec<_> = [&two, &three]
        .iter()
        .map(|r| {
            assert!(r.trusted_in(&a.public_hex(), &room) && !r.trusted_in(&a.public_hex(), &"cd".repeat(16)));
            json!({"json": r.to_json(), "signed": String::from_utf8(r.signed_bytes()).unwrap(), "epoch": r.epoch, "version": r.version})
        })
        .collect();

    // The same JSON text, read by every library with its own reader: what is a roster, what is a message, what is a
    // card's link. Each is written out as text, since how a number is written decides.
    let roster_text = roster.to_json().to_string();
    let two_text = two.to_json().to_string();
    let roster_reads: Vec<_> = [
        (roster_text.clone(), true),
        (roster_text.replacen("\"v\":1", "\"v\":1.0", 1), false),
        (roster_text.replacen("\"v\":1", "\"v\":1e0", 1), false),
        (
            roster_text.replacen("\"v\":1", "\"v\":2147483648", 1),
            false,
        ),
        (roster_text.replacen("\"r\":30", "\"r\":30.0", 1), false),
        (
            roster_text.replacen(&format!("\"{}\"", b.id()), "\"NOT-AN-ID\"", 1),
            false,
        ),
        (two_text.clone(), true),
        (two_text.replacen("\"sv\":2", "\"sv\":3", 1), false),
        (two_text.replacen("\"e\":1", "\"e\":1.0", 1), false),
        (two_text.replacen("\"sv\":2,", "", 1), false),
    ]
    .iter()
    .map(|(text, reads)| {
        let read = Roster::from_json(&serde_json::from_str(text).unwrap())
            .is_some_and(|r| r.trusted_in(&a.public_hex(), &room));
        assert_eq!(read, *reads, "{text}");
        json!({"text": text, "reads": reads})
    })
    .collect();
    let message_text = |at: &str, x: &str, th: &str| {
        format!(
            "{{\"id\":\"0123456789abcdef\",\"x\":{},\"at\":{at},\"n\":\"N\"{th}}}",
            json!(x)
        )
    };
    let deep = |n: usize| format!(",\"new\":{}{}", "[".repeat(n), "]".repeat(n));
    let message_reads: Vec<_> = [
        (message_text("1765000000000", "words", ""), true),
        (message_text("1765000000000.0", "words", ""), false),
        (message_text("1.765e12", "words", ""), false),
        (message_text("9007199254740991", "words", ""), true),
        (message_text("9007199254740992", "words", ""), false),
        (message_text("-1", "words", ""), false),
        (message_text("0", "words", ""), true),
        (message_text("-0", "words", ""), false),
        (message_text("1765000000000", "words", &deep(47)), true),
        (message_text("1765000000000", "words", &deep(48)), false),
        (message_text("1765000000000", "\u{85}", ""), false),
        (message_text("1765000000000", "\u{feff}", ""), true),
        (message_text("1765000000000", "\u{3000}words\u{85}", ""), true),
        (message_text("1765000000000", "words", &format!(",\"th\":\"{}\"", "é".repeat(64))), true),
    ]
    .iter()
    .map(|(text, reads)| {
        let m = Message::from_json(&serde_json::from_str(text).unwrap(), &a.id());
        assert_eq!(m.is_some(), *reads, "{text}");
        json!({"text": text, "reads": reads, "words": m.as_ref().map(|m| m.text.clone()), "thread": m.and_then(|m| m.thread)})
    })
    .collect();
    // Not JSON at all to any library: half a surrogate pair, something after the end, a leading zero.
    let not_json: Vec<_> = [
        "{\"x\":\"\\ud800\"}",
        "{\"x\":\"\\udc00\\ud800\"}",
        "{\"x\":1}]",
        "{\"x\":01}",
        "{\"x\":+1}",
        "{\"x\":\"a\nb\"}",
        "{'x':1}",
        "{\"x\":1,}",
    ]
    .iter()
    .map(|t| {
        assert!(serde_json::from_str::<serde_json::Value>(t).is_err(), "{t}");
        json!(t)
    })
    .collect();
    let links: Vec<_> = [
        ("https://trade.example/t/1", true),
        ("https://trade.example/@leader", true),
        ("https://bank.example@evil.example/", false),
        ("https://bank.example%40x@evil.example/", false),
        ("https:///bank.example@evil.example/", false),
        ("https://\\/bank.example@evil.example/", false),
        ("https://bank.example\\@evil.example/", false),
        ("https://?x", false),
        ("https://trade.example", true),
        ("https://trade.example/\u{202e}gpj.exe", false),
        ("https://trade\u{feff}.example/", false),
        ("\u{feff}https://trade.example/", false),
        ("https://trade.example/\u{200b}", false),
        ("\u{85}https://trade.example/", true),
        ("http://trade.example/", false),
    ]
    .iter()
    .map(|(link, ok)| {
        assert_eq!(uplink_core::embed::link_of(link).is_some(), *ok, "{link}");
        json!({"link": link, "ok": ok})
    })
    .collect();

    let out = json!({
        "about": "Uplink SDK test vectors: every library reproduces these. Keys are hex scalars; signatures are ECDSA P-256 over SHA-256, r||s; RFC 6979 makes them deterministic, but a library need only make signatures that verify and verify these.",
        "keys": [
            {"scalar": a.scalar_hex(), "public": a.public_hex(), "id": a.id()},
            {"scalar": b.scalar_hex(), "public": b.public_hex(), "id": b.id()},
        ],
        "conversation_key": hex::encode(crypto::conversation_key(&a, b.public()).unwrap()),
        "derive": [
            {"key": seed, "label": "voice room", "out": hex::encode(crypto::derive(&hex::decode(&seed).unwrap(), "voice room"))},
        ],
        "signature": {"key": a.public_hex(), "message": hex::encode(b"ghost-sdk vector"), "sig": hex::encode(a.sign(b"ghost-sdk vector"))},
        "sign_in": {
            "nonce": hex::encode(hub_nonce),
            "v1_message": hex::encode(sign_in_message(&hub_nonce, None)),
            "v2_host": "satellite.im",
            "v2_message": hex::encode(sign_in_message(&hub_nonce, Some("satellite.im"))),
        },
        "space": {
            "seed": seed,
            "name": space.name,
            "owner": space.owner,
            "kind": "text",
            "link": space.link(),
            "room": space.room(),
            "token": space.token(),
            "key": hex::encode(key),
            "chat_room": space.chat_room(),
            "chat_token": space.chat_token(),
            "read_only_room": ro.room,
            "read_only_base": ro.base,
        },
        "seal": {"key": hex::encode(key), "nonce": hex::encode(nonce), "clear": clear, "sealed": hex::encode(crypto::seal_with_nonce(&key, &nonce, clear.as_bytes()).unwrap())},
        "roster": {"owner": a.public_hex(), "json": roster.to_json(), "signed": String::from_utf8(roster.signed_bytes()).unwrap()},
        "comment": {
            "about": "the comment permission: a role with it writes in a post's thread (th) and nowhere else; Send messages (chat) covers it. can: what each may do; messages: which a library takes from whom",
            "owner": a.public_hex(),
            "json": feed.to_json(),
            "signed": String::from_utf8(feed.signed_bytes()).unwrap(),
            "can": feed_can,
            "messages": feed_cases,
        },
        "embeds": {
            "about": "em as it may come, and the cards every library reads from it (as each writes them back); messages with cards as said, with the words (w) and the line for a reader without cards (x)",
            "cases": embed_cases,
            "messages": [
                {"json": with_card.to_json(), "text": with_card.text},
                {"json": card_only.to_json(), "text": card_only.text},
            ],
        },
        "signed_packets": {
            "about": "PROTOCOL.md, Signed packets: `fields` signed by the first key for the chat room `room` gives `packet`, byte for byte; `reads`: whether a library reads the packet, and nothing else",
            "room": room,
            "packets": packets,
            "reads": packet_reads,
        },
        "rosters_v2": {
            "about": "PROTOCOL.md, Rosters, form 2: believed in `room` (the space of `owner`) and in no other",
            "owner": a.public_hex(),
            "room": room,
            "rosters": rosters,
        },
        "reads": {
            "about": "JSON text as each library reads it with its own reader: `reads` says whether a roster is believed in `rosters_v2.room`, whether a message is a message (`words`, `thread`: what it reads), and whether a card may have the link",
            "rosters": roster_reads,
            "messages": message_reads,
            "not_json": not_json,
            "links": links,
        },
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}
