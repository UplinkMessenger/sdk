// Writes vectors/threads.json: `node vectors/threads.ts > vectors/threads.json` (Node 24 or later). Every key is fixed
// and signatures are deterministic (RFC 6979), so the file comes out the same each time.
import { Keys, Role, Roster, Space, signPacket, stringify } from '../js/src/index.ts';

const owner = Keys.fromHex('a1'.repeat(32));
const member = Keys.fromHex('b2'.repeat(32));
const commenter = Keys.fromHex('c3'.repeat(32));
const space = new Space({ seed: '5e'.repeat(32), name: 'Threads', owner: owner.publicHex, kind: 'text' });
const room = space.chatRoom;
const T = 1_765_000_000_000;

// The owner's roster: newcomers may comment, not post; `member` may post.
const roster = Roster.firstIn(owner.publicHex, space.kind, room).nextBy(owner.id);
roster.roles.push(new Role({ id: 'commenter', name: 'Commenter', rank: 5, perms: ['invite', 'comment'] }));
roster.newcomer = 'commenter';
roster.assigned.set(member.id, Role.MEMBER);
const signed = roster.signedBy(owner);

const packets: { about: string; from: string; text: string }[] = [];
const say = (about: string, keys: Keys, kind: string, fields: Record<string, unknown>) =>
  packets.push({ about, from: keys.id, text: signPacket(keys, room, kind, fields) });
const msg = (id: string, at: number, x: string, more: Record<string, unknown> = {}) => ({ id, x, at: T + at, n: 'Someone', ...more });

packets.push({ about: 'the roster', from: owner.id, text: stringify({ t: 'roster', r: signed.toJson() }) });
say('a post', owner, 'msg', msg('p', 1000, 'The post'));
say('a reply to a reply, before what it answers: waits', commenter, 'msg', msg('r3', 4000, 'depth 3', { th: 'p', pa: 'r2' }));
say('one deeper, before that: waits, then is dropped', member, 'msg', msg('d4', 5000, 'depth 4', { th: 'p', pa: 'r3' }));
say('a reaction to a reply not shown yet: kept for it', commenter, 'react', { id: 'r3', e: '🎉', on: true, at: T + 9000 });
say('a reply, before its comment: waits', commenter, 'msg', msg('r2', 3000, 'depth 2', { th: 'p', pa: 'c1' }));
say('the comment: it, its reply and the reply to that are shown', member, 'msg', msg('c1', 2000, 'depth 1', { th: 'p' }));
say('a comment from the comment-only, written at the same time as c1: before it, by id', commenter, 'msg', msg('c0', 2000, 'depth 1 too', { th: 'p' }));
say("the owner's reply under c1", owner, 'msg', msg('r2b', 3000, 'depth 2 too', { th: 'p', pa: 'c1' }));
say('a `pa` equal to its `th`: a comment', commenter, 'msg', msg('c2', 6000, 'a comment', { th: 'p', pa: 'p' }));
say('a `pa` that is no id: a comment', commenter, 'msg', msg('c3', 6500, 'a comment', { th: 'p', pa: 7 }));
say('another post', owner, 'msg', msg('q', 1500, 'Another post'));
say('a `pa` naming a post that is not its `th`: dropped', commenter, 'msg', msg('x1', 7000, 'wrong post', { th: 'p', pa: 'q' }));
say("a `pa` under another post than its `th`: dropped", commenter, 'msg', msg('x2', 7000, 'wrong thread', { th: 'q', pa: 'c1' }));
say('a `th` naming a comment, no `pa`: dropped, as ever', commenter, 'msg', msg('x3', 7000, 'under a comment', { th: 'c1' }));
say('a post from the comment-only: refused', commenter, 'msg', msg('x4', 7000, 'my own post'));
say('a reply to depth 3 from the owner: dropped too', owner, 'msg', msg('d4b', 8000, 'depth 4', { th: 'p', pa: 'r3' }));
say('the comment-only replies to c0, under p', commenter, 'msg', msg('r2c', 8000, 'depth 2, comment-only', { th: 'p', pa: 'c0' }));
say('and deleting c1, its writer: a placeholder stays, its replies under it', member, 'del', { id: 'c1' });
say('deleting c3, with nothing under it: gone', commenter, 'del', { id: 'c3' });

say('a thumbs up', member, 'react', { id: 'p', e: '👍', on: true, at: T + 10_000 });
say('the same said again', member, 'react', { id: 'p', e: '👍', on: true, at: T + 10_000 });
say('another, later: still one', member, 'react', { id: 'p', e: '👍', on: true, at: T + 10_500 });
say('a thumbs up from the comment-only', commenter, 'react', { id: 'p', e: '👍', on: true, at: T + 11_000 });
say('a heart from the owner', owner, 'react', { id: 'p', e: '❤️', on: true, at: T + 9_500 });
say('the comment-only takes theirs back', commenter, 'react', { id: 'p', e: '👍', on: false, at: T + 12_000 });
say('an older add of it, said again: passed over', commenter, 'react', { id: 'p', e: '👍', on: true, at: T + 11_500 });
say('a flag (tags)', owner, 'react', { id: 'c0', e: '🏴󠁧󠁢󠁳󠁣󠁴󠁿', on: true, at: T + 13_000 });
say('a family (joiners)', commenter, 'react', { id: 'c0', e: '👨‍👩‍👧', on: true, at: T + 13_000 });
say('white space: no reaction', member, 'react', { id: 'c0', e: 'a b', on: true, at: T + 13_000 });
say('too long: no reaction', member, 'react', { id: 'c0', e: 'x'.repeat(17), on: true, at: T + 13_000 });
say('not trimmed: no reaction', member, 'react', { id: 'c0', e: ' x', on: true, at: T + 13_000 });
say('`on` not true or false: no reaction', member, 'react', { id: 'c0', e: 'x', on: 1, at: T + 13_000 });
for (let i = 0; i < 21; i++) say(`one person's emoji ${i + 1} on one message`, member, 'react', { id: 'q', e: `e${i}`, on: true, at: T + 14_000 + i });
packets.push({
  about: 'unsigned: no reaction',
  from: member.id,
  text: stringify({ t: 'react', id: 'q', e: 'u', on: true, at: T + 15_000 }),
});

console.log(JSON.stringify({
  about:
    'Comments three levels deep and reactions (PROTOCOL.md, Threads and Reactions). A reader whose name is none of these, ' +
    'in `link`, hears `packets` in order, each sent by `from` (sealed with the space\'s key; a roster first). It then ' +
    'holds `tree` (the post p: each node its id, depth, whether deleted, and children oldest first by `at` then id), ' +
    'shows none of `dropped`, counts `children` right under each id, and tallies `reactions` (most first, then the ' +
    'emoji first used first; each emoji with who reacted, first first).',
  link: space.link,
  keys: { owner: owner.id, member: member.id, commenter: commenter.id },
  packets,
  tree: {
    id: 'p', depth: 0, deleted: false, children: [
      { id: 'c0', depth: 1, deleted: false, children: [{ id: 'r2c', depth: 2, deleted: false, children: [] }] },
      {
        id: 'c1', depth: 1, deleted: true, children: [
          { id: 'r2', depth: 2, deleted: false, children: [{ id: 'r3', depth: 3, deleted: false, children: [] }] },
          { id: 'r2b', depth: 2, deleted: false, children: [] },
        ],
      },
      { id: 'c2', depth: 1, deleted: false, children: [] },
    ],
  },
  dropped: ['d4', 'd4b', 'x1', 'x2', 'x3', 'x4', 'c1', 'c3'],
  children: { p: 2, c0: 1, c1: 2, r2: 1, r3: 0, q: 0, c3: 0 },
  replies: { p: 6, c1: 3, c0: 1 },
  reactions: {
    p: [{ emoji: '❤️', by: [owner.id] }, { emoji: '👍', by: [member.id] }],
    c0: [{ emoji: '🏴󠁧󠁢󠁳󠁣󠁴󠁿', by: [owner.id] }, { emoji: '👨‍👩‍👧', by: [commenter.id] }],
    r3: [{ emoji: '🎉', by: [commenter.id] }],
    q: Array.from({ length: 20 }, (_, i) => ({ emoji: `e${i}`, by: [member.id] })),
  },
}, null, 2));
