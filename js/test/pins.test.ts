// Pinned messages and comments turned off (PROTOCOL.md): the shared vectors, and the chat's own sending, on a relay kept
// in memory here.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { type ChatEvent, Hub, type HubEvent, Keys, PINS_MOST, Role, Space, SpaceChat, seal } from '../src/index.ts';

const vectors = JSON.parse(readFileSync(new URL('../../vectors/pins.json', import.meta.url), 'utf8'));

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
  }) as unknown as Hub;
  return { hub, speak, settle: () => new Promise((r) => setTimeout(r, 5)) };
}

test('the vectors: pins and comment switches, judged by the roster held at each point', async () => {
  const space = Space.fromLink(vectors.link);
  const { hub, speak, settle } = relay();
  const chat = await SpaceChat.open(hub(Keys.generate()), space, 'Reader');
  let next = 0;
  for (const c of vectors.checks) {
    for (; next <= c.after; next++) speak(vectors.packets[next].from, space.chatRoom, seal(space.key, vectors.packets[next].text));
    await settle();
    const shown = new Set(chat.messages.map((m) => m.id));
    if (c.pins) assert.deepEqual(chat.pins, c.pins, `pins: ${c.about}`);
    for (const id of c.shown ?? []) assert.ok(shown.has(id), `${id} shown: ${c.about}`);
    for (const id of c.hidden ?? []) assert.ok(!shown.has(id), `${id} not shown: ${c.about}`);
    for (const [id, open] of Object.entries(c.open ?? {})) assert.equal(chat.commentsOpen(id), open, `comments on ${id}: ${c.about}`);
  }
  for (const [id, nc] of Object.entries(vectors.noComments)) {
    assert.equal(chat.messages.find((m) => m.id === id)?.noComments === true, nc, `nc of ${id}`);
  }
});

/** A space in memory: its owner, a moderator, a member, and a reader. */
async function group() {
  const { hub, settle } = relay();
  const owner = Keys.generate();
  const space = Space.create('Group', owner);
  const o = await SpaceChat.open(hub(owner), space, 'Owner');
  const m = await SpaceChat.open(hub(Keys.generate()), space, 'Moderator');
  const w = await SpaceChat.open(hub(Keys.generate()), space, 'Member');
  const r = await SpaceChat.open(hub(Keys.generate()), space, 'Reader');
  o.setRole(m.hub.id, Role.MODERATOR);
  await settle();
  return { o, m, w, r, hub, space, settle };
}

test('pins: a moderator pins and unpins, everyone holds the same order, and a newcomer is handed it', async () => {
  const { o, m, w, r, hub, space, settle } = await group();
  const a = await o.send('first');
  const b = await w.send('second');
  await settle();
  assert.equal(m.mayPin, true);
  assert.equal(w.mayPin, false);
  assert.throws(() => w.pin(a.id), /only the owner and those who manage messages pin/);
  const told = r.next((e: ChatEvent) => (e.type === 'pins' ? e.ids : undefined), 2000);
  m.pin(a.id);
  assert.deepEqual(await told, [a.id]);
  m.pin(b.id);
  await settle();
  assert.deepEqual(r.pins, [b.id, a.id], 'the newest pin is #1');
  assert.deepEqual(r.pinned.map((x) => x.text), ['second', 'first']);
  o.unpin(b.id);
  await settle();
  assert.deepEqual([o.pins, m.pins, w.pins, r.pins], [[a.id], [a.id], [a.id], [a.id]]);
  assert.throws(() => m.pin('nothing'), /no such message/);
  assert.throws(() => m.setPins([a.id, a.id]), /not a pin list/);
  assert.throws(() => m.setPins(Array.from({ length: PINS_MOST + 1 }, (_, i) => `m${i}`)), /not a pin list/);
  const late = await SpaceChat.open(hub(Keys.generate()), space, 'Late');
  await settle();
  await settle();
  assert.deepEqual(late.pins, [a.id]);
});

test('comments off: per post, from the start or later, by its writer or a moderator, and on again', async () => {
  const { o, m, w, r, hub, space, settle } = await group();
  const p = await w.send('A post with comments off', { comments: false });
  assert.equal(p.raw.nc, true);
  await settle();
  assert.equal(r.commentsOpen(p.id), false);
  await assert.rejects(r.send('a comment', { thread: p.id }), /comments are turned off on this post/);
  assert.equal(r.mayTurnComments(p.id), false);
  assert.throws(() => r.setComments(p.id, true), /turn a post's comments on or off/);
  const told = r.next((e: ChatEvent) => (e.type === 'comments' ? e : undefined), 2000);
  m.setComments(p.id, true);
  assert.deepEqual(await told, { type: 'comments', id: p.id, open: true });
  const c1 = await r.send('a comment', { thread: p.id });
  await settle();
  assert.deepEqual(o.children(p.id).map((x) => x.id), [c1.id]);
  // Its writer turns them off: what is written from now on isn't taken; what was stays.
  w.setComments(p.id, false);
  await settle();
  assert.equal(o.commentsOpen(p.id), false);
  assert.deepEqual(o.children(p.id).map((x) => x.id), [c1.id]);
  // A newcomer is handed the post, its comment and the switches.
  const late = await SpaceChat.open(hub(Keys.generate()), space, 'Late');
  await settle();
  await settle();
  assert.equal(late.commentsOpen(p.id), false);
  assert.deepEqual(late.children(p.id).map((x) => x.id), [c1.id]);
  // A post with comments on, as ever: no `nc` in what is sent.
  const q = await o.send('An open post');
  assert.equal('nc' in q.raw, false);
  assert.equal(r.commentsOpen(q.id), true);
});
