// Members-only spaces (../PROTOCOL.md, "Members-only spaces"): the list, epoch keys, the history policy, and what a removed
// member can still open: nothing said after they left. On a relay kept in memory here, which can also hold to the
// admission check the real relay is to build, so no relay of your own is needed.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  type ChatEvent, type HubEvent, type Invite, type Message, DAY_MS, Keys, MemberList, MembersAdmin, MembersState, Space,
  type PushKind, SpaceChat, frameEpoch, openHint, membersRoom, open, openBox, openFrame, owedEpochs, parse, planUpdate, stringify,
} from '../src/index.ts';
import type { Hub } from '../src/hub.ts';

const tick = () => new Promise((r) => setTimeout(r, 0));
async function settle(n = 20) {
  for (let i = 0; i < n; i++) await tick();
}

type Frame = { room: string; from: string; payload: Uint8Array };

/** A relay in memory: rooms, kept packets, packets to a name held while they are away; with `checks`, the admission check. */
class Relay {
  rooms = new Map<string, Set<FakeHub>>();
  kept = new Map<string, Frame[]>();
  held = new Map<string, { from: string; payload: Uint8Array }[]>();
  online = new Set<FakeHub>();
  /** Every packet said in a room, as said. */
  frames: Frame[] = [];
  /** Push registrations by scope, and every hint handed in: its scope, its sealed `h`, and who it would wake. */
  regs = new Map<string, Set<string>>();
  hints: { scope: string; h: string; to: string[] }[] = [];
  /** The admission check (PROTOCOL.md, "the hub"): members-only rooms, their owners and lists. */
  mo = new Map<string, { owner: string; list: MemberList | null; members: Set<string> | null; pending: MemberList | null; pages: Map<number, unknown[]> }>();
  readonly checks: boolean;
  constructor(checks = false) {
    this.checks = checks;
  }

  hub(keys: Keys): FakeHub {
    const h = new FakeHub(this, keys);
    this.online.add(h);
    for (const p of this.held.get(h.id) ?? []) queueMicrotask(() => h.emit({ type: 'packet', ...p }));
    this.held.delete(h.id);
    return h;
  }

  admits(room: string, id: string): boolean {
    const r = this.mo.get(room);
    if (!this.checks || !r) return true;
    return MemberList.admits(id, r.owner, r.members ?? new Set());
  }

  /** A list or a page given to the hub. */
  told(from: FakeHub, v: Record<string, unknown>) {
    const room = v.members as string;
    const r = this.mo.get(room);
    if (!this.checks || !r || !from.rooms.has(room)) return;
    if (v.l !== undefined) {
      const l = MemberList.fromJson(parse(stringify(v.l)));
      if (l && l.replaces(r.list, r.owner, room)) {
        r.pending = l;
        r.pages = new Map();
        if (l.count === 0) this.adopt(room);
      }
    } else if (r.pending && typeof v.p === 'object') {
      const p = v.p as Record<string, unknown>;
      if (p.d !== r.pending.digest || !Array.isArray(p.m)) return;
      r.pages.set(p.p as number, p.m);
      if (r.pending.membersFrom(r.pages)) this.adopt(room);
    }
  }

  adopt(room: string) {
    const r = this.mo.get(room)!;
    const ms = r.pending!.membersFrom(r.pages) ?? [];
    r.list = r.pending;
    r.members = new Set(ms.map((m) => m.id));
    r.pending = null;
    for (const h of [...(this.rooms.get(room) ?? [])]) {
      if (MemberList.admits(h.id, r.owner, r.members)) continue;
      this.rooms.get(room)!.delete(h);
      h.rooms.delete(room);
      queueMicrotask(() => h.emit({ type: 'text', json: { room, out: 'members' } }));
    }
  }
}

class FakeHub {
  readonly id: string;
  readonly info = { react: true, roomOne: true, v2: true, now: 0, since: 0, held: 0, push: true };
  closed = false;
  rooms = new Set<string>();
  #fns = new Set<(e: HubEvent) => void>();
  readonly relay: Relay;
  readonly keys: Keys;
  constructor(relay: Relay, keys: Keys) {
    this.relay = relay;
    this.keys = keys;
    this.id = keys.id;
  }
  emit(e: HubEvent) {
    for (const f of [...this.#fns]) f(e);
  }
  on(fn: (e: HubEvent) => void) {
    this.#fns.add(fn);
    return () => this.#fns.delete(fn);
  }
  next<R>(pick: (e: HubEvent) => R | undefined): Promise<R> {
    return new Promise((resolve, reject) => {
      const off = this.on((e) => {
        try {
          const r = pick(e);
          if (r !== undefined) {
            off();
            resolve(r);
          }
        } catch (err) {
          off();
          reject(err);
        }
      });
    });
  }
  async join(room: string, token: string) {
    await this.joinRoom(room, token);
    return [];
  }
  async joinRoom(room: string, _token: string, fields: Record<string, unknown> = {}) {
    const r = this.relay;
    const mo = fields.mo as { base: string; owner: string } | undefined;
    if (r.checks && mo) {
      if (membersRoom(mo.base, mo.owner) !== room) throw new Error('the relay refused: not that room');
      if (!r.mo.has(room)) r.mo.set(room, { owner: mo.owner, list: null, members: null, pending: null, pages: new Map() });
      if (!r.admits(room, this.id)) throw new Error('the relay refused: not a member');
    }
    if (!r.rooms.has(room)) r.rooms.set(room, new Set());
    r.rooms.get(room)!.add(this);
    this.rooms.add(room);
    for (const k of r.kept.get(room) ?? []) queueMicrotask(() => this.emit({ type: 'roomPacket', ...k }));
    return { room, ok: true, members: [], ...(r.checks && mo ? { mo: true } : {}) };
  }
  leave(room: string) {
    this.relay.rooms.get(room)?.delete(this);
    this.rooms.delete(room);
  }
  #out(room: string, payload: Uint8Array, keep: boolean, to: string | null) {
    const r = this.relay;
    if (!this.rooms.has(room) || !r.admits(room, this.id)) return;
    const f = { room, from: this.id, payload: Uint8Array.from(payload) };
    r.frames.push(f);
    if (keep) {
      const k = r.kept.get(room) ?? [];
      k.push(f);
      r.kept.set(room, k.slice(-300));
    }
    for (const h of r.rooms.get(room) ?? []) {
      if (h === this || (to && h.id !== to)) continue;
      queueMicrotask(() => h.emit({ type: 'roomPacket', ...f }));
    }
  }
  sendRoom(room: string, payload: Uint8Array, keep = false) {
    this.#out(room, payload, keep, null);
  }
  sendRoomTo(room: string, to: string, payload: Uint8Array) {
    this.#out(room, payload, false, to);
  }
  sendTo(to: string, payload: Uint8Array) {
    const there = [...this.relay.online].filter((h) => h.id === to && !h.closed);
    if (!there.length) {
      const l = this.relay.held.get(to) ?? [];
      l.push({ from: this.id, payload: Uint8Array.from(payload) });
      this.relay.held.set(to, l);
    }
    for (const h of there) queueMicrotask(() => h.emit({ type: 'packet', from: this.id, payload: Uint8Array.from(payload) }));
    return 0;
  }
  sendJson(v: Record<string, unknown>) {
    if (typeof v.members === 'string') this.relay.told(this, v);
    if (typeof v.push === 'string') {
      const r = this.relay;
      const scope = String(v.s ?? '');
      if (v.push === 'reg') r.regs.set(scope, (r.regs.get(scope) ?? new Set()).add(this.id));
      if (v.push === 'unreg') r.regs.get(scope)?.delete(this.id);
      if (v.push === 'hint') r.hints.push({ scope, h: String(v.h), to: [...(r.regs.get(scope) ?? [])].filter((x) => x !== this.id) });
      queueMicrotask(() => this.emit({ type: 'text', json: { push: 'ok', about: v.push, s: v.s } }));
    }
  }
  close() {
    this.closed = true;
    this.relay.online.delete(this);
    for (const r of this.rooms) this.relay.rooms.get(r)?.delete(this);
  }
}
const asHub = (h: FakeHub) => h as unknown as Hub;

/** Someone with a key, on the relay, catching invites. */
function person(relay: Relay, name: string) {
  const keys = Keys.generate();
  const hub = relay.hub(keys);
  const invites: Invite[] = [];
  SpaceChat.onInvite(asHub(hub), (i) => invites.push(i));
  const heard: Message[] = [];
  const events: ChatEvent[] = [];
  let chat: SpaceChat | null = null;
  return {
    keys, hub, invites, heard, events, name,
    get chat() {
      return chat!;
    },
    async openFrom(invite = invites.at(-1)!) {
      chat = await SpaceChat.open(asHub(hub), invite.space, name, { members: invite.members });
      chat.on((e) => {
        events.push(e);
        if (e.type === 'message') heard.push(e.message);
      });
      return chat;
    },
  };
}

async function setup(relay = new Relay()) {
  const owner = Keys.generate();
  const space = Space.createMembersOnly('Paid signals', owner);
  const admin = await MembersAdmin.open({ hub: asHub(relay.hub(owner)), keys: owner, space, name: 'Leader' });
  return { relay, owner, space, admin };
}

/** What a person's chat holds: their own, what came kept on joining, and what was handed on, besides what they heard. */
const texts = (p: { chat: SpaceChat }) => p.chat.messages.map((m) => m.text);

test('a members-only space has no link, and its room is bound to its owner', () => {
  const owner = Keys.generate();
  const space = Space.createMembersOnly('Paid', owner);
  assert.throws(() => space.link, /no link/);
  assert.notEqual(space.chatRoom, new Space({ seed: space.seed, name: 'x', owner: owner.publicHex }).chatRoom);
  assert.equal(space.chatRoom, membersRoom(space.membersJoin!.base, owner.publicHex));
  assert.throws(() => new Space({ seed: space.seed, name: 'x', membersOnly: true }), /has an owner/);
  const back = Space.fromInviteJson(space.toInviteJson())!;
  assert.ok(back.equals(space));
});

test('a space that is not members-only says what it always did: the space key, no epoch, a plain join', async () => {
  const relay = new Relay();
  const keys = Keys.generate();
  const space = Space.create('Open', keys);
  const hub = relay.hub(keys);
  const joins: unknown[] = [];
  const h = hub as unknown as { joinRoom: (r: string, t: string, f?: object) => Promise<object> };
  const joinRoom = h.joinRoom.bind(h);
  h.joinRoom = (r: string, t: string, f?: object) => (joins.push([r, t, f ?? {}]), joinRoom(r, t, f));
  const chat = await SpaceChat.open(asHub(hub), space, 'Me');
  await chat.send('hello');
  assert.deepEqual(joins, [[space.chatRoom, space.chatToken, {}]]);
  const said = relay.frames.map((f) => JSON.parse(new TextDecoder().decode(open(space.key, f.payload)!)));
  assert.deepEqual(said.map((x) => x.t), ['hi', 'sync?', 'msg']);
  assert.equal(chat.memberList, null);
  assert.throws(() => chat.addMember(keys.publicHex), /not a members-only space/);
});

test('members let in by public key read each other; a stranger with the seed reads nothing', async () => {
  const { relay, space, admin } = await setup();
  const alice = person(relay, 'Alice');
  const bob = person(relay, 'Bob');
  const list = admin.addMembers([alice.keys.publicHex, bob.keys.publicHex]);
  assert.equal(list.version, 1, 'the first list');
  assert.equal(list.count, 2);
  await settle();
  assert.equal(alice.invites.length, 1);
  assert.equal(bob.invites.length, 1);
  await alice.openFrom();
  await bob.openFrom();
  await admin.chat.send('Long BTC');
  await alice.chat.send('thanks');
  await settle();
  assert.deepEqual(texts(bob), ['Long BTC', 'thanks']);
  assert.deepEqual(texts(alice), ['Long BTC', 'thanks']);
  assert.deepEqual(admin.members()!.map((m) => m.id).sort(), [alice.keys.id, bob.keys.id].sort());
  // Someone with the seed (a leaked space) opens nothing anyone said, only what is about the list.
  for (const f of relay.frames) {
    const e = frameEpoch(f.payload)!;
    const opened = openFrame(space.key, f.payload);
    if (e > 0) assert.equal(opened, null);
    else assert.ok(['members', 'mpage', 'mkeys', 'mkeys?', 'members?'].includes(JSON.parse(new TextDecoder().decode(opened!)).t));
  }
  // An open space's sealing, tried on a members-only room's packets, opens nothing.
  assert.ok(relay.frames.every((f) => open(space.key, f.payload) === null));
});

test('a removed member is told, and can open nothing said after, with every key they ever held', async () => {
  const { relay, space, admin } = await setup();
  const alice = person(relay, 'Alice');
  const bob = person(relay, 'Bob');
  admin.addMembers([alice.keys.publicHex, bob.keys.publicHex]);
  await settle();
  await alice.openFrom();
  await bob.openFrom();
  const reg = { platform: 'fcm' as const, token: 'device', wants: ['leaderPost', 'replyToMe'] as PushKind[] };
  await alice.chat.registerPush(reg);
  await bob.chat.registerPush(reg);
  const before = await admin.chat.send('before');
  await settle();
  assert.deepEqual(texts(bob), ['before']);
  assert.ok(relay.hints.at(-1)!.to.includes(bob.keys.id), 'a hint wakes Bob while he is a member');
  const bobPush = bob.chat.pushKeys;
  const bobKeys = new Map(bob.chat.membersState!.keys);
  const from = relay.frames.length;
  const list = admin.removeMember(bob.keys.id);
  assert.deepEqual(list.out, [bob.keys.id]);
  assert.equal(list.epoch, 2);
  await settle();
  assert.ok(bob.events.some((e) => e.type === 'removed'), 'Bob is told');
  const hintsFrom = relay.hints.length;
  const afterPost = await admin.chat.send('after: entry 100');
  await alice.chat.send('after: thanks');
  await settle();
  assert.deepEqual(texts(alice), ['before', 'after: entry 100', 'after: thanks']);
  // Threads at every depth, and reactions, go under the epoch too.
  const comment = await alice.chat.send('a comment', { thread: before.id });
  await settle();
  const reply = await admin.chat.send('a reply', { thread: comment.id });
  await admin.chat.send('a reply to the reply', { thread: reply.id });
  admin.chat.react(afterPost.id, '👍');
  alice.chat.react(comment.id, '🎉');
  await settle();
  const tree = alice.chat.tree(before.id)!;
  assert.equal(tree.children[0].children[0].children[0].message?.text, 'a reply to the reply');
  assert.equal(alice.chat.reactions(afterPost.id)[0]?.emoji, '👍');
  assert.equal(admin.chat.reactions(comment.id)[0]?.emoji, '🎉');
  // Pushes: Alice followed the key to its new scope; Bob is left where nobody hints, and opens none of them.
  assert.notEqual(alice.chat.pushKeys.scope, bobPush.scope);
  const hints = relay.hints.slice(hintsFrom);
  assert.ok(hints.length > 0 && hints.some((x) => x.to.includes(alice.keys.id)));
  for (const x of hints) {
    assert.ok(!x.to.includes(bob.keys.id), 'a hint wakes Bob');
    assert.equal(openHint(bobPush, x.h), null, 'a hint Bob opens');
    assert.notEqual(openHint(alice.chat.pushKeys, x.h), null);
  }
  // Bob, given every packet said in the room since, with all he held: the seed's key and every epoch's.
  const tried = [space.key, ...[...bobKeys.values()].map((k) => k.key)];
  const after = relay.frames.slice(from);
  assert.ok(after.length > 0);
  for (const f of after) {
    const e = frameEpoch(f.payload)!;
    if (e > 0) {
      for (const k of tried) assert.equal(openFrame(k, f.payload), null, `epoch ${e} opens for Bob`);
      continue;
    }
    // What the seed opens is about the list: no words, and no box Bob can open.
    const j = JSON.parse(new TextDecoder().decode(openFrame(space.key, f.payload)!));
    assert.ok(['members', 'mpage', 'mkeys', 'mkeys?', 'members?'].includes(j.t), j.t);
    for (const x of j.t === 'mkeys' ? j.x : []) assert.equal(openBox(bob.keys, j.k, space.chatRoom, x[1], x[2]), null);
    if (j.t === 'mpage') assert.ok(!j.m.some((m: string[]) => m[0] === bob.keys.publicHex));
  }
  // Bob opens the chat again with what he kept: he hears nothing new, and is told he is out.
  const bobHub = relay.hub(bob.keys);
  const keptState = MembersState.fromJson({ ...bob.chat.membersState!.toJson(), l: null }, space.owner, space.chatRoom);
  const chat = await SpaceChat.open(asHub(bobHub), space, 'Bob', { members: keptState });
  const heard: string[] = [];
  chat.on((e) => void (e.type === 'message' && heard.push(e.message.text)));
  await admin.chat.send('later still');
  await settle();
  assert.ok(!chat.messages.concat(heard.map((text) => ({ text }) as Message)).some((m) => m.text.startsWith('after') || m.text === 'later still'));
  assert.ok(!relay.rooms.get(space.chatRoom)!.has(bobHub), 'the kept list names him out, and he leaves');
});

test('with the relay checking: a removed member is put out of the room, and refused coming back', async () => {
  const { relay, space, admin } = await setup(new Relay(true));
  assert.ok(admin.chat.relayChecksMembers);
  const alice = person(relay, 'Alice');
  const bob = person(relay, 'Bob');
  admin.addMembers([alice.keys.publicHex, bob.keys.publicHex]);
  await settle();
  await alice.openFrom();
  await bob.openFrom();
  const stranger = relay.hub(Keys.generate());
  await assert.rejects(stranger.joinRoom(space.chatRoom, space.chatToken, { mo: space.membersJoin }), /not a member/);
  admin.removeMember(bob.keys.id);
  await settle();
  assert.ok(!relay.rooms.get(space.chatRoom)!.has(bob.hub), 'cut off');
  assert.ok(bob.events.some((e) => e.type === 'removed'));
  await assert.rejects(SpaceChat.open(asHub(bob.hub), space, 'Bob', { members: bob.chat.membersState }), /not a member/);
  // A fresh key is no member either.
  await assert.rejects(relay.hub(Keys.generate()).joinRoom(space.chatRoom, space.chatToken, { mo: space.membersJoin }), /not a member/);
  // Nobody else opens the room first under another owner's name.
  const other = Keys.generate();
  await assert.rejects(relay.hub(other).joinRoom(space.chatRoom, space.chatToken, { mo: { base: space.membersJoin!.base, owner: other.publicHex } }), /not that room/);
});

/** Owner and Alice; a message in epoch 1, a rotation, one in epoch 2; then Carol joins under `policy`. */
async function history(policy: 'all' | 'fromJoin') {
  const { relay, admin } = await setup();
  admin.setHistoryPolicy(policy);
  const alice = person(relay, 'Alice');
  admin.addMember(alice.keys.publicHex);
  await settle();
  await alice.openFrom();
  await admin.chat.send('one');
  admin.rotate();
  await settle();
  await admin.chat.send('two');
  await settle();
  const carol = person(relay, 'Carol');
  admin.addMember(carol.keys.publicHex);
  await settle();
  await carol.openFrom();
  await settle(40);
  await admin.chat.send('three');
  await settle();
  return { relay, carol, alice, admin };
}

test('history policy all: a newcomer reads everything said before', async () => {
  const { carol } = await history('all');
  assert.deepEqual([...carol.chat.membersState!.keys.keys()].sort(), [1, 2, 3].filter((e) => e <= carol.chat.memberList!.epoch));
  assert.deepEqual(texts(carol), ['one', 'two', 'three']);
});

test('history policy fromJoin: a newcomer reads nothing said before they joined, from the relay or from a member', async () => {
  const { carol, relay, admin } = await history('fromJoin');
  const list = admin.chat.memberList!;
  assert.equal(list.epoch, 4, 'the first list, Alice joining, the rotation and Carol joining: one each but the first two');
  assert.deepEqual([...carol.chat.membersState!.keys.keys()], [4]);
  assert.deepEqual(texts(carol), ['three']);
  // The packets of earlier epochs, handed to Carol raw, don't open.
  for (const f of relay.frames) {
    const e = frameEpoch(f.payload)!;
    if (e > 0 && e < 4) assert.equal(openFrame(carol.chat.membersState!.keys.get(4)!.key, f.payload), null);
  }
});

test('history policy lastDays: the epochs that ended in the window before joining, no older', () => {
  const owner = Keys.generate();
  const space = Space.createMembersOnly('Days', owner);
  const st = new MembersState(owner.publicHex, space.chatRoom);
  const t0 = 1_700_000_000_000;
  const apply = (u: ReturnType<typeof planUpdate>) => {
    if (u.newKey) st.keys.set(u.newKey.e, u.newKey.k);
    st.setOwn(u.list, u.members);
  };
  apply(planUpdate(st, owner, { policy: { kind: 'lastDays', days: 3 } }, t0));
  // A day each: epochs 1 (t0) … 6 (t0 + 5 days).
  for (let d = 1; d <= 5; d++) apply(planUpdate(st, owner, { rotate: true }, t0 + d * DAY_MS));
  const carol = Keys.generate();
  const joinAt = t0 + 5 * DAY_MS + 3_600_000;
  const u = planUpdate(st, owner, { add: [carol.publicHex] }, joinAt);
  const got = new Map<number, unknown>();
  for (const [id, e, box] of u.boxes) if (id === carol.id) got.set(e, openBox(carol, owner.publicHex, space.chatRoom, e, box));
  // Epochs ending after joinAt − 3 days: epoch 3 ended at t0 + 3 days, after t0 + 2 days 1 hour.
  assert.deepEqual([...got.keys()].sort(), [3, 4, 5, 6]);
  assert.ok([...got.values()].every((k) => k !== null));
  assert.equal(u.list.epoch, 6, 'adding under lastDays starts no epoch');
  // The admin's tick rotates once a day under lastDays, never otherwise.
  assert.deepEqual(owedEpochs({ kind: 'lastDays', days: 3 }, { joinEpoch: 6, joinedAt: joinAt }, st.epochs()), [3, 4, 5, 6]);
  assert.deepEqual(owedEpochs({ kind: 'fromJoin' }, { joinEpoch: 6, joinedAt: joinAt }, st.epochs()), [6]);
  assert.deepEqual(owedEpochs({ kind: 'all' }, { joinEpoch: 6, joinedAt: joinAt }, st.epochs()), [1, 2, 3, 4, 5, 6]);
  assert.deepEqual(owedEpochs({ kind: 'fromJoin' }, { joinEpoch: 6, joinedAt: joinAt }, st.epochs(), true), [1, 2, 3, 4, 5, 6]);
});

test('tick rotates daily under lastDays only', async () => {
  const { admin } = await setup();
  admin.setHistoryPolicy('all');
  const at = admin.chat.memberList!.epochAt;
  assert.equal(admin.tick(at + 2 * DAY_MS), false, 'policy all');
  admin.setHistoryPolicy({ lastDays: 7 });
  assert.equal(admin.tick(at + DAY_MS / 2), false);
  assert.equal(admin.tick(at + DAY_MS), true);
  assert.equal(admin.chat.memberList!.epoch, 2);
});

test('a member who missed a rotation asks, and an admin hands them the key', async () => {
  const { relay, admin } = await setup();
  const alice = person(relay, 'Alice');
  admin.addMember(alice.keys.publicHex);
  await settle();
  const invite = alice.invites[0]!;
  // Alice is away through two rotations; the relay drops what it kept.
  admin.rotate();
  admin.rotate();
  relay.kept.clear();
  await alice.openFrom(invite);
  await settle(40);
  await admin.chat.send('welcome back');
  await settle();
  assert.deepEqual([...alice.chat.membersState!.keys.keys()].sort(), [1, 2, 3]);
  assert.ok(texts(alice).includes('welcome back'));
});

test('the backend state comes back: list, members and keys, and the next update follows from it', async () => {
  const { relay, space, admin, owner } = await setup();
  const alice = person(relay, 'Alice');
  admin.addMembers([alice.keys.publicHex, Keys.generate().publicHex]);
  const kept = JSON.parse(JSON.stringify(admin.state()));
  admin.close();
  const back = await MembersAdmin.open({ hub: asHub(relay.hub(owner)), keys: owner, space, state: kept });
  assert.equal(back.chat.memberList!.version, 1);
  assert.equal(back.members()!.length, 2);
  const l = back.removeMember(alice.keys.id);
  assert.equal(l.version, 2);
  assert.equal(l.epoch, 2);
});

test('who may sign a list: the owner, an admin it names, never with other admins, never back', () => {
  const owner = Keys.generate();
  const admin = Keys.generate();
  const space = Space.createMembersOnly('Rules', owner);
  const room = space.chatRoom;
  const o = owner.publicHex;
  const grant = Buffer.from(owner.sign(`ghost-hangout admin v2|${o}|${room}|${admin.id}`)).toString('hex');
  const base = { room, epoch: 1, epochAt: 1, policy: { kind: 'all' as const }, members: [{ key: admin.publicHex, id: admin.id, joinEpoch: 1, joinedAt: 1 }], out: [] };
  const v1 = MemberList.sign(owner, { ...base, version: 1, admins: new Map([[admin.id, grant]]) });
  assert.ok(v1.replaces(null, o, room));
  assert.ok(!v1.replaces(null, o, Space.createMembersOnly('Other', owner).chatRoom), 'another space');
  const v2 = MemberList.sign(admin, { ...base, version: 2, admins: new Map([[admin.id, grant]]) });
  assert.ok(v2.replaces(v1, o, room), "an admin's");
  assert.ok(!v1.replaces(v2, o, room), 'never back');
  const other = Keys.generate();
  const g2 = Buffer.from(owner.sign(`ghost-hangout admin v2|${o}|${room}|${other.id}`)).toString('hex');
  assert.ok(!MemberList.sign(admin, { ...base, version: 3, admins: new Map([[admin.id, grant], [other.id, g2]]) }).replaces(v2, o, room), 'an admin names no admin');
  const v3 = MemberList.sign(owner, { ...base, version: 3, admins: new Map() });
  assert.ok(v3.replaces(v2, o, room));
  assert.ok(!MemberList.sign(admin, { ...base, version: 4, admins: new Map() }).replaces(v3, o, room), 'a removed admin');
  assert.ok(!MemberList.sign(other, { ...base, version: 4, admins: new Map() }).replaces(v3, o, room), 'a stranger');
  // Changed on the way, or read loosely: not a list.
  const j = JSON.parse(stringify(v3.toJson()));
  assert.ok(MemberList.fromJson(parse(stringify({ ...j, n: 2 })))?.replaces(v2, o, room) !== true);
  assert.equal(MemberList.fromJson({ ...j, extra: 1 }), null);
  assert.equal(MemberList.fromJson(parse(stringify(j).replace('"v":3', '"v":3.0'))), null);
  // An admin past 2^31 − 1, where only the owner may go.
  const big = MemberList.sign(owner, { ...base, version: 2 ** 31 - 1, admins: new Map([[admin.id, grant]]) });
  assert.ok(!MemberList.sign(admin, { ...base, version: 2 ** 31, admins: new Map([[admin.id, grant]]) }).replaces(big, o, room));
  assert.ok(MemberList.sign(owner, { ...base, version: 2 ** 31, admins: new Map([[admin.id, grant]]) }).replaces(big, o, room));
});

test('a packet from someone off the list is not read, even sealed with a key they kept', async () => {
  const { relay, space, admin } = await setup();
  const alice = person(relay, 'Alice');
  const mallory = person(relay, 'Mallory');
  admin.addMembers([alice.keys.publicHex, mallory.keys.publicHex]);
  await settle();
  await alice.openFrom();
  await mallory.openFrom();
  const kept = mallory.chat.membersState!.keys.get(1)!.key;
  admin.removeMember(mallory.keys.id);
  await settle();
  // Mallory, with the room and the old key, says something under epoch 1.
  const h = relay.hub(mallory.keys);
  await h.joinRoom(space.chatRoom, space.chatToken, { mo: space.membersJoin });
  const { signPacket, sealFrame, utf8 } = await import('../src/index.ts');
  h.sendRoom(space.chatRoom, sealFrame(1, kept, utf8(signPacket(mallory.keys, space.chatRoom, 'msg', { id: 'ff'.repeat(8), x: 'sell!', at: Date.now(), n: 'Mallory' }))));
  await settle();
  assert.ok(!texts(alice).includes('sell!'));
});
