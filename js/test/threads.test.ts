// Comments three levels deep and reactions (PROTOCOL.md, Threads and Reactions): the shared vectors, and the chat's own
// sending, on a relay kept in memory here.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  type ChatEvent, Hub, type HubEvent, Keys, Role, Space, SpaceChat, THREAD_DEPTH_MOST, type ThreadNode, isEmoji, seal,
} from '../src/index.ts';

const vectors = JSON.parse(readFileSync(new URL('../../vectors/threads.json', import.meta.url), 'utf8'));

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

/** A tree as the vectors write it. */
const shape = (n: ThreadNode): unknown => ({ id: n.id, depth: n.depth, deleted: n.message === null, children: n.children.map(shape) });

test('the vectors: a tree three deep, in the same order in every library, and what is dropped', async () => {
  const space = Space.fromLink(vectors.link);
  const { hub, speak, settle } = relay();
  const chat = await SpaceChat.open(hub(Keys.generate()), space, 'Reader');
  // Each packet as the relay hands it on, from whoever it names.
  for (const p of vectors.packets) speak(p.from, space.chatRoom, seal(space.key, p.text));
  await settle();
  assert.deepEqual(shape(chat.tree('p')!), vectors.tree);
  const ids = new Set(chat.messages.map((m) => m.id));
  for (const d of vectors.dropped) assert.ok(!ids.has(d), `${d} is not shown`);
  for (const [id, n] of Object.entries(vectors.children)) assert.equal(chat.childCount(id), n, `children of ${id}`);
  for (const [id, n] of Object.entries(vectors.replies)) assert.equal(chat.replyCount(id), n, `replies under ${id}`);
  for (const [id, want] of Object.entries(vectors.reactions)) {
    assert.deepEqual(chat.reactions(id).map(({ emoji, by }) => ({ emoji, by })), want, `reactions on ${id}`);
  }
  assert.equal(THREAD_DEPTH_MOST, 3);
});

test("an emoji is a reaction's: short, trimmed, no white space or controls, joiners and tags allowed", () => {
  for (const e of ['👍', '❤️', '👨‍👩‍👧', '🏴󠁧󠁢󠁳󠁣󠁴󠁿', 'x', 'x'.repeat(16)]) assert.ok(isEmoji(e), e);
  for (const e of ['', ' ', 'a b', ' x', 'x\n', '​', 'x'.repeat(17), '\u0007', 7]) assert.ok(!isEmoji(e), String(e));
});

/** A feed in memory: the owner posts; newcomers only comment. */
async function feed() {
  const { hub, settle } = relay();
  const owner = Keys.generate();
  const space = Space.create('Feed', owner);
  const o = await SpaceChat.open(hub(owner), space, 'Owner');
  o.updateRoster((r) => {
    r.roles.push(new Role({ id: 'commenter', name: 'Commenter', rank: 5, perms: ['invite', 'comment'] }));
    r.newcomer = 'commenter';
  });
  const c = await SpaceChat.open(hub(Keys.generate()), space, 'Commenter');
  const r = await SpaceChat.open(hub(Keys.generate()), space, 'Reader');
  // Each asks for what it missed, and is handed the roster.
  o.announceRoster();
  await settle();
  return { o, c, r, hub, space, settle };
}

test('one who may only comment replies at every depth, and no deeper', async () => {
  const { o, c, r, settle } = await feed();
  assert.equal(c.roster.roleOf(c.hub.id).id, 'commenter');
  await assert.rejects(c.send('a post of my own'), /let you comment, not post/);
  const p = await o.send('The post');
  await settle();
  const c1 = await c.send('a comment', { thread: p.id });
  await settle();
  const r2 = await c.send('a reply', { thread: c1.id });
  await settle();
  const r3 = await c.send('a reply to the reply', { thread: r2.id });
  assert.deepEqual([c1.depth, r2.depth, r3.depth], [1, 2, 3]);
  assert.deepEqual([c1.thread, r2.thread, r3.thread], [p.id, p.id, p.id], 'every depth names the post');
  assert.deepEqual([c1.parent, r2.parent, r3.parent], [p.id, c1.id, r2.id]);
  assert.equal(c1.raw.pa, undefined, 'a comment is the bytes it was');
  assert.equal(r3.raw.pa, r2.id);
  await assert.rejects(c.send('a fourth level', { thread: r3.id }), new RegExp(`too deep: replies nest ${THREAD_DEPTH_MOST} levels at most`));
  await settle();
  for (const chat of [o, r]) {
    const t = chat.tree(p.id)!;
    assert.equal(t.children[0]!.children[0]!.children[0]!.id, r3.id);
    assert.equal(chat.children(r2.id)[0]!.id, r3.id);
    assert.deepEqual([chat.childCount(p.id), chat.replyCount(p.id)], [1, 3]);
  }
});

test('the automod holds a reply three deep, and a moderator lets it through', async () => {
  const { o, c, r, settle } = await feed();
  const p = await o.send('The post');
  await settle();
  const c1 = await c.send('a comment', { thread: p.id });
  await settle();
  const r2 = await c.send('a reply', { thread: c1.id });
  await settle();
  const held = r.next((e: ChatEvent) => (e.type === 'held' ? e.message : undefined), 2000);
  const r3 = await c.send('you are a stupid bitch', { thread: r2.id });
  // As before: the writer is told it is held, and it goes.
  assert.equal(r3.automod?.action, 'hold');
  assert.equal((await held).id, r3.id);
  await settle();
  assert.deepEqual(r.children(r2.id), [], 'out of sight');
  assert.equal(r.held[0]?.message.depth, 3);
  await assert.rejects(c.send('blocked words: kill yourself', { thread: r2.id }), /^Error: blocked by the automod/);
  const shown = r.next((e: ChatEvent) => (e.type === 'message' && e.message.id === r3.id ? e.message : undefined), 2000);
  o.approve(r3.id);
  assert.equal((await shown).depth, 3);
  assert.deepEqual(r.children(r2.id).map((m) => m.id), [r3.id]);
  assert.equal(r.held.length, 0);
});

test("a reply held a level up keeps its own replies waiting, and they come with it", async () => {
  const { o, c, r, settle } = await feed();
  const p = await o.send('The post');
  await settle();
  const c1 = await c.send('you are a stupid bitch', { thread: p.id });
  await settle();
  // The writer replies under their own held comment; the others hold the comment, so the reply waits.
  const r2 = await c.send('and a reply', { thread: c1.id });
  await settle();
  assert.equal(r.childCount(c1.id), 0);
  assert.ok(!r.messages.some((m) => m.id === r2.id));
  o.approve(c1.id);
  await settle();
  assert.deepEqual(r.children(c1.id).map((m) => m.id), [r2.id]);
});

test('deleting a comment leaves its replies under a placeholder', async () => {
  const { o, c, r, settle } = await feed();
  const p = await o.send('The post');
  await settle();
  const c1 = await c.send('a comment', { thread: p.id });
  const lone = await c.send('a lone comment', { thread: p.id });
  await settle();
  const r2 = await o.send('a reply', { thread: c1.id });
  await settle();
  c.delete(c1.id);
  c.delete(lone.id);
  await settle();
  for (const chat of [o, r]) {
    const t = chat.tree(p.id)!;
    assert.deepEqual(t.children.map((n) => [n.id, n.message === null]), [[c1.id, true]]);
    assert.equal(t.children[0]!.children[0]!.id, r2.id);
    assert.equal(chat.childCount(c1.id), 1);
  }
  // A placeholder may still be answered.
  const r2b = await c.send('still here', { thread: c1.id });
  assert.equal(r2b.depth, 2);
});

test('a comment with replies edited into what the automod holds, then let through, is in the tree once', async () => {
  const { o, c, r, settle } = await feed();
  const p = await o.send('The post');
  await settle();
  const c1 = await c.send('a comment', { thread: p.id });
  await settle();
  await o.send('a reply', { thread: c1.id });
  await settle();
  c.edit(c1.id, 'you are a stupid bitch');
  await settle();
  assert.equal(r.tree(p.id)!.children[0]!.message, null, 'held: its reply stays, under a placeholder');
  o.approve(c1.id);
  await settle();
  const t = r.tree(p.id)!;
  assert.deepEqual(t.children.map((n) => [n.id, n.message?.text]), [[c1.id, 'you are a stupid bitch']]);
  assert.equal(t.children[0]!.children.length, 1);
});

test('reactions: signed, once a person an emoji, taken back, and handed to a newcomer', async () => {
  const { o, c, r, hub, space, settle } = await feed();
  const p = await o.send('The post');
  await settle();
  const c1 = await c.send('a comment', { thread: p.id });
  await settle();
  const r2 = await c.send('a reply', { thread: c1.id });
  await settle();
  const heard = o.next((e: ChatEvent) => (e.type === 'reaction' && e.from === r.hub.id ? e : undefined), 2000);
  r.react(r2.id, '👍');
  r.react(r2.id, '👍');
  c.react(r2.id, '👍');
  o.react(p.id, '🎉');
  assert.deepEqual(await heard, { type: 'reaction', id: r2.id, from: r.hub.id, emoji: '👍', on: true });
  await settle();
  assert.deepEqual(o.reactions(r2.id).map((x) => [x.emoji, x.count, x.mine]), [['👍', 2, false]]);
  assert.deepEqual([...r.reactions(r2.id)[0]!.by].sort(), [r.hub.id, c.hub.id].sort());
  assert.equal(r.reactions(r2.id)[0]!.mine, true);
  r.unreact(r2.id, '👍');
  await settle();
  assert.deepEqual(o.reactions(r2.id).map((x) => x.by), [[c.hub.id]]);
  assert.throws(() => r.react(r2.id, 'a b'), /not a reaction/);
  assert.throws(() => r.react('nothing', '👍'), /no such message/);
  for (let i = 0; i < 20; i++) r.react(c1.id, `e${i}`);
  assert.throws(() => r.react(c1.id, 'e20'), /too many/);
  // A newcomer is handed the messages, then their reactions, each by its own signature.
  const late = await SpaceChat.open(hub(Keys.generate()), space, 'Late');
  await settle();
  await settle();
  assert.deepEqual(late.tree(p.id)!.children[0]!.children.map((n) => n.id), [r2.id]);
  assert.deepEqual(late.reactions(r2.id).map((x) => [x.emoji, x.by]), [['👍', [c.hub.id]]]);
  assert.deepEqual(late.reactions(p.id).map((x) => x.emoji), ['🎉']);
  assert.equal(late.reactions(c1.id).length, 20);
});

test("a reply under a comment wakes the comment's writer, not the post's", async () => {
  const { parentOf } = await import('../src/push.ts');
  assert.equal(parentOf({ replyTo: null, thread: 'p', parent: 'c1' }), 'c1');
  assert.equal(parentOf({ replyTo: null, thread: 'p', parent: 'p' }), 'p');
  assert.equal(parentOf({ replyTo: 'q', thread: 'p', parent: 'c1' }), 'q', 'a quoted reply wakes whom it quotes');
  assert.equal(parentOf({ replyTo: null, thread: null, parent: null }), null);
});
