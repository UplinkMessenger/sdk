// Writes vectors/groups.json: `node vectors/groups.ts > vectors/groups.json` (Node 24 or later). Every key is fixed and
// signatures are deterministic (RFC 6979), so the file comes out the same each time.
import {
  Keys, Role, Roster, Space, channelEpochKey, channelRoom, channelSeed, fromHex, membersBase, signPacket, stringify, toHex,
} from '../js/src/index.ts';

const owner = Keys.fromHex('a1'.repeat(32));
const mod = Keys.fromHex('d4'.repeat(32));
const member = Keys.fromHex('b2'.repeat(32));
const other = Keys.fromHex('e5'.repeat(32));
const group = new Space({ seed: '7c'.repeat(32), name: 'A group', owner: owner.publicHex, kind: 'text' });
const room = group.chatRoom;
const T = 1_765_000_000_000;
const CHANNELS = ['general', 'qa', 'news'];

// --- what is made from the seeds --------------------------------------------------------------------------------------

const made = (s: Space) => ({ chatRoom: s.chatRoom, chatToken: s.chatToken, key: toHex(s.key), room: s.room, token: s.token });
const membersGroup = new Space({ seed: 'c3'.repeat(32), name: 'Members', owner: owner.publicHex, kind: 'text', membersOnly: true });
const groupKey = 'ee'.repeat(32);
const derived = {
  group: { seed: group.seed, ...made(group) },
  channels: Object.fromEntries(
    CHANNELS.map((id) => [id, { seed: channelSeed(group.seed, id), ...made(Space.channel(group, id)), roomFrom: channelRoom(room, id) }]),
  ),
  membersOnly: {
    seed: membersGroup.seed,
    owner: owner.publicHex,
    base: membersBase(membersGroup.seed),
    chatRoom: membersGroup.chatRoom,
    channel: 'general',
    channelRoom: Space.channel(membersGroup, 'general').chatRoom,
    join: Space.channel(membersGroup, 'general').membersJoin,
    groupEpochKey: groupKey,
    channelEpochKey: toHex(channelEpochKey(fromHex(groupKey), 'general')),
  },
};

// --- rosters: `mod` a moderator; one bound to a channel's own room (never believed); then `member` a moderator too -----

const first = Roster.firstIn(owner.publicHex, group.kind, room).nextBy(owner.id);
first.assigned.set(mod.id, Role.MODERATOR);
const r1 = first.signedBy(owner);
const wrong = Roster.firstIn(owner.publicHex, group.kind, channelRoom(room, 'qa')).nextBy(owner.id);
wrong.assigned.set(member.id, Role.MODERATOR);
wrong.assigned.set(mod.id, Role.MODERATOR);
const rChannel = wrong.signedBy(owner);
const next = r1.nextBy(owner.id);
next.assigned.set(member.id, Role.MODERATOR);
const r2 = next.signedBy(owner);

// --- packets -----------------------------------------------------------------------------------------------------------

const packets: { about: string; in: string; from: string; text: string }[] = [];
const checks: Record<string, unknown>[] = [];
const roomOf = (where: string) => (where === 'group' ? room : channelRoom(room, where));
const say = (about: string, where: string, keys: Keys, kind: string, fields: Record<string, unknown>) =>
  packets.push({ about, in: where, from: keys.id, text: signPacket(keys, roomOf(where), kind, fields) });
const plain = (about: string, where: string, keys: Keys, fields: Record<string, unknown>) =>
  packets.push({ about, in: where, from: keys.id, text: stringify(fields) });
const msg = (id: string, at: number, x: string, more: Record<string, unknown> = {}) => ({ id, x, at: T + at, n: 'Someone', ...more });
const check = (c: Record<string, unknown>) => checks.push({ after: packets.length - 1, ...c });
const ch = (id: string, n: string, k: string, more: Record<string, unknown> = {}) => ({ id, n, k, ...more });

say('a list of channels from a member: only the owner\'s is read', 'group', member, 'group', { v: 9, ch: [ch('x', 'X', 'chat')], at: T + 100 });
plain('an unsigned list: not read', 'group', owner, { t: 'group', v: 9, ch: [ch('y', 'Y', 'chat')], at: T + 100 });
check({ about: 'no list yet', in: 'group', channels: [] });

say("the owner's first list", 'group', owner, 'group', {
  v: 1,
  ch: [ch('news', 'News', 'posts', { o: 1, e: '📣', ds: '  What is new  ' }), ch('general', 'General', 'chat')],
  at: T + 1000,
});
say('the same version, earlier: the held one stays', 'group', owner, 'group', { v: 1, ch: [ch('old', 'Old', 'chat')], at: T + 900 });
check({
  about: 'channels by place, then id; `ds` trimmed',
  in: 'group',
  channels: [
    { id: 'general', name: 'General', kind: 'chat', emoji: null, about: null, place: 0, noComments: false },
    { id: 'news', name: 'News', kind: 'posts', emoji: '📣', about: 'What is new', place: 1, noComments: false },
  ],
});

say("the owner's second list: what isn't a channel is passed over", 'group', owner, 'group', {
  v: 2,
  ch: [
    ch('general', 'General', 'chat'),
    ch('general', 'Twice', 'chat'),
    ch('Bad Id', 'Bad', 'chat'),
    ch('blank', '   ', 'chat'),
    ch('long', 'Long kind', 'k'.repeat(17)),
    7,
    ch('qa', 'Questions', 'posts', { nc: true, o: 2 }),
    ch('news', 'News', 'posts', { o: 1, e: 'not an emoji' }),
    ch('later', 'Later', 'announce', { o: 3, nc: 'yes' }),
  ],
  at: T + 2000,
});
say('a list of 51 channels: no list', 'group', owner, 'group', {
  v: 3,
  ch: Array.from({ length: 51 }, (_, i) => ch(`c${i}`, `C${i}`, 'chat')),
  at: T + 3000,
});
check({
  about: 'the second list; a kind a reader doesn\'t know is kept as said',
  in: 'group',
  channels: [
    { id: 'general', name: 'General', kind: 'chat', emoji: null, about: null, place: 0, noComments: false },
    { id: 'news', name: 'News', kind: 'posts', emoji: null, about: null, place: 1, noComments: false },
    { id: 'qa', name: 'Questions', kind: 'posts', emoji: null, about: null, place: 2, noComments: true },
    { id: 'later', name: 'Later', kind: 'announce', emoji: null, about: null, place: 3, noComments: false },
  ],
});

say("a profile from a member: only the owner's is read", 'group', member, 'gprof', { v: 5, n: 'Not theirs', at: T + 100 });
say("the owner's profile", 'group', owner, 'gprof', {
  v: 1,
  n: '  A group  ',
  ds: 'What it is',
  ab: 'Who runs it',
  av: 'https://img.example/a.png',
  bn: 'javascript:alert(1)',
  ln: [
    { k: 'web', u: 'https://example.com' },
    { k: 'x', u: 'http://not-https.example' },
    { k: '', u: 'https://no-kind.example' },
    { k: 'discord', u: 'https://discord.example/abc' },
  ],
  tp: ['Science', ' Science ', '', 'Books', 7, 't'.repeat(40)],
  rq: [owner.publicHex, 'zz', mod.publicHex, owner.publicHex],
  at: T + 1500,
});
check({
  about: 'each field passed over where not as the protocol says',
  in: 'group',
  profile: {
    name: 'A group',
    description: 'What it is',
    about: 'Who runs it',
    avatar: 'https://img.example/a.png',
    banner: null,
    links: [{ kind: 'web', url: 'https://example.com' }, { kind: 'discord', url: 'https://discord.example/abc' }],
    topics: ['Science', 'Books', 't'.repeat(32)],
    requestKeys: [owner.publicHex, mod.publicHex],
  },
});

packets.push({ about: 'the roster naming `mod` a moderator', in: 'group', from: owner.id, text: stringify({ t: 'roster', r: r1.toJson() }) });

// In a channel for posts with comments off: only those who lead the group post; comments wait for a switch.
say('a post by a member, in a channel for posts: not taken', 'qa', member, 'msg', msg('p1', 4000, 'A question?'));
say('a post by the moderator: taken', 'qa', mod, 'msg', msg('p2', 4100, 'Ask here'));
say('a post by the owner: taken', 'qa', owner, 'msg', msg('p3', 4200, 'Welcome'));
say('a comment by a member: comments are off in the channel', 'qa', member, 'msg', msg('c1', 4300, 'Me first', { th: 'p2' }));
check({ about: 'leaders post; comments wait', in: 'qa', shown: ['p2', 'p3'], hidden: ['p1', 'c1'], open: { p2: false, p3: false } });

say('the moderator turns comments on p2 on', 'qa', mod, 'cmts', { id: 'p2', on: true, at: T + 4400 });
say('a comment after that: taken', 'qa', member, 'msg', msg('c2', 4500, 'Now', { th: 'p2' }));
check({ about: 'a switch turns them on, from its time', in: 'qa', shown: ['c2'], hidden: ['c1'], open: { p2: true, p3: false } });

packets.push({ about: "a roster bound to the channel's own room: not believed", in: 'qa', from: owner.id, text: stringify({ t: 'roster', r: rChannel.toJson() }) });
say('so a post by the member is not taken', 'qa', member, 'msg', msg('p4', 4600, 'Still no'));
check({ about: "a channel's roster is the group's", in: 'qa', hidden: ['p4'] });

packets.push({ about: "the group's next roster, said in the channel: `member` a moderator", in: 'qa', from: owner.id, text: stringify({ t: 'roster', r: r2.toJson() }) });
say('a post by the member now: taken', 'qa', member, 'msg', msg('p5', 4700, 'Now I lead'));
check({ about: "the group's roster, wherever it is said", in: 'qa', shown: ['p5'], hidden: ['p4'] });

say('in a channel for chat, a post by anyone who may chat', 'general', other, 'msg', msg('g1', 5000, 'Hello'));
say('and a comment under it', 'general', other, 'msg', msg('g2', 5100, 'Hi', { th: 'g1' }));
say("a list of channels said in a channel's room: not read there", 'general', owner, 'group', { v: 50, ch: [], at: T + 5200 });
check({ about: 'as in any space', in: 'general', shown: ['g1', 'g2'], open: { g1: true } });

say("the owner's third list: comments on in qa, the rest as they were", 'group', owner, 'group', {
  v: 4,
  ch: [ch('general', 'General', 'chat'), ch('qa', 'Questions', 'posts', { o: 2 }), ch('news', 'News', 'posts', { o: 1 })],
  at: T + 6000,
});
check({ about: 'the list turned them on: c1 is taken now, and p3 is open', in: 'qa', shown: ['c1', 'c2'], open: { p2: true, p3: true } });
check({
  about: 'the third list',
  in: 'group',
  channels: [
    { id: 'general', name: 'General', kind: 'chat', emoji: null, about: null, place: 0, noComments: false },
    { id: 'news', name: 'News', kind: 'posts', emoji: null, about: null, place: 1, noComments: false },
    { id: 'qa', name: 'Questions', kind: 'posts', emoji: null, about: null, place: 2, noComments: false },
  ],
});

// --- a profile from its packet alone ----------------------------------------------------------------------------------

const profilePacket = packets.find((p) => p.about === "the owner's profile")!.text;
const outside = [
  { about: "the owner's, checked with the group's room and the owner's key", packet: profilePacket, room, owner: owner.publicHex, ok: true },
  { about: 'checked with another room', packet: profilePacket, room: channelRoom(room, 'qa'), owner: owner.publicHex, ok: false },
  { about: "a member's, checked with the owner's key", packet: packets.find((p) => p.text.includes('Not theirs'))!.text, room, owner: owner.publicHex, ok: false },
];

console.log(JSON.stringify({
  about:
    'Groups and channels, and group profiles (PROTOCOL.md). `derived` is what is made from the seeds: of `link`\'s group, ' +
    'of three of its channels, and of a members-only group, with a channel\'s key of an epoch made from the group\'s. A ' +
    'reader whose name is none of these, in `link`, hears `packets` in order, each sent by `from` in the group\'s room ' +
    '(`in`: `group`) or in a channel\'s, opened from the group when its first packet comes (sealed with that room\'s key). ' +
    'After the packet at index `after` of each of `checks`, the chat named by `in` holds: `channels`, its list; ' +
    '`profile`, its profile; `shown` and `hidden`, messages it shows and doesn\'t; `open`, whether comments on each post ' +
    'are on. Each of `outside` is a profile packet read alone, with a room and an owner\'s key: `ok` says whether it is one.',
  link: group.link,
  keys: { owner: owner.id, mod: mod.id, member: member.id, other: other.id },
  derived,
  packets,
  checks,
  outside,
}, null, 2));
