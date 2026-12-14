// Pushes as ../vectors/push.json holds every Uplink library to them, and a chat's side of them against a stand-in hub.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  type Hint, type HubEvent, type Hub, type PushKind, Emitter, Keys, PushKeys, Roster, Space, SpaceChat, base64,
  fromHex, hintFrame, hintShows, open, openHint, regFrame, seal, sealHintWithNonce, stringify, unregFrame,
} from '../src/index.ts';

const v = JSON.parse(readFileSync(new URL('../../vectors/push.json', import.meta.url), 'utf8'));
const keys = PushKeys.of(fromHex(v.key));

const hintJson = (h: Hint) => ({ id: h.id, from: h.from, n: h.name, at: h.at, kinds: h.kinds, to: h.to, rp: h.replyTo, th: h.thread });

test('the keys and buckets are the vectors', () => {
  assert.equal(keys.scope, v.scope);
  assert.equal(keys.token, v.token);
  assert.equal(Buffer.from(keys.hintKey).toString('hex'), v.hint_key);
  assert.equal(Buffer.from(keys.replyKey).toString('hex'), v.reply_key);
  for (const b of v.buckets) assert.equal(keys.bucket(b.id), b.bucket);
  assert.equal(PushKeys.of(Space.fromLink(v.space_link).key).scope, v.scope);
});

test('hints seal byte for byte, and open', () => {
  for (const c of v.sealed) {
    const signer = Keys.fromHex(c.signer);
    const h: Hint = { ...c.hint, from: signer.id, name: c.hint.n, replyTo: c.hint.rp, thread: c.hint.th };
    const sealed = sealHintWithNonce(keys, signer, h, fromHex(c.nonce));
    assert.equal(base64(sealed), c.h, c.about);
    assert.deepEqual(hintFrame(keys, h, sealed), c.frame, c.about);
    assert.deepEqual(hintJson(openHint(keys, c.h)!), c.opened, c.about);
  }
});

test('kept push keys are the vectors: written byte for byte, read back, and what is refused', () => {
  const k = v.kept;
  assert.deepEqual(keys.toJSON(), k.json);
  assert.equal(JSON.stringify(keys), k.text);
  for (const j of [k.json, JSON.parse(k.text)]) {
    const back = PushKeys.fromJson(j)!;
    assert.deepEqual([back.scope, back.token, back.hintKey, back.replyKey], [keys.scope, keys.token, keys.hintKey, keys.replyKey]);
    assert.notEqual(openHint(back, v.sealed[0].h), null);
  }
  for (const c of k.refused) assert.equal(PushKeys.fromJson(c.json), null, c.about);
  assert.equal(PushKeys.fromJson(k.text), null, 'the text, not parsed');
});

test('what opens is the vectors', () => {
  for (const c of v.opens) {
    const h = openHint(keys, c.h);
    assert.deepEqual(h && hintJson(h), c.opened, c.about);
  }
});

test('what shows, to whom, is the vectors', () => {
  for (const c of v.shows) {
    const roster = Roster.fromJson(c.roster)!;
    const h = openHint(keys, c.h)!;
    assert.equal(hintShows(h, { me: c.me, roster, wants: c.wants, now: v.now }), c.shows, c.about);
  }
});

test('the frames are the vectors', () => {
  for (const c of v.registrations) {
    let frame: unknown = null;
    try {
      frame = regFrame(keys, c.reg, c.me);
    } catch {
      // refused
    }
    assert.deepEqual(frame, c.frame, c.about);
  }
  assert.deepEqual(unregFrame(keys.scope), v.unreg);
  assert.deepEqual(unregFrame(null), v.unreg_all);
});

/**
 * A hub with the room to itself: what one says in the room the others hear, its JSON frames are kept in `frames`, and
 * a push registration is answered `ok` where it says it takes pushes.
 */
class StandIn {
  readonly frames: Record<string, any>[] = [];
  readonly hubs: Hub[] = [];
  #ears: ((from: string, e: HubEvent) => void)[] = [];

  readonly push: boolean;

  constructor(push = true) {
    this.push = push;
  }

  hub(k: Keys): Hub {
    const events = new Emitter<HubEvent>();
    const id = k.id;
    const self = this;
    const hub = {
      id, keys: k, closed: false,
      info: { push: this.push, react: false, roomOne: false, v2: true, now: 0, since: 0, held: 0 },
      on: (fn: (e: HubEvent) => void) => events.on(fn),
      next: <R>(pick: (e: HubEvent) => R | undefined, ms?: number) => events.next(pick, ms),
      join: async () => [],
      leave: () => {},
      sendRoom: (room: string, payload: Uint8Array) => self.#say(id, room, payload),
      sendRoomTo: (room: string, _to: string, payload: Uint8Array) => self.#say(id, room, payload),
      sendJson: (f: Record<string, unknown>) => {
        self.frames.push({ ...f, by: id });
        if ((f.push === 'reg' || f.push === 'unreg') && self.push)
          queueMicrotask(() => events.emit({ type: 'text', json: { push: 'ok', about: f.push, ...(f.s ? { s: f.s } : {}) } }));
      },
    } as unknown as Hub;
    this.#ears.push((from, e) => from !== id && events.emit(e));
    this.hubs.push(hub);
    return hub;
  }

  #say(from: string, room: string, payload: Uint8Array): void {
    for (const ear of this.#ears) ear(from, { type: 'roomPacket', room, from, payload });
  }

  hints(by: string): Record<string, any>[] {
    return this.frames.filter((f) => f.push === 'hint' && f.by === by);
  }
}

test("a leader's post and a reply hand the relay hints that say nothing but whom to wake", async () => {
  const owner = Keys.generate();
  const reader = Keys.generate();
  const space = Space.create('Signals', owner);
  const hub = new StandIn();
  const chatO = await SpaceChat.open(hub.hub(owner), space, 'Leader');
  const chatR = await SpaceChat.open(hub.hub(reader), space, 'Reader');
  const p = chatO.pushKeys;
  assert.equal(p.scope, PushKeys.of(space.key).scope);

  await chatO.registerPush({ platform: 'fcm', token: 'tok-1', wants: ['leaderPost', 'replyToMe'] });
  assert.deepEqual(hub.frames.at(-1), { push: 'reg', s: p.scope, st: p.token, p: 'fcm', tok: 'tok-1', w: ['lp', 'rm'], rb: p.bucket(owner.id), by: owner.id });

  // The owner posts: a leader's post, naming nobody.
  const post = await chatO.send('Long BTC at 97k');
  const [lp] = hub.hints(owner.id);
  assert.deepEqual([lp!.w, lp!.rb, lp!.s, lp!.st], [['lp'], undefined, p.scope, p.token]);
  // The sealed hint (h) is random base64, which may hold any three letters; what it opens to is checked below.
  assert.ok(!JSON.stringify({ ...lp, h: undefined }).includes('97k'), 'no words in the frame');
  const opened = openHint(p, lp!.h)!;
  assert.deepEqual([opened.id, opened.from, opened.name, opened.kinds, opened.to], [post.id, owner.id, 'Leader', ['leaderPost'], []]);
  assert.equal(hintShows(opened, { me: reader.id, roster: chatR.roster, wants: ['leaderPost'] }), 'leaderPost');
  // The words aren't in what is sealed either.
  assert.ok(!new TextDecoder().decode(open(p.hintKey, fromHex(Buffer.from(lp!.h, 'base64').toString('hex')))!).includes('97k'));

  // The reader comments under it: a reply to the post's writer, by bucket.
  assert.ok(chatR.messages.some((m) => m.id === post.id));
  const comment = await chatR.send('Why 97?', { thread: post.id });
  const [rm] = hub.hints(reader.id);
  assert.deepEqual([rm!.w, rm!.rb], [['rm'], [p.bucket(owner.id)]]);
  const reply = openHint(p, rm!.h)!;
  assert.deepEqual([reply.id, reply.to, reply.thread, reply.replyTo], [comment.id, [owner.id], post.id, null]);
  assert.equal(hintShows(reply, { me: owner.id, roster: chatO.roster, wants: ['replyToMe'] }), 'replyToMe');
  assert.equal(hintShows(reply, { me: reader.id, roster: chatR.roster, wants: ['replyToMe'] }), null, 'not to its writer');

  // A reply to a comment wakes the comment's writer, not the post's: the parent's, at any depth.
  const answer = await chatO.send('Support', { thread: post.id, replyTo: comment.id });
  const back = openHint(p, hub.hints(owner.id).at(-1)!.h)!;
  assert.deepEqual([back.id, back.to, back.kinds], [answer.id, [reader.id], ['replyToMe']]);

  // A member's own post in an open chat wakes nobody; nor does a comment answering oneself.
  const before = hub.frames.length;
  await chatR.send('gm');
  await chatO.send('me again', { thread: post.id, replyTo: post.id });
  assert.equal(hub.frames.length, before);

  await chatO.unregisterPush();
  assert.deepEqual(hub.frames.at(-1), { push: 'unreg', s: p.scope, by: owner.id });
});

test('what the automod holds goes without a hint, and send is as it was', async () => {
  const owner = Keys.generate();
  const reader = Keys.generate();
  const space = Space.create('Held', owner);
  const hub = new StandIn();
  const chatO = await SpaceChat.open(hub.hub(owner), space, 'Leader');
  const chatR = await SpaceChat.open(hub.hub(reader), space, 'Reader');
  const post = await chatO.send('A post');
  const held = await chatR.send('you are a stupid bitch', { thread: post.id });
  assert.equal(held.automod?.action, 'hold');
  assert.deepEqual(hub.hints(reader.id), []);
  await assert.rejects(chatR.send('kill yourself', { thread: post.id }), /^Error: blocked by the automod: /);
});

test("a relay that sends no pushes is told nothing, and refuses a registration", async () => {
  const owner = Keys.generate();
  const hub = new StandIn(false);
  const chat = await SpaceChat.open(hub.hub(owner), Space.create('Plain', owner), 'Leader');
  await chat.send('A post');
  assert.deepEqual(hub.frames, []);
  await assert.rejects(chat.registerPush({ platform: 'apns', token: 'ab'.repeat(32), wants: ['leaderPost'] }), /sends no pushes/);
});

test('put out of the space, a device takes itself off its pushes', async () => {
  const owner = Keys.generate();
  const reader = Keys.generate();
  const space = Space.create('Kick', owner);
  const hub = new StandIn();
  const chatO = await SpaceChat.open(hub.hub(owner), space, 'Owner');
  const chatR = await SpaceChat.open(hub.hub(reader), space, 'Reader');
  const removed = chatR.next((e) => (e.type === 'removed' ? true : undefined), 2000);
  // The stand-in tells whoever it is that a kick came from its signer.
  chatO.remove(reader.id);
  await removed;
  assert.deepEqual(hub.frames.find((f) => f.by === reader.id), { push: 'unreg', s: chatR.pushKeys.scope, by: reader.id });
});

test('a hint opens only with the space it was sealed for, and only as its signer', () => {
  const k = Keys.generate();
  const a = PushKeys.of(Space.create('A').key);
  const b = PushKeys.of(Space.create('B').key);
  const h: Hint = { id: 'x1', from: 'ignored', name: 'N', at: 1, kinds: ['leaderPost'], to: [], replyTo: null, thread: null };
  const s = sealHintWithNonce(a, k, h, new Uint8Array(12));
  assert.equal(openHint(a, s)!.from, k.id);
  assert.equal(openHint(b, s), null);
  // A hint said as a room packet is no hint: it is sealed under another key.
  assert.equal(openHint(a, seal(Space.create('A').key, stringify({ t: 'push' }))), null);
  const kinds: PushKind[] = ['replyToMe'];
  assert.throws(() => regFrame(a, { platform: 'fcm', token: '', wants: kinds }, k.id), /device token/);
});
