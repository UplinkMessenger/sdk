// Moderation (PROTOCOL.md): the shared vectors, and the chat's own sending, on relays kept in memory here.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  type ChatEvent, type Report, Hub, type HubEvent, Keys, MembersAdmin, Role, Roster, Space, SpaceChat, TIMEOUT_FOREVER,
  fromHex, mayBanBy, mayDeleteBy, mayHideBy, mayRemoveBy, maySetRoleBy, mayTimeoutBy, openReport, reportOf, seal,
  verifyEvidence,
} from '../src/index.ts';
import { Relay, asHub, settle as settleRelay } from './relay.ts';

const vectors = JSON.parse(readFileSync(new URL('../../vectors/moderation.json', import.meta.url), 'utf8'));

/** A relay in memory: what one says reaches everyone else in the room, a turn later, in order. */
function relay() {
  const ears = new Map<string, (e: HubEvent) => void>();
  const queue: (() => void)[] = [];
  const later = (f: () => void) => {
    queue.push(f);
    if (queue.length === 1) setTimeout(() => { while (queue.length) queue.shift()!(); });
  };
  const speak = (from: string, room: string, payload: Uint8Array) =>
    later(() => { for (const [id, ear] of [...ears]) if (id !== from) ear({ type: 'roomPacket', room, from, payload }); });
  const hub = (keys: Keys) => ({
    id: keys.id, keys, closed: false,
    on: (fn: (e: HubEvent) => void) => (ears.set(keys.id, fn), () => ears.delete(keys.id)),
    join: async () => [],
    leave: () => {},
    sendRoom: (room: string, payload: Uint8Array) => speak(keys.id, room, payload),
    sendRoomTo: (room: string, to: string, payload: Uint8Array) =>
      later(() => ears.get(to)?.({ type: 'roomPacket', room, from: keys.id, payload })),
    sendTo: (to: string, payload: Uint8Array) => later(() => ears.get(to)?.({ type: 'packet', from: keys.id, payload })),
  }) as unknown as Hub;
  return { hub, speak, settle: () => new Promise((r) => setTimeout(r, 5)) };
}

test('the vectors: hides, timeouts, bans and report keys, judged by the roster held at each point', async () => {
  const space = Space.fromLink(vectors.link);
  const { hub, speak, settle } = relay();
  const chat = await SpaceChat.open(hub(Keys.generate()), space, 'Reader');
  let next = 0;
  for (const c of vectors.checks) {
    for (; next <= c.after; next++) speak(vectors.packets[next].from, space.chatRoom, seal(space.key, vectors.packets[next].text));
    await settle();
    const shown = new Set(chat.messages.map((m) => m.id));
    for (const id of c.shown ?? []) assert.ok(shown.has(id), `${id} shown: ${c.about}`);
    for (const id of c.hidden ?? []) assert.ok(!shown.has(id), `${id} not shown: ${c.about}`);
    if (c.held) assert.deepEqual(chat.held.map((h) => h.message.id).sort(), [...c.held].sort(), `held: ${c.about}`);
    if (c.banned) assert.deepEqual(chat.banned, c.banned, `banned: ${c.about}`);
    if (c.reportKeys) assert.deepEqual(chat.reportKeys, c.reportKeys, `report keys: ${c.about}`);
    for (const [id, n] of Object.entries(c.reactions ?? {})) assert.equal(chat.reactions(id).length, n, `reactions on ${id}: ${c.about}`);
  }
});

test('the vectors: who may do what to whom', () => {
  const space = Space.fromLink(vectors.link);
  const r = Roster.fromJson(vectors.mayRoster)!;
  assert.ok(r.trustedIn(space.owner, space.chatRoom));
  const id = (n: string) => vectors.keys[n].id as string;
  for (const row of vectors.may) {
    const [a, t] = [id(row.actor), id(row.target)];
    const at = `${row.actor} → ${row.target}`;
    assert.equal(mayDeleteBy(r, a, t), row.delete, `delete: ${at}`);
    assert.equal(mayHideBy(r, a, t), row.hide, `hide: ${at}`);
    assert.equal(mayTimeoutBy(r, a, t), row.timeout, `timeout: ${at}`);
    assert.equal(mayBanBy(r, a, t), row.ban, `ban: ${at}`);
    assert.equal(mayRemoveBy(r, a, t), row.remove, `remove: ${at}`);
    for (const [role, may] of Object.entries(row.setRole)) assert.equal(maySetRoleBy(r, a, t, role), may, `${role}: ${at}`);
  }
});

test('the vectors: evidence and reports', () => {
  for (const e of vectors.evidence) assert.deepEqual(verifyEvidence(e.text, e.room), e.reads, e.about);
  const owner = Keys.fromHex(vectors.keys.owner.scalar);
  const admin = Keys.fromHex(vectors.keys.admin.scalar);
  const sealed = fromHex(vectors.reports.sealed);
  assert.deepEqual(openReport(owner, vectors.keys.member.id, sealed), vectors.reports.opened);
  assert.equal(openReport(admin, vectors.keys.member.id, sealed), null, 'for its key alone');
  assert.equal(openReport(owner, vectors.keys.other?.id ?? vectors.keys.admin.id, sealed), null, 'from whoever sealed it');
  for (const r of vectors.reports.reads) {
    const read = reportOf(r.json, vectors.keys.member.id, vectors.keys.member.key);
    assert.equal(read !== null, r.reads, r.about);
    if (read) assert.equal(read.reason, r.reason, r.about);
  }
});

/** A space in memory: its owner, an admin, a moderator, a member and a reader. */
async function space() {
  const { hub, settle } = relay();
  const owner = Keys.generate();
  const sp = Space.create('Moderated', owner);
  const o = await SpaceChat.open(hub(owner), sp, 'Owner');
  const a = await SpaceChat.open(hub(Keys.generate()), sp, 'Admin');
  const m = await SpaceChat.open(hub(Keys.generate()), sp, 'Moderator');
  const w = await SpaceChat.open(hub(Keys.generate()), sp, 'Member');
  const r = await SpaceChat.open(hub(Keys.generate()), sp, 'Reader');
  o.grantAdmin(a.hub.id);
  o.setRole(m.hub.id, Role.MODERATOR);
  await settle();
  return { o, a, m, w, r, hub, sp, settle };
}

test('who may: every mutator throws exactly where its may* says no', async () => {
  const { o, a, m, w, settle } = await space();
  const post = await w.send('a post');
  const mine = await m.send("the moderator's");
  await settle();
  // A new space's moderators may ban.
  assert.ok(m.roster.roleOf(m.hub.id).perms.has('ban'));
  assert.equal(m.roleOf(m.hub.id).id, Role.MODERATOR);
  assert.deepEqual([m.mayDelete(post.id), m.mayHide(post.id), m.mayDelete(mine.id), m.mayHide(mine.id)], [true, true, true, false]);
  assert.deepEqual([w.mayDelete(mine.id), w.mayHide(post.id), w.mayDelete(post.id)], [false, false, true]);
  assert.deepEqual([m.mayTimeout(w.hub.id), m.mayBan(w.hub.id), m.mayRemove(w.hub.id)], [true, true, true]);
  assert.deepEqual([m.mayTimeout(a.hub.id), m.mayBan(a.hub.id), m.mayRemove(a.hub.id)], [false, false, false]);
  assert.deepEqual([w.mayTimeout(m.hub.id), w.mayBan(m.hub.id), w.mayRemove(m.hub.id)], [false, false, false]);
  assert.equal(m.maySetRole(w.hub.id, Role.MODERATOR), false);
  assert.deepEqual(a.assignableRoles(w.hub.id).map((x) => x.id), [Role.MODERATOR, Role.MEMBER]);
  assert.deepEqual(o.assignableRoles(w.hub.id).map((x) => x.id), [Role.ADMIN, Role.MODERATOR, Role.MEMBER]);
  assert.deepEqual(a.assignableRoles(o.hub.id), []);
  assert.throws(() => w.delete(mine.id), /can't delete that message/);
  assert.throws(() => w.hide(post.id), /can't hide that message/);
  assert.throws(() => w.timeout(m.hub.id, { until: Date.now() + 60_000 }), /can't time them out/);
  assert.throws(() => w.ban(m.hub.id), /can't ban them/);
  assert.throws(() => w.kick(m.hub.id), /can't remove them/);
  assert.throws(() => m.setRole(w.hub.id, Role.MODERATOR), /can't give them that role/);
  assert.throws(() => a.setRole(o.hub.id, Role.MEMBER), /can't give them that role/);
  assert.throws(() => m.hide('nothing'), /no such message/);
});

test('hide: a moderator hides a post for review, its comments wait, its writer sees it marked, and it is shown again', async () => {
  const { m, w, r, settle } = await space();
  const post = await w.send('a post');
  await settle();
  const c = await r.send('a comment', { thread: post.id });
  await settle();
  const told = w.next((e: ChatEvent) => (e.type === 'hidden' ? e : undefined), 2000);
  m.hide(post.id);
  await settle();
  assert.deepEqual(r.messages.map((x) => x.id), [], 'out of sight, its comment with it');
  assert.deepEqual(r.held.map((h) => [h.message.id, h.verdict.reasons[0]!.category]), [[post.id, 'moderator']]);
  assert.equal(m.heldCount, 1, 'held for those who review');
  assert.equal(m.mayApprove(post.id), true);
  assert.equal(r.mayApprove(post.id), false);
  const ev = await told;
  assert.equal(ev?.on, true);
  assert.deepEqual(w.messages.find((x) => x.id === post.id)?.hidden?.by, m.hub.id, 'its writer still sees it, marked');
  m.unhide(post.id);
  await settle();
  assert.deepEqual(r.messages.map((x) => x.id), [post.id, c.id], 'shown again, its comment with it');
  assert.equal(w.messages.find((x) => x.id === post.id)?.hidden, undefined);
  // Approving a hidden message shows it again.
  m.hide(post.id);
  await settle();
  assert.equal(r.heldCount, 1);
  m.approve(post.id);
  await settle();
  assert.equal(r.heldCount, 0);
  assert.ok(r.messages.some((x) => x.id === post.id));
  // And rejecting one takes it away.
  m.hide(post.id);
  await settle();
  m.reject(post.id);
  await settle();
  assert.ok(!r.messages.some((x) => x.id === post.id) && r.heldCount === 0);
  assert.throws(() => m.reject(post.id), /no such held message/);
});

test('timeout: what a timed-out member writes is dropped everywhere; they are refused; ended early, nothing comes back', async () => {
  const { m, w, r, settle } = await space();
  const post = await w.send('before');
  await settle();
  const told = r.next((e: ChatEvent) => (e.type === 'timeout' ? e : undefined), 2000);
  m.timeout(w.hub.id, { until: Date.now() + 60_000, reason: 'cool off' });
  await settle();
  const ev = await told;
  assert.equal(ev?.member, w.hub.id);
  assert.ok(ev && ev.until! > Date.now());
  assert.equal(w.timedOut(w.hub.id)?.by, m.hub.id);
  await assert.rejects(w.send('during'), /you are timed out until \d{4}-/);
  assert.throws(() => w.react(post.id, '👍'), /you are timed out/);
  assert.throws(() => w.edit(post.id, 'changed'), /you are timed out/);
  m.endTimeout(w.hub.id);
  await settle();
  assert.equal(w.timedOut(w.hub.id), null);
  const after = await w.send('after');
  await settle();
  assert.deepEqual(r.messages.map((x) => x.text), ['before', 'after']);
  assert.equal(after.text, 'after');
  m.timeout(w.hub.id, { until: TIMEOUT_FOREVER });
  await settle();
  await assert.rejects(w.send('again'), /until it is lifted/);
  assert.throws(() => m.timeout(w.hub.id, { until: Date.now() - 1 }), /ends after it starts/);
  assert.throws(() => m.timeout(w.hub.id, { until: Date.now() + 1000, channel: 'nope' }), /no such channel/);
});

test('timeout in a group: everywhere, or in one channel', async () => {
  const rl = new Relay();
  const hub = (k: Keys) => asHub(rl.hub(k));
  const settle = () => settleRelay(40);
  const owner = Keys.generate();
  const sp = Space.create('Group', owner);
  const o = await SpaceChat.open(hub(owner), sp, 'Owner');
  o.setChannels([{ id: 'general', name: 'General', kind: 'chat' }, { id: 'side', name: 'Side', kind: 'chat' }]);
  const wk = Keys.generate();
  const wg = await SpaceChat.open(hub(wk), sp, 'Member');
  await settle();
  const og = await o.openChannel('general');
  const os = await o.openChannel('side');
  const wgen = await wg.openChannel('general');
  const wside = await wg.openChannel('side');
  await settle();
  og.timeout(wk.id, { until: Date.now() + 60_000, channel: 'general' });
  await settle();
  await assert.rejects(wgen.send('in general'), /timed out/);
  await wside.send('in side');
  await wg.send('in the group room');
  await settle();
  assert.deepEqual(os.messages.map((x) => x.text), ['in side']);
  assert.equal(og.timedOut(wk.id)?.by, owner.id, "a channel's own by default");
  assert.equal(os.timedOut(wk.id), null);
  o.timeout(wk.id, { until: Date.now() + 60_000 });
  await settle();
  await assert.rejects(wside.send('again'), /timed out/);
  await assert.rejects(wg.send('again'), /timed out/);
  const back = og.messagesBy(wk.id, { acrossChannels: true });
  assert.deepEqual(back.map((x) => x.text), ['in the group room', 'in side'], 'newest first, across channels');
  assert.equal(os.messagesBy(wk.id).length, 1);
});

test('ban: an admin writes it in the roster, a moderator sends a ban packet; both put them out, and kick lets them back', async () => {
  const { a, m, w, r, settle } = await space();
  const told = w.next((e: ChatEvent) => (e.type === 'removed' ? e : undefined), 2000);
  assert.deepEqual(m.ban(w.hub.id, { reason: 'spam' }), { removedFromList: null });
  await settle();
  assert.deepEqual(r.banned, [w.hub.id]);
  assert.deepEqual(r.roster.banned.size, 0, 'not in the roster: a moderator signs none');
  assert.equal((await told)?.banned, true);
  // Lifted by another who may ban.
  a.unban(w.hub.id);
  await settle();
  assert.deepEqual(r.banned, []);
  assert.deepEqual(a.ban(w.hub.id), { removedFromList: null });
  await settle();
  assert.ok(r.roster.banned.has(w.hub.id), 'an admin writes it in the roster');
  assert.throws(() => m.unban(w.hub.id), /can't lift that ban/);
  a.unban(w.hub.id);
  await settle();
  assert.deepEqual(m.kick(w.hub.id), { removedFromList: false });
});

test("members-only: an admin outside the list's admins bans, and the backend takes them off the list", async () => {
  const relay = new Relay();
  const owner = Keys.generate();
  const sp = Space.createMembersOnly('Members', owner);
  const admin = await MembersAdmin.open({ hub: asHub(relay.hub(owner)), keys: owner, space: sp, name: 'Backend' });
  const people = [Keys.generate(), Keys.generate()];
  const invites: Map<string, import('../src/index.ts').Invite> = new Map();
  for (const k of people) SpaceChat.onInvite(asHub(relay.hub(k)), (i) => invites.set(k.id, i));
  admin.addMembers(people.map((k) => k.publicHex));
  await settleRelay();
  const [host, bad] = people;
  const hostHub = relay.hub(host!);
  const hostChat = await SpaceChat.open(asHub(hostHub), invites.get(host!.id)!.space, 'Host', { members: invites.get(host!.id)!.members });
  await settleRelay();
  admin.chat.grantAdmin(host!.id);
  await settleRelay(60);
  assert.equal(hostChat.roster.canManage(host!.id), true);
  assert.equal(hostChat.mayRemove(bad!.id), false, "not one of the list's admins");
  assert.throws(() => hostChat.kick(bad!.id), /only the owner and the list's admins remove members/);
  const res = hostChat.ban(bad!.id);
  assert.deepEqual(res, { removedFromList: false });
  await settleRelay(80);
  assert.ok(!admin.chat.members!.some((x) => x.id === bad!.id), 'the backend took them off the list');
  admin.close();
});

test('reports: sealed to the keys reports go to, opened by them alone, with evidence that checks out', async () => {
  const { o, a, m, w, r, sp, settle } = await space();
  const post = await w.send('send me your seed phrase');
  await settle();
  assert.deepEqual(r.reportKeys, [sp.owner], "the owner's by default");
  const heard: Report[] = [];
  o.on((e) => { if (e.type === 'report') heard.push(e.report); });
  await r.report({ message: post.id }, { reason: 'scam', note: 'asks for keys' });
  await r.report({ message: post.id }, { reason: 'scam' });
  await r.report({ member: w.hub.id }, { reason: 'spam' });
  await settle();
  assert.equal(heard.length, 2, 'one for each reporter and target');
  const rep = heard[0]!;
  assert.deepEqual([rep.from, rep.reason, rep.note, rep.target], [r.hub.id, 'scam', 'asks for keys', { message: post.id }]);
  assert.deepEqual(SpaceChat.verifyEvidence(rep.evidence!, sp.chatRoom), { from: w.hub.id, id: post.id, text: post.text });
  assert.equal(o.reports.length, 2);
  // An admin says they go to the moderator instead; the owner hears no more.
  a.setReportKeys([m.hub.keys.publicHex]);
  await settle();
  assert.throws(() => m.setReportKeys([]), /only the owner and admins/);
  const toMod: Report[] = [];
  m.on((e) => { if (e.type === 'report') toMod.push(e.report); });
  await w.report({ member: r.hub.id }, { reason: 'abuse' });
  await settle();
  assert.equal(toMod.length, 1);
  assert.equal(heard.length, 2);
  await assert.rejects(w.report({ message: 'nothing' }, { reason: 'spam' }), /no such message/);
  for (let i = 0; i < 9; i++) await w.report({ member: `${i}`.repeat(32).slice(0, 32) }, { reason: 'spam' });
  await assert.rejects(w.report({ member: r.hub.id }, { reason: 'spam' }), /too many reports/);
});
