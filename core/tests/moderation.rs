//! Moderation (`PROTOCOL.md`, "Moderation"), run against a relay in this process: who may, hiding for review, timeouts,
//! a moderator's ban, kick, and reports. The shared vectors are read in `src/chat.rs` and `src/moderation.rs`.

use std::sync::{Arc, Mutex};

use uplink_core::{
    Channel, ChatEvent, Keys, MessagesByOptions, Report, ReportTarget, Role, SendOptions, Space,
    SpaceChat, TimeoutOptions, TIMEOUT_FOREVER,
};

mod common;
use common::*;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn err(r: Result<impl std::fmt::Debug, uplink_core::Error>) -> String {
    r.unwrap_err().to_string()
}

/// A space on a relay here: its owner, an admin, a moderator, a member and a reader.
struct Five {
    o: Tester,
    a: Tester,
    m: Tester,
    w: Tester,
    r: Tester,
    sp: Space,
}

async fn space() -> Five {
    let (url, _) = relay().await;
    let owner = Keys::generate();
    let sp = Space::create("Moderated", Some(&owner));
    let mut o = Tester::new(&url, Some(owner)).await;
    o.open(sp.clone(), None).await;
    let mut all = vec![];
    for _ in 0..4 {
        let mut t = Tester::new(&url, None).await;
        t.open(sp.clone(), None).await;
        all.push(t);
    }
    let [a, m, w, r]: [Tester; 4] = all.try_into().ok().unwrap();
    o.chat().grant_admin(&a.keys.id()).unwrap();
    o.chat().set_role(&m.keys.id(), Role::MODERATOR).unwrap();
    let mid = m.keys.id();
    let chats = [
        a.chat().clone(),
        m.chat().clone(),
        w.chat().clone(),
        r.chat().clone(),
    ];
    eventually(|| {
        chats
            .iter()
            .all(|c| c.roster().role_of(&mid).id == Role::MODERATOR)
    })
    .await;
    Five { o, a, m, w, r, sp }
}

#[tokio::test]
async fn who_may_every_mutator_refuses_exactly_where_its_may_says_no() {
    let f = space().await;
    let (o, a, m, w) = (f.o.chat(), f.a.chat(), f.m.chat(), f.w.chat());
    let (mid, aid, wid, oid) = (f.m.keys.id(), f.a.keys.id(), f.w.keys.id(), f.o.keys.id());
    let post = w.send("a post").await.unwrap();
    let mine = m.send("the moderator's").await.unwrap();
    let (m2, w2) = (m.clone(), w.clone());
    eventually(|| m2.messages().len() == 2 && w2.messages().len() == 2).await;
    // A new space's moderators may ban.
    assert!(m
        .roster()
        .role_of(&mid)
        .perms
        .contains(&uplink_core::Perm::Ban));
    assert_eq!(m.role_of(&mid).id, Role::MODERATOR);
    assert_eq!(
        [
            m.may_delete(&post.id),
            m.may_hide(&post.id),
            m.may_delete(&mine.id),
            m.may_hide(&mine.id)
        ],
        [true, true, true, false]
    );
    assert_eq!(
        [
            w.may_delete(&mine.id),
            w.may_hide(&post.id),
            w.may_delete(&post.id)
        ],
        [false, false, true]
    );
    assert_eq!(
        [m.may_timeout(&wid), m.may_ban(&wid), m.may_remove(&wid)],
        [true, true, true]
    );
    assert_eq!(
        [m.may_timeout(&aid), m.may_ban(&aid), m.may_remove(&aid)],
        [false, false, false]
    );
    assert_eq!(
        [w.may_timeout(&mid), w.may_ban(&mid), w.may_remove(&mid)],
        [false, false, false]
    );
    assert!(!m.may_set_role(&wid, Role::MODERATOR));
    let roles = |c: &SpaceChat, id: &str| {
        c.assignable_roles(id)
            .into_iter()
            .map(|x| x.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(roles(a, &wid), [Role::MODERATOR, Role::MEMBER]);
    assert_eq!(roles(o, &wid), [Role::ADMIN, Role::MODERATOR, Role::MEMBER]);
    assert!(roles(a, &oid).is_empty());
    assert!(err(w.delete(&mine.id)).contains("can't delete that message"));
    assert!(err(w.hide(&post.id)).contains("can't hide that message"));
    let t = TimeoutOptions {
        until: now() + 60_000,
        ..Default::default()
    };
    assert!(err(w.timeout(&mid, &t)).contains("can't time them out"));
    assert!(err(w.ban(&mid)).contains("can't ban them"));
    assert!(err(w.kick(&mid)).contains("can't remove them"));
    assert!(err(m.set_role(&wid, Role::MODERATOR)).contains("can't give them that role"));
    assert!(err(a.set_role(&oid, Role::MEMBER)).contains("can't give them that role"));
    assert_eq!(err(m.hide("nothing")), "no such message");
}

#[tokio::test]
async fn hide_a_post_waits_with_its_comments_its_writer_sees_it_marked_and_it_comes_back() {
    let f = space().await;
    let (m, w, r) = (f.m.chat().clone(), f.w.chat().clone(), f.r.chat().clone());
    let post = w.send("a post").await.unwrap();
    let (r2, p) = (r.clone(), post.id.clone());
    eventually(|| r2.messages().iter().any(|x| x.id == p)).await;
    let opts = SendOptions {
        thread: Some(post.id.clone()),
        ..Default::default()
    };
    let c = r.send_options("a comment", &opts).await.unwrap();
    let m2 = m.clone();
    eventually(|| m2.messages().len() == 2).await;
    m.hide(&post.id).unwrap();
    let r2 = r.clone();
    eventually(|| r2.held_count() == 1).await;
    assert!(r.messages().is_empty(), "out of sight, its comment with it");
    let held = r.held();
    assert_eq!(held[0].message.id, post.id);
    assert_eq!(held[0].verdict.reasons[0].category, "moderator");
    assert_eq!(m.held_count(), 1, "held for those who review");
    assert!(m.may_approve(&post.id) && !r.may_approve(&post.id));
    let (w2, p) = (w.clone(), post.id.clone());
    let marked = move || {
        w2.messages()
            .iter()
            .find(|x| x.id == p)
            .and_then(|x| x.hidden.clone())
    };
    eventually(|| marked().is_some()).await;
    assert_eq!(
        marked().unwrap().by,
        f.m.keys.id(),
        "its writer still sees it, marked"
    );
    let wev = f.w.events.clone();
    assert!(wev
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, ChatEvent::Hidden { on: true, .. })));

    m.unhide(&post.id).unwrap();
    let r2 = r.clone();
    eventually(|| r2.messages().len() == 2).await;
    let ids: Vec<String> = r.messages().into_iter().map(|x| x.id).collect();
    assert_eq!(
        ids,
        [post.id.clone(), c.id.clone()],
        "shown again, its comment with it"
    );
    eventually(|| marked().is_none()).await;

    // Approving a hidden message shows it again.
    m.hide(&post.id).unwrap();
    let r2 = r.clone();
    eventually(|| r2.held_count() == 1).await;
    m.approve(&post.id).unwrap();
    eventually(|| r2.held_count() == 0 && r2.messages().iter().any(|x| x.id == post.id)).await;
    // And rejecting one takes it away.
    m.hide(&post.id).unwrap();
    eventually(|| m.held_count() == 1).await;
    m.reject(&post.id).unwrap();
    eventually(|| r2.held_count() == 0 && !r2.messages().iter().any(|x| x.id == post.id)).await;
    assert_eq!(err(m.reject(&post.id)), "no such held message");
}

#[tokio::test]
async fn timeout_what_a_timed_out_member_writes_is_dropped_they_are_refused_and_ended_early_nothing_comes_back(
) {
    let f = space().await;
    let (m, w, r) = (f.m.chat().clone(), f.w.chat().clone(), f.r.chat().clone());
    let wid = f.w.keys.id();
    let post = w.send("before").await.unwrap();
    let r2 = r.clone();
    eventually(|| r2.messages().len() == 1).await;
    let o = TimeoutOptions {
        until: now() + 60_000,
        reason: Some("cool off".into()),
        ..Default::default()
    };
    m.timeout(&wid, &o).unwrap();
    let rev = f.r.events.clone();
    let told = move || {
        rev.lock().unwrap().iter().find_map(|e| match e {
            ChatEvent::Timeout { member, until, .. } => Some((member.clone(), *until)),
            _ => None,
        })
    };
    eventually(|| told().is_some()).await;
    let (member, until) = told().unwrap();
    assert_eq!(member, wid);
    assert!(until.unwrap() > now());
    let w2 = w.clone();
    let wid2 = wid.clone();
    eventually(|| w2.timed_out(&wid2, None).is_some()).await;
    let t = w.timed_out(&wid, None).unwrap();
    assert_eq!(t.by, f.m.keys.id());
    assert_eq!(t.reason.as_deref(), Some("cool off"));
    let e = err(w.send("during").await);
    assert!(
        e.starts_with("not allowed: you are timed out until 20") && e.ends_with("Z"),
        "{e}"
    );
    assert!(err(w.react(&post.id, "👍")).contains("you are timed out"));
    assert!(err(w.edit(&post.id, "changed")).contains("you are timed out"));
    m.end_timeout(&wid, None).unwrap();
    eventually(|| w2.timed_out(&wid2, None).is_none()).await;
    w.send("after").await.unwrap();
    let r2 = r.clone();
    eventually(|| r2.messages().len() == 2).await;
    let texts: Vec<String> = r.messages().into_iter().map(|x| x.text).collect();
    assert_eq!(texts, ["before", "after"]);
    m.timeout(
        &wid,
        &TimeoutOptions {
            until: TIMEOUT_FOREVER,
            ..Default::default()
        },
    )
    .unwrap();
    eventually(|| w2.timed_out(&wid2, None).is_some()).await;
    assert!(err(w.send("again").await).ends_with("until it is lifted"));
    let past = TimeoutOptions {
        until: now() - 1,
        ..Default::default()
    };
    assert_eq!(
        err(m.timeout(&wid, &past)),
        "not a timeout: it ends after it starts"
    );
    let nope = TimeoutOptions {
        until: now() + 1000,
        channel: Some("nope".into()),
        ..Default::default()
    };
    assert_eq!(err(m.timeout(&wid, &nope)), "no such channel");
}

#[tokio::test]
async fn timeout_in_a_group_everywhere_or_in_one_channel() {
    let (url, _) = relay().await;
    let owner = Keys::generate();
    let sp = Space::create("Group", Some(&owner));
    let mut ot = Tester::new(&url, Some(owner.clone())).await;
    ot.open(sp.clone(), None).await;
    let o = ot.chat().clone();
    o.set_channels(&[
        Channel::new("general", "General"),
        Channel::new("side", "Side"),
    ])
    .unwrap();
    let mut wt = Tester::new(&url, None).await;
    wt.open(sp.clone(), None).await;
    let (wg, wk) = (wt.chat().clone(), wt.keys.id());
    let wg2 = wg.clone();
    eventually(|| wg2.channels().len() == 2).await;
    let og = o.open_channel("general").await.unwrap();
    let os = o.open_channel("side").await.unwrap();
    let wgen = wg.open_channel("general").await.unwrap();
    let wside = wg.open_channel("side").await.unwrap();
    settle().await;
    let only = TimeoutOptions {
        until: now() + 60_000,
        channel: Some("general".into()),
        ..Default::default()
    };
    og.timeout(&wk, &only).unwrap();
    let (wgen2, wk2) = (wgen.clone(), wk.clone());
    eventually(|| wgen2.timed_out(&wk2, None).is_some()).await;
    assert!(err(wgen.send("in general").await).contains("timed out"));
    wside.send("in side").await.unwrap();
    wg.send("in the group room").await.unwrap();
    let os2 = os.clone();
    eventually(|| os2.messages().len() == 1).await;
    assert_eq!(os.messages()[0].text, "in side");
    assert_eq!(
        og.timed_out(&wk, None).unwrap().by,
        owner.id(),
        "a channel's own by default"
    );
    assert!(os.timed_out(&wk, None).is_none());
    o.timeout(
        &wk,
        &TimeoutOptions {
            until: now() + 60_000,
            ..Default::default()
        },
    )
    .unwrap();
    let (wside2, wk2) = (wside.clone(), wk.clone());
    eventually(|| wside2.timed_out(&wk2, None).is_some()).await;
    assert!(err(wside.send("again").await).contains("timed out"));
    assert!(err(wg.send("again").await).contains("timed out"));
    let o2 = o.clone();
    eventually(|| o2.messages().len() == 1).await;
    let across = MessagesByOptions {
        across_channels: true,
        ..Default::default()
    };
    let back: Vec<String> = og
        .messages_by(&wk, &across)
        .into_iter()
        .map(|x| x.text)
        .collect();
    // Written before the group's timeout began, so still shown: newest first, across channels.
    assert_eq!(back, ["in the group room", "in side"]);
    assert_eq!(os.messages_by(&wk, &MessagesByOptions::default()).len(), 1);
}

#[tokio::test]
async fn ban_an_admin_writes_it_in_the_roster_a_moderator_sends_a_ban_packet_and_kick_lets_them_back(
) {
    let f = space().await;
    let (a, m, r) = (f.a.chat().clone(), f.m.chat().clone(), f.r.chat().clone());
    let wid = f.w.keys.id();
    let res = m.ban_member(&wid, Some("spam")).unwrap();
    assert_eq!(res.removed_from_list, None);
    let r2 = r.clone();
    eventually(|| r2.banned() == [wid.clone()]).await;
    assert!(
        r.roster().banned.is_empty(),
        "not in the roster: a moderator signs none"
    );
    let wt = f.w.events.clone();
    eventually(|| {
        wt.lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ChatEvent::Removed { banned: true }))
    })
    .await;
    assert!(f
        .r
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, ChatEvent::Banned { on: true, .. })));
    // Lifted by another who may ban.
    a.unban(&wid).unwrap();
    eventually(|| r2.banned().is_empty()).await;
    assert_eq!(a.ban_member(&wid, None).unwrap().removed_from_list, None);
    eventually(|| r2.roster().banned.contains(&wid)).await;
    let m2 = m.clone();
    eventually(|| m2.roster().banned.contains(&wid)).await;
    assert!(err(m.unban(&wid)).contains("can't lift that ban"));
    a.unban(&wid).unwrap();
    eventually(|| m2.banned().is_empty()).await;
    assert!(!m.kick(&wid).unwrap().removed_from_list);
}

#[tokio::test]
async fn members_only_an_admin_outside_the_lists_admins_bans_and_may_not_kick() {
    let (url, _) = relay().await;
    let owner = Keys::generate();
    let sp = Space::create_members_only("Members", &owner);
    let mut ot = Tester::new(&url, Some(owner)).await;
    ot.open(sp.clone(), None).await;
    let mut host = Tester::new(&url, None).await;
    let bad = Tester::new(&url, None).await;
    ot.chat()
        .add_members(&[host.keys.public_hex(), bad.keys.public_hex()])
        .unwrap();
    host.open_invite().await;
    let hc = host.chat().clone();
    let hc2 = hc.clone();
    eventually(|| hc2.members().is_some_and(|m| m.len() == 2)).await;
    ot.chat().grant_admin(&host.keys.id()).unwrap();
    let hid = host.keys.id();
    eventually(|| hc2.roster().can_manage(&hid)).await;
    let bid = bad.keys.id();
    assert!(!hc.may_remove(&bid), "not one of the list's admins");
    assert_eq!(
        err(hc.kick(&bid)),
        "not allowed: only the owner and the list's admins remove members"
    );
    assert_eq!(
        hc.ban_member(&bid, None).unwrap().removed_from_list,
        Some(false)
    );
    let oc = ot.chat().clone();
    eventually(|| oc.banned() == [bid.clone()]).await;
    // The owner, who may change the list, takes them off it with a ban.
    assert_eq!(
        oc.ban_member(&bid, None).unwrap().removed_from_list,
        Some(true)
    );
    assert!(!oc.members().unwrap().iter().any(|x| x.id == bid));
}

#[tokio::test]
async fn reports_are_sealed_to_the_keys_reports_go_to_opened_by_them_alone_with_evidence_that_checks_out(
) {
    let f = space().await;
    let (o, a, m, w, r) = (f.o.chat(), f.a.chat(), f.m.chat(), f.w.chat(), f.r.chat());
    let post = w.send("a too good offer, write to me").await.unwrap();
    let r2 = r.clone();
    eventually(|| r2.messages().len() == 1).await;
    assert_eq!(
        r.report_keys(),
        vec![f.sp.owner.clone()],
        "the owner's by default"
    );
    let heard: Arc<Mutex<Vec<Report>>> = Arc::default();
    let h2 = heard.clone();
    let task = SpaceChat::on_report(&f.o.hub, move |x| h2.lock().unwrap().push(x));
    let target = ReportTarget::Message(post.id.clone());
    r.report(&target, "scam", Some("asks for keys")).unwrap();
    r.report(&target, "scam", None).unwrap();
    r.report(&ReportTarget::Member(f.w.keys.id()), "spam", None)
        .unwrap();
    let o2 = o.clone();
    eventually(|| o2.reports().len() == 2).await;
    settle().await;
    assert_eq!(o.reports().len(), 2, "one for each reporter and target");
    assert_eq!(heard.lock().unwrap().len(), 2);
    let rep = o
        .reports()
        .into_iter()
        .find(|x| x.target == target)
        .unwrap();
    assert_eq!(
        (rep.from.as_str(), rep.reason.as_str(), rep.note.as_deref()),
        (f.r.keys.id().as_str(), "scam", Some("asks for keys"))
    );
    let ev =
        SpaceChat::verify_evidence(rep.evidence.as_deref().unwrap(), &f.sp.chat_room()).unwrap();
    assert_eq!(
        (ev.from, ev.id, ev.text),
        (f.w.keys.id(), post.id.clone(), post.text.clone())
    );
    assert!(f
        .o
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, ChatEvent::Report(_))));
    task.abort();
    // An admin says they go to the moderator instead; the owner hears no more.
    a.set_report_keys(&[f.m.keys.public_hex()]).unwrap();
    let w2 = w.clone();
    let mk = f.m.keys.public_hex();
    eventually(|| w2.report_keys() == [mk.clone()]).await;
    assert!(err(m.set_report_keys(&[])).contains("only the owner and admins"));
    w.report(&ReportTarget::Member(f.r.keys.id()), "abuse", None)
        .unwrap();
    let m2 = m.clone();
    eventually(|| m2.reports().len() == 1).await;
    assert_eq!(o.reports().len(), 2);
    assert_eq!(
        err(w.report(&ReportTarget::Message("nothing".into()), "spam", None)),
        "no such message"
    );
    assert!(
        err(w.report(&ReportTarget::Member(f.r.keys.id()), "rude", None))
            .starts_with("not a reason: one of spam, abuse")
    );
    for i in 0..9 {
        w.report(
            &ReportTarget::Member(i.to_string().repeat(32)),
            "spam",
            None,
        )
        .unwrap();
    }
    assert_eq!(
        err(w.report(&ReportTarget::Member(f.r.keys.id()), "spam", None)),
        "too many reports"
    );
}
