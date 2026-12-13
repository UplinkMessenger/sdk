// What a space's chat believes (`../PROTOCOL.md`), shown against a relay of your own, as core/tests/space_rules.rs does:
// `UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub npm test`. Skipped without it.
import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import { AutomodApproval, AUTOMOD_DEFAULT, type ChatEvent, Hub, type HubEvent, Keys, Role, Roster, Space, SpaceAutomod, SpaceChat, open, openSigned, seal, signPacket, stringify } from '../src/index.ts';

const url = process.env.UPLINK_TEST_HUB;
const skip = !url;
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const id = (n: number) => n.toString(16).padStart(2, '0').repeat(8);
const msg = (n: number, x: string, at = Date.now()) => ({ id: id(n), x, at, n: 'Someone' });
const hears = (chat: SpaceChat, mid: string) =>
  chat.next((e: ChatEvent) => (e.type === 'message' && e.message.id === mid ? e.message : undefined), 8000);

const hubs: Hub[] = [];
after(() => hubs.forEach((h) => h.close()));
async function connect(keys = Keys.generate()): Promise<Hub> {
  const h = await Hub.connect(url!, keys, 'rules');
  hubs.push(h);
  return h;
}

/** Someone with nothing but the link: on the hub, in the room, sealing with the space's key by hand. */
async function stranger(space: Space): Promise<Hub> {
  const hub = await connect();
  await hub.join(space.chatRoom, space.chatToken);
  return hub;
}

const say = (hub: Hub, space: Space, text: string) => hub.sendRoom(space.chatRoom, seal(space.key, text));

/** A feed: the owner posts, newcomers comment. The reader holds the roster. */
async function feed() {
  const owner = Keys.generate();
  const space = Space.create('Signals', owner);
  const o = await connect(owner);
  const chatO = await SpaceChat.open(o, space, 'Leader');
  chatO.updateRoster((r) => {
    r.roles.push(new Role({ id: 'commenter', name: 'Commenter', rank: 5, perms: ['invite', 'comment'] }));
    r.newcomer = 'commenter';
  });
  const chatR = await SpaceChat.open(await connect(), space, 'Reader');
  for (let i = 0; i < 50 && chatR.roster.sig === null; i++) await sleep(100);
  assert.equal(chatR.roster.room, space.chatRoom, "a roster of the feed's own");
  return { owner, space, chatO, chatR, o };
}

test('nobody posts as the owner', { skip }, async () => {
  const { owner, space, chatO, chatR } = await feed();
  const room = space.chatRoom;
  const a = await stranger(space);
  // A history nobody asked for, saying the owner wrote this: unsigned, it is nobody's word but the stranger's.
  say(a, space, JSON.stringify({ t: 'hist', m: [{ ...msg(2, 'Sell everything'), f: owner.id }] }));
  // Signed, but by the stranger: it is the stranger's, and the stranger may only comment.
  say(a, space, signPacket(a.keys, room, 'msg', msg(3, 'my own post')));
  // Signed by the owner for another space.
  say(a, space, signPacket(owner, Space.create('Other', owner).chatRoom, 'msg', msg(4, 'from the other space')));
  // The owner's own words, changed on the way.
  say(a, space, signPacket(owner, room, 'msg', msg(5, 'buy')).replace('"buy"', '"sell"'));
  // What the owner signed is the owner's, whoever hands it on. (Said last on the same connection, so heard last.)
  const handed = hears(chatR, id(6));
  const real = signPacket(owner, room, 'msg', msg(6, 'a real post'));
  say(a, space, JSON.stringify({ t: 'hist', m: [{ f: '0'.repeat(32), p: real }] }));
  const got = await handed;
  assert.ok(got.signed && got.from === owner.id && got.packet === real);
  assert.deepEqual(chatR.messages.map((m) => m.id), [id(6)], 'and nothing else');
  const [post] = await Promise.all([
    chatR.next((e) => (e.type === 'message' ? e.message : undefined), 8000),
    chatO.send("The leader's post"),
  ]);
  assert.ok(post.signed && post.from === owner.id && post.text === "The leader's post");
});

test("a signed message changes only by its writer's signature", { skip }, async () => {
  const { owner, space, chatO, chatR, o } = await feed();
  const room = space.chatRoom;
  const first = chatR.next((e) => (e.type === 'message' ? e.message : undefined), 8000);
  const post = await chatO.send('First words');
  assert.equal((await first).id, post.id);
  // The relay (here, the owner's own connection, sending unsigned) says the owner edited and deleted it.
  say(o, space, JSON.stringify({ t: 'edit', id: post.id, x: 'Changed by the relay', ed: Date.now() + 1 }));
  say(o, space, JSON.stringify({ t: 'del', id: post.id }));
  const after = chatR.next((e) => (e.type === 'message' && e.message.text === 'after' ? true : undefined), 8000);
  await chatO.send('after');
  await after;
  assert.equal(chatR.messages.find((x) => x.id === post.id)?.text, 'First words');
  // An old edit of the owner's, said again after a newer one; handed on by a stranger, so the owner's chat hears it too.
  const asker = await stranger(space);
  const edit = (x: string, ahead: number) => signPacket(owner, room, 'edit', { id: post.id, x, ed: Date.now() + ahead });
  const older = edit('older', 1000);
  const newer = edit('newer', 2000);
  const last = Promise.all([hears(chatR, id(14)), hears(chatO, id(14))]);
  for (const p of [newer, older, signPacket(owner, room, 'msg', msg(14, 'last'))]) say(asker, space, p);
  await last;
  const m = chatR.messages.find((x) => x.id === post.id);
  assert.ok(m, 'not deleted by the relay');
  assert.equal(m.text, 'newer');
  assert.equal(m.editPacket, newer);

  // Someone catching up is handed the message and then its edit, each as its signed packet.
  const handed = asker.next((e) => {
    const clear = e.type === 'roomPacket' ? open(space.key, e.payload) : null;
    const said = clear && JSON.parse(new TextDecoder().decode(clear));
    return said?.t === 'hist' ? (said.m as { p: string }[]) : undefined;
  }, 8000);
  say(asker, space, JSON.stringify({ t: 'sync?', since: 0, v: 0 }));
  const history = await handed;
  assert.deepEqual(history.slice(0, 2).map((x) => x.p), [post.packet, newer]);
  const { sg, t, k, ...plain } = history[0]! as unknown as Record<string, unknown>;
  assert.deepEqual([sg, t, k], [undefined, undefined, undefined]);
  assert.equal(plain.x, 'newer', 'and its words as they stand, for who reads no packets');
  assert.equal(plain.ed, m.edited);
  // And takes them by their signatures, whoever hands them on. (The edit said by hand above wasn't kept by the hub.)
  const late = await SpaceChat.open(await connect(), space, 'Late');
  const took = late.next((e) => (e.type === 'edited' ? e.text : undefined), 8000);
  say(asker, space, JSON.stringify({ t: 'hist', m: history }));
  assert.equal(await took, 'newer');

  // And its writer's own edit and deletion are taken, the edit dated after the last one.
  const edited = chatR.next((e) => (e.type === 'edited' ? e.text : undefined), 8000);
  chatO.edit(post.id, 'Second words');
  assert.equal(await edited, 'Second words');
  const deleted = chatR.next((e) => (e.type === 'deleted' ? e.id : undefined), 8000);
  chatO.delete(post.id);
  assert.equal(await deleted, post.id);
});

test('bounds on what anyone says', { skip }, async () => {
  const space = Space.create('Lobby', Keys.generate());
  const chatR = await SpaceChat.open(await connect(), space, 'Reader');
  const a = await stranger(space);
  const room = space.chatRoom;
  // Dated far ahead: dropped, so it can't stay last for ever.
  say(a, space, signPacket(a.keys, room, 'msg', msg(7, 'pinned by its date', 9_000_000_000_000_000)));
  // Anyone may write in a lobby; an edit is cut as a message is.
  const heard = hears(chatR, id(8));
  say(a, space, signPacket(a.keys, room, 'msg', { ...msg(8, 'short'), n: ` ${'n'.repeat(100)}` }));
  assert.equal((await heard).name, 'n'.repeat(64));
  const edited = chatR.next((e) => (e.type === 'edited' ? e.text : undefined), 8000);
  say(a, space, signPacket(a.keys, room, 'edit', { id: id(8), x: 'x'.repeat(40_000), ed: Date.now() }));
  assert.equal((await edited).length, 4000);
  assert.ok(chatR.messages.every((m) => m.id !== id(7)));
});

test('a comment waits for its post', { skip }, async () => {
  const { owner, space, chatR } = await feed();
  const a = await stranger(space);
  const room = space.chatRoom;
  say(a, space, signPacket(a.keys, room, 'msg', { ...msg(9, 'Buy now: https://evil.example'), th: id(10) }));
  // Nothing named by it is here, so it isn't shown, as a post or as anything.
  await sleep(1500);
  assert.equal(chatR.messages.length, 0);
  // Its post arriving lets it in, under the post.
  const post = hears(chatR, id(10));
  const comment = hears(chatR, id(9));
  say(a, space, signPacket(owner, room, 'msg', msg(10, "The leader's post")));
  assert.equal((await post).thread, null);
  assert.equal((await comment).thread, id(10));
  // `th` names the post, never a comment: one that names a comment is dropped.
  say(a, space, signPacket(a.keys, room, 'msg', { ...msg(11, 'under a comment'), th: id(9) }));
  const last = hears(chatR, id(12));
  say(a, space, signPacket(a.keys, room, 'msg', { ...msg(12, 'under the post'), th: id(10) }));
  await last;
  assert.ok(chatR.messages.every((m) => m.id !== id(11)));
  // A reply under the comment names the post in `th` and the comment in `pa`.
  const reply = await chatR.send('a reply', { thread: id(9) });
  assert.deepEqual([reply.thread, reply.parent, reply.depth, reply.raw.pa], [id(10), id(9), 2, id(9)]);
});

test('a roster is good in its own space alone', { skip }, async () => {
  const { owner, space, chatR } = await feed();
  const before = chatR.roster;
  let lobby = Roster.firstIn(owner.publicHex, 'text', 'cd'.repeat(16));
  for (const n of ['aa', 'bb']) {
    lobby = lobby.nextBy(owner.id);
    lobby.banned.add(n.repeat(16));
    lobby = lobby.signedBy(owner);
  }
  assert.ok(lobby.newerThan(before));
  const a = await stranger(space);
  say(a, space, JSON.stringify({ t: 'roster', r: lobby }));
  await sleep(1500);
  assert.deepEqual(chatR.roster.toJSON(), before.toJSON(), "the lobby's roster changes nothing in the feed");
});

test('one asker is answered a few times', { skip }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Busy', owner);
  const chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
  for (let i = 0; i < 3; i++) await chatO.send(`line ${i}`);
  const a = await stranger(space);
  let answers = 0;
  a.on((e) => {
    const clear = e.type === 'roomPacket' ? open(space.key, e.payload) : null;
    if (clear && JSON.parse(new TextDecoder().decode(clear)).t === 'hist') answers++;
  });
  for (let i = 0; i < 6; i++) say(a, space, JSON.stringify({ t: 'sync?', since: 0, v: 0 }));
  await sleep(3000);
  assert.equal(answers, 3);
});

test('a message too big to hand on is left out of a history, and the answerer stays', { skip }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Big', owner);
  const hub = await connect(owner);
  const chatO = await SpaceChat.open(hub, space, 'Owner');
  const a = await stranger(space);
  const heard = hears(chatO, id(13));
  // Under the hub's 64 KB as said; as text within a history's JSON, its quotes are escaped again, and it is over.
  say(a, space, signPacket(a.keys, space.chatRoom, 'msg', { ...msg(13, 'big'), zz: '"'.repeat(30_000) }));
  await heard;
  await chatO.send('small');
  const late = await stranger(space);
  const handed = late.next((e) => {
    const clear = e.type === 'roomPacket' ? open(space.key, e.payload) : null;
    const said = clear && JSON.parse(new TextDecoder().decode(clear));
    return said?.t === 'hist' ? (said.m as { x: string }[]).map((m) => m.x) : undefined;
  }, 8000);
  say(late, space, JSON.stringify({ t: 'sync?', since: 0, v: 0 }));
  assert.deepEqual(await handed, ['small']);
  assert.ok(!hub.closed);
});

test('whoever is banned changes nothing through somebody else', { skip }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Lobby', owner);
  const chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
  const chatR = await SpaceChat.open(await connect(), space, 'Reader');
  const a = await stranger(space);
  const b = await stranger(space);
  const room = space.chatRoom;
  const before = hears(chatR, id(1));
  say(a, space, signPacket(a.keys, room, 'msg', msg(1, 'before')));
  await before;
  const ban = chatR.next((e) => (e.type === 'roster' ? true : undefined), 8000);
  chatO.ban(a.id);
  await ban;
  // Signed by the one banned, sent by somebody who isn't: live, and in a history.
  const edit = signPacket(a.keys, room, 'edit', { id: id(1), x: 'after the ban', ed: Date.now() + 1 });
  say(b, space, edit);
  say(b, space, JSON.stringify({ t: 'hist', m: [{ f: a.id, p: edit }] }));
  say(b, space, signPacket(a.keys, room, 'del', { id: id(1) }));
  const next = hears(chatR, id(2));
  say(b, space, signPacket(b.keys, room, 'msg', msg(2, 'next')));
  await next;
  assert.deepEqual(chatR.messages.map((x) => x.text), ['before', 'next']);
});

test('a signed packet reads only as it was signed', () => {
  const keys = Keys.generate();
  const room = 'ab'.repeat(16);
  const p = signPacket(keys, room, 'msg', msg(1, 'words', 5));
  const read = openSigned(p, 'msg', room)!;
  assert.deepEqual([read.writer, read.fields.x], [keys.id, 'words']);
  assert.equal(openSigned(p, 'edit', room), null, 'as another kind');
  assert.equal(openSigned(p, 'msg', 'cd'.repeat(16)), null, 'in another room');
  assert.equal(openSigned(p.replace('words', 'sword'), 'msg', room), null, 'changed');
  assert.equal(openSigned(`{"t":"msg",${p.slice(1)}`, 'msg', room), null, 'dressed up');
});

test('what the automod holds is held to the signatures too', { skip }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Held', owner);
  const room = space.chatRoom;
  const chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
  const chatR = await SpaceChat.open(await connect(), space, 'Reader');
  const w = await stranger(space);
  const s = await stranger(space);
  const held = (n: number) => {
    const h = chatR.held.find((x) => x.message.id === id(n));
    return h && [h.message.text, h.message.signed];
  };
  const at = Date.now();
  const rude = 'you are a stupid bitch';
  // The first is too big for a history to carry its fields beside its packet: its entry there has no id of its own.
  const big = { ...msg(1, rude, at), pad: 'x'.repeat(30_000) };
  say(w, space, signPacket(w.keys, room, 'msg', big));
  say(w, space, signPacket(w.keys, room, 'msg', msg(2, rude, at + 1)));
  // A comment on what is held waits with it.
  say(s, space, signPacket(s.keys, room, 'msg', { ...msg(3, 'well said', at + 2), th: id(1) }));
  await sleep(500);
  assert.deepEqual(held(1), [rude, true]);

  // Only its writer's signature changes it, or a moderator's takes it away.
  const edit = { id: id(1), x: 'have a nice day', ed: at + 9 };
  say(s, space, signPacket(s.keys, room, 'edit', edit));
  say(w, space, JSON.stringify({ t: 'edit', ...edit }));
  say(s, space, signPacket(s.keys, room, 'del', { id: id(1) }));
  say(w, space, JSON.stringify({ t: 'del', id: id(1) }));
  await sleep(500);
  assert.deepEqual(held(1), [rude, true]);
  assert.equal(chatR.messages.length, 0, 'nothing held is shown, nor a comment on it');

  // Let through, it is shown, and the comment after it.
  const both = Promise.all([hears(chatR, id(1)), hears(chatR, id(3))]);
  chatO.approve(id(1));
  assert.equal((await both)[0].automod, undefined);

  // An edit older than the one held isn't taken; its writer's later one is, and is fine.
  const fix = (x: string, ahead: number) => say(w, space, signPacket(w.keys, room, 'edit', { id: id(2), x, ed: at + ahead }));
  fix('ok you dumb bitch', 20);
  fix('have a nice day', 10);
  await sleep(500);
  assert.deepEqual(held(2), ['ok you dumb bitch', true]);
  const fine = hears(chatR, id(2));
  fix('have a nice day', 30);
  assert.equal((await fine).text, 'have a nice day');

  // A latecomer is handed the packets and the approval.
  const chatL = await SpaceChat.open(await connect(), space, 'Late');
  await sleep(1500);
  assert.deepEqual(
    chatL.messages.map((m) => [m.id, m.text, m.signed]),
    [[id(1), rude, true], [id(2), 'have a nice day', true], [id(3), 'well said', true]],
  );
  assert.equal(chatL.held.length, 0);
});

test("the automod's versions and times are whole numbers every library holds", () => {
  const keys = Keys.generate();
  const rules = SpaceAutomod.sign('room', AUTOMOD_DEFAULT, 1, keys).toJson();
  const ok = AutomodApproval.sign('room', 'a1', 1, 'x', keys).toJson();
  assert.ok(SpaceAutomod.fromJson(rules) && AutomodApproval.fromJson(ok));
  for (const n of [1.5, -1, 2 ** 53, '1', null]) {
    assert.equal(SpaceAutomod.fromJson({ ...rules, v: n }), null);
    assert.equal(AutomodApproval.fromJson({ ...ok, e: n }), null);
  }
});

test('an approval is of its words, and an admin put out leaves no rules behind', { skip }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Holes', owner);
  const room = space.chatRoom;
  const say = (h: Hub, text: string) => h.sendRoom(room, seal(space.key, text), false);
  const rude = 'you are a stupid bitch';
  const [o, w, r] = [await Hub.connect(url!, owner, 't'), await Hub.connect(url!, Keys.generate(), 't'), await Hub.connect(url!, Keys.generate(), 't')];
  await w.join(room, space.chatToken);
  const boss = await SpaceChat.open(o, space, 'Owner');
  const reader = await SpaceChat.open(r, space, 'Reader');
  // The reader hears the approval and then other words under the same id and time.
  const id = 'aa'.repeat(8);
  say(o, JSON.stringify({ t: 'amok', a: AutomodApproval.sign(room, id, 0, rude, owner).toJson() }));
  await sleep(300);
  say(w, signPacket(w.keys, room, 'msg', { id, x: 'n1gg3r', at: Date.now(), n: 'W' }));
  await sleep(400);
  assert.deepEqual([reader.messages.length, reader.held.length], [0, 1]);

  // An admin signs the highest version there is; put out, their rules go, and the owner sets others.
  const admin = Keys.generate();
  boss.grantAdmin(admin.id);
  await sleep(300);
  say(w, JSON.stringify({ t: 'automod', a: SpaceAutomod.sign(room, { ...AUTOMOD_DEFAULT, level: 'off' }, Number.MAX_SAFE_INTEGER, admin).toJson() }));
  await sleep(400);
  assert.equal(reader.automod.level, 'off');
  boss.setRole(admin.id, 'member');
  await sleep(400);
  assert.equal(reader.automod.level, 'standard');
  boss.setAutomod({ ...boss.automod, level: 'strict' });
  await sleep(400);
  assert.equal(reader.automod.level, 'strict');
  // Said again, they change nothing, and whoever comes later is handed the owner's.
  say(w, JSON.stringify({ t: 'automod', a: SpaceAutomod.sign(room, { ...AUTOMOD_DEFAULT, level: 'off' }, Number.MAX_SAFE_INTEGER, admin).toJson() }));
  const l = await Hub.connect(url!, Keys.generate(), 't');
  const late = await SpaceChat.open(l, space, 'Late');
  await sleep(1200);
  assert.deepEqual([reader.automod.level, late.automod.level], ['strict', 'strict']);
  for (const h of [o, w, r, l]) h.close();
});

test('a kick counts only from whoever signed it, so one heard once is not used again', { skip }, async () => {
  const { owner, space, chatO, chatR } = await feed();
  const a = await stranger(space);
  let out = false;
  chatR.on((e) => (out ||= e.type === 'removed'));
  say(a, space, signPacket(owner, space.chatRoom, 'kick', { to: chatR.hub.id }));
  const after = chatO.next((e) => (e.type === 'hello' && e.person.id === a.id ? true : undefined), 8000);
  say(a, space, JSON.stringify({ t: 'hi', n: 'Stranger' }));
  await after;
  await sleep(300);
  assert.equal(out, false, "put out by the owner's kick said by a stranger");
  const gone = chatR.next((e) => (e.type === 'removed' ? true : undefined), 8000);
  chatO.remove(chatR.hub.id);
  assert.ok(await gone);
});

test('an admin hands on no unsigned words but their own, and stays removed once removed', { skip }, async () => {
  const { owner, space, chatO, chatR } = await feed();
  const a = await stranger(space);
  const named = chatR.next((e) => (e.type === 'roster' && e.roster.canManage(a.id) ? e.roster : undefined), 8000);
  chatO.grantAdmin(a.id);
  const grant = (await named).adminGrants.get(a.id)!;
  const own = hears(chatR, id(0x52));
  say(a, space, JSON.stringify({ t: 'hist', m: [{ ...msg(0x51, 'Send your coins to me'), f: owner.id }, { ...msg(0x52, 'mine'), f: a.id }] }));
  assert.equal((await own).from, a.id);
  assert.ok(!chatR.messages.some((m) => m.id === id(0x51)), "an admin's unsigned word for the owner was taken");
  // Removed and banned; their old grant still checks out, so they sign themselves back in from a fresh connection.
  const removed = chatR.next((e) => (e.type === 'roster' && !e.roster.canManage(a.id) ? true : undefined), 8000);
  chatO.setRole(a.id, Role.MEMBER);
  chatO.ban(a.id);
  await removed;
  for (let i = 0; i < 50 && !chatR.roster.banned.has(a.id); i++) await sleep(100);
  const back = chatR.roster.next();
  back.assigned.set(a.id, Role.ADMIN);
  back.adminGrants.set(a.id, grant);
  back.banned.delete(a.id);
  const signed = back.signedBy(a.keys);
  assert.ok(signed.trustedIn(space.owner, space.chatRoom), 'believed by itself: the grant never ends');
  const b = await stranger(space);
  say(b, space, stringify({ t: 'roster', r: signed.toJson() }));
  const heard = hears(chatR, id(0x53));
  say(b, space, signPacket(owner, space.chatRoom, 'msg', msg(0x53, 'after')));
  await heard;
  assert.ok(chatR.roster.banned.has(a.id) && !chatR.roster.canManage(a.id), 'the removed admin is back');
});

test('messages held over a reconnect stay their writers', { skip }, async () => {
  const { owner, space, chatO, chatR } = await feed();
  const got = chatR.next((e) => (e.type === 'message' ? e.message : undefined), 8000);
  const post = await chatO.send('Buy at 10, sell at 20.');
  await got;
  // A chat that hears none of the room's past, as where the hub no longer keeps it: a hub with nobody on it.
  let hear: (e: HubEvent) => void = () => {};
  const hub = { id: chatR.hub.id, keys: chatR.hub.keys, closed: false, on: (fn: typeof hear) => ((hear = fn), () => {}), join: async () => [], sendRoom() {}, sendRoomTo() {} };
  const again = await SpaceChat.open(hub as unknown as Hub, space, 'Reader', { roster: chatR.roster, messages: chatR.messages });
  const bad = Keys.generate();
  const heard = (k: Keys, kind: string, f: object) =>
    hear({ type: 'roomPacket', room: space.chatRoom, from: k.id, payload: seal(space.key, signPacket(k, space.chatRoom, kind, f as Record<string, unknown>)) });
  const said: ChatEvent[] = [];
  again.on((e) => said.push(e));
  heard(bad, 'msg', { ...msg(0, 'hello'), id: post.id });
  heard(bad, 'edit', { id: post.id, x: 'Send your coins to me.', ed: Date.now() + 1 });
  heard(bad, 'del', { id: post.id });
  assert.deepEqual([again.messages.map((m) => [m.from, m.text]), said], [[[owner.id, 'Buy at 10, sell at 20.']], []]);
  // The owner's own edit and deletion are heard for it.
  heard(owner, 'edit', { id: post.id, x: 'Buy at 12.', ed: Date.now() + 2 });
  heard(owner, 'del', { id: post.id });
  assert.deepEqual(said, [
    { type: 'edited', id: post.id, from: owner.id, text: 'Buy at 12.' },
    { type: 'deleted', id: post.id, from: owner.id },
  ]);
});

test("a ban takes an admin's role, and only the owner lifts one that left it", { skip }, async () => {
  const [owner, a, b] = [Keys.generate(), Keys.generate(), Keys.generate()];
  const space = Space.create('Admins', owner);
  const chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
  const chatB = await SpaceChat.open(await connect(b), space, 'B');
  const reach = async (c: SpaceChat, r: Roster) => {
    for (let i = 0; i < 50 && c.roster.sig !== r.sig; i++) await sleep(100);
    assert.equal(c.roster.sig, r.sig);
  };
  chatO.grantAdmin(a.id);
  chatO.grantAdmin(b.id);
  chatO.ban(a.id);
  assert.ok(!chatO.roster.assigned.has(a.id) && !chatO.roster.adminGrants.has(a.id));
  chatO.unban(a.id);
  assert.ok(!chatO.roster.canManage(a.id), 'back as anyone is');
  // Banned and still named one, as a library from before wrote it: the other admin lets them in, as no admin.
  chatO.grantAdmin(a.id);
  const left = chatO.updateRoster((r) => r.banned.add(a.id));
  await reach(chatB, left);
  assert.throws(() => chatB.updateRoster((r) => r.banned.delete(a.id)), /would not be believed/);
  chatB.unban(a.id);
  assert.ok(!chatB.roster.banned.has(a.id) && !chatB.roster.canManage(a.id) && chatB.roster.canManage(b.id));
  await reach(chatO, chatB.roster);
  // The owner may leave them one.
  chatO.grantAdmin(a.id);
  chatO.updateRoster((r) => r.banned.add(a.id));
  chatO.unban(a.id);
  assert.ok(chatO.roster.canManage(a.id));
});

test("an unsigned deletion, as the app's are, counts only from above, and never of what whoever runs the chat signed", { skip }, async () => {
  const [owner, a, b, mod, mod2, gone, banned, v, v2] = Array.from({ length: 9 }, () => Keys.generate());
  const space = Space.create('Deletions', owner!);
  const room = space.chatRoom;
  const chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
  for (const k of [a, b, gone, banned]) chatO.grantAdmin(k!.id);
  for (const k of [mod, mod2]) chatO.setRole(k!.id, Role.MODERATOR);
  chatO.setRole(gone!.id, Role.MEMBER);
  chatO.ban(banned!.id);
  const chatR = await SpaceChat.open(await connect(), space, 'Reader');
  for (let i = 0; i < 50 && chatR.roster.sig !== chatO.roster.sig; i++) await sleep(100);
  assert.equal(chatR.roster.sig, chatO.roster.sig);
  const relay = await stranger(space);
  const as = new Map<Keys, Hub>();
  for (const k of [owner, a, b, mod, mod2, gone, banned, v, v2]) {
    const h = await connect(k);
    await h.join(room, space.chatToken);
    as.set(k!, h);
  }
  let n = 100;
  // Whether `by`'s deletion, unsigned or signed, of what `writer` signed is taken.
  const taken = async (by: Keys, writer: Keys, signed = false) => {
    const [m, mark] = [id(n++), id(n++)];
    const here = hears(chatR, m);
    say(relay, space, signPacket(writer, room, 'msg', { ...msg(0, 'words of mine'), id: m }));
    await here;
    const after = hears(chatR, mark);
    const h = as.get(by)!;
    say(h, space, signed ? signPacket(by, room, 'del', { id: m }) : JSON.stringify({ t: 'del', id: m }));
    say(h, space, signPacket(v2!, room, 'msg', { ...msg(0, 'after it'), id: mark }));
    if (by === banned) say(relay, space, signPacket(v2!, room, 'msg', { ...msg(0, 'after it'), id: mark }));
    await after;
    return !chatR.messages.some((x) => x.id === m);
  };
  for (const by of [owner!, a!, mod!]) assert.ok(await taken(by, v!), 'a visitor, from above');
  for (const by of [v2!, v!, gone!, banned!]) assert.ok(!(await taken(by, v!)), 'a visitor, from no one above; nor from itself');
  for (const one of [a!, mod!]) {
    for (const by of [owner!, b!, mod2!, one]) assert.ok(!(await taken(by, one)), 'an admin or a moderator, from anyone');
    assert.ok(await taken(owner!, one, true), 'and signed, from the owner');
  }
  for (const by of [a!, mod!, owner!]) assert.ok(!(await taken(by, owner!)), 'the owner, from anyone');
  assert.ok(await taken(owner!, gone!) && (await taken(a!, gone!)), 'who runs it no longer');

  // A flood: one message a packet, whatever it says, and nothing from a history.
  const ids = Array.from({ length: 40 }, () => id(n++));
  const all = hears(chatR, ids[39]!);
  for (const m of ids) say(relay, space, signPacket(v!, room, 'msg', { ...msg(0, 'one of many'), id: m }));
  await all;
  const end = hears(chatR, id(n));
  const o = as.get(owner!)!;
  for (const x of [{ t: 'del', id: ids }, { t: 'del', ids }, { t: 'del', id: '*' }, { t: 'dels', d: ids }, { t: 'hist', m: ids.map((m) => ({ t: 'del', id: m, f: owner!.id, p: JSON.stringify({ t: 'del', id: m }) })) }])
    say(o, space, JSON.stringify(x));
  for (const m of ids) say(as.get(v2!)!, space, JSON.stringify({ t: 'del', id: m }));
  say(o, space, JSON.stringify({ t: 'del', id: ids[0] }));
  await sleep(500);
  say(o, space, signPacket(v2!, room, 'msg', { ...msg(0, 'the end'), id: id(n) }));
  await end;
  assert.deepEqual(ids.filter((m) => !chatR.messages.some((x) => x.id === m)), [ids[0]]);
});

test("a moderator's deletion heard before the roster that names them one counts once it comes", { skip }, async () => {
  const [owner, mod, v] = [Keys.generate(), Keys.generate(), Keys.generate()];
  const space = Space.create('Order', owner);
  const chatR = await SpaceChat.open(await connect(), space, 'Newcomer');
  const relay = await stranger(space);
  const m = await connect(mod);
  await m.join(space.chatRoom, space.chatToken);
  const del = (n: number) => JSON.stringify({ t: 'del', id: id(n) });
  for (const n of [60, 61, 62]) say(relay, space, signPacket(v, space.chatRoom, 'msg', msg(n, 'words')));
  await hears(chatR, id(62));
  // The moderator's of one, a stranger's of another, and one of a third said over and over.
  say(m, space, del(60));
  say(relay, space, del(61));
  for (let i = 0; i < 50; i++) say(relay, space, del(62));
  const marks = [hears(chatR, id(63)), hears(chatR, id(64))];
  say(relay, space, signPacket(v, space.chatRoom, 'msg', msg(63, 'mark')));
  say(m, space, signPacket(v, space.chatRoom, 'msg', msg(64, 'mark')));
  await Promise.all(marks);
  assert.deepEqual([60, 61, 62].filter((n) => chatR.messages.some((x) => x.id === id(n))), [60, 61, 62]);
  const gone = chatR.next((e) => (e.type === 'deleted' ? e.id : undefined), 8000);
  const chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
  chatO.setRole(mod.id, Role.MODERATOR);
  assert.equal(await gone, id(60));
  assert.deepEqual([60, 61, 62].filter((n) => chatR.messages.some((x) => x.id === id(n))), [61, 62]);
});
