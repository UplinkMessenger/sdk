// Writes vectors/pins.json: `node vectors/pins.ts > vectors/pins.json` (Node 24 or later). Every key is fixed and
// signatures are deterministic (RFC 6979), so the file comes out the same each time.
import { Keys, Role, Roster, Space, signPacket, stringify } from '../js/src/index.ts';

const owner = Keys.fromHex('a1'.repeat(32));
const mod = Keys.fromHex('d4'.repeat(32));
const member = Keys.fromHex('b2'.repeat(32));
const other = Keys.fromHex('e5'.repeat(32));
const space = new Space({ seed: '9a'.repeat(32), name: 'Pins', owner: owner.publicHex, kind: 'text' });
const room = space.chatRoom;
const T = 1_765_000_000_000;

// The owner names `mod` a moderator (who may manage messages), then, in a later epoch, a member again.
const first = Roster.firstIn(owner.publicHex, space.kind, room).nextBy(owner.id);
first.assigned.set(mod.id, Role.MODERATOR);
const r1 = first.signedBy(owner);
const again = r1.nextBy(owner.id);
again.assigned.set(mod.id, Role.MEMBER);
const r2 = again.signedBy(owner);

const packets: { about: string; from: string; text: string }[] = [];
const checks: Record<string, unknown>[] = [];
const say = (about: string, keys: Keys, kind: string, fields: Record<string, unknown>) =>
  packets.push({ about, from: keys.id, text: signPacket(keys, room, kind, fields) });
const unsigned = (about: string, keys: Keys, fields: Record<string, unknown>) =>
  packets.push({ about, from: keys.id, text: stringify(fields) });
const msg = (id: string, at: number, x: string, more: Record<string, unknown> = {}) => ({ id, x, at: T + at, n: 'Someone', ...more });
const check = (c: Record<string, unknown>) => checks.push({ after: packets.length - 1, ...c });

say('a post by a member', member, 'msg', msg('p', 1000, 'The post'));
say('a post sent with comments off (`nc`)', member, 'msg', msg('q', 1500, 'No comments', { nc: true }));
say('pins from one the roster held doesn\'t let pin yet: kept, not counted', mod, 'pins', { ids: ['q', 'p'], at: T + 2000 });
say('pins from a member: never counted', member, 'pins', { ids: ['p'], at: T + 2100 });
check({ about: 'nobody who may pin has pinned', pins: [] });

packets.push({ about: 'the roster naming `mod` a moderator', from: owner.id, text: stringify({ t: 'roster', r: r1.toJson() }) });
say("the owner's pins, older than the moderator's", owner, 'pins', { ids: ['p'], at: T + 1900 });
check({ about: "the moderator's list counts now, the newest from one who may pin", pins: ['q', 'p'] });

say('a comment under the post sent with comments off: set aside', member, 'msg', msg('c1', 3000, 'first', { th: 'q' }));
say('a switch from one who is neither its writer nor above them: not counted', other, 'cmts', { id: 'q', on: true, at: T + 3500 });
say("the moderator turns q's comments on", mod, 'cmts', { id: 'q', on: true, at: T + 4000 });
say('a comment after that: shown', other, 'msg', msg('c2', 4500, 'second', { th: 'q' }));
check({ about: 'comments on q are on from the switch: c1, written before it, stays aside', shown: ['c2'], hidden: ['c1'], open: { q: true } });

say('a comment on p', member, 'msg', msg('c3', 5000, 'on p', { th: 'p' }));
say('a reply under it, written after the switch that follows', other, 'msg', msg('r3', 5200, 'reply', { th: 'p', pa: 'c3' }));
say("the owner turns p's comments off, after c3 and before r3: r3 is taken out of sight", owner, 'cmts', { id: 'p', on: false, at: T + 5100 });
say('the moderator turns them on again', mod, 'cmts', { id: 'p', on: true, at: T + 5300 });
say('a reply after that: shown', other, 'msg', msg('r4', 5400, 'reply again', { th: 'p', pa: 'c3' }));
say('a comment with `nc`: passed over, as `nc` is only a post\'s', owner, 'msg', msg('c5', 5050, 'from the owner', { th: 'p', nc: true }));
check({ about: 'r3 was written while they were off', shown: ['c3', 'r4', 'c5'], hidden: ['r3'], open: { p: true } });

unsigned('an unsigned switch: not read', owner, { t: 'cmts', id: 'p', on: false, at: T + 6000 });
say('a switch whose `on` is not true or false: not read', owner, 'cmts', { id: 'p', on: 1, at: T + 6000 });
say('a switch with no id: not read', owner, 'cmts', { id: '', on: false, at: T + 6000 });
say('a pin list naming an id twice: not read', owner, 'pins', { ids: ['p', 'p'], at: T + 9000 });
say('a pin list of 21: not read', owner, 'pins', { ids: Array.from({ length: 21 }, (_, i) => `m${i}`), at: T + 9000 });
say('a pin list whose id is no string: not read', owner, 'pins', { ids: ['p', 7], at: T + 9000 });
unsigned('an unsigned pin list: not read', owner, { t: 'pins', ids: ['q'], at: T + 9000 });
check({ about: 'none of those changed anything', pins: ['q', 'p'], open: { p: true, q: true } });

say("the owner's newer list", owner, 'pins', { ids: ['p', 'q'], at: T + 7000 });
say("the moderator's newer still, naming a message the reader doesn't hold", mod, 'pins', { ids: ['c2', 'zz'], at: T + 8000 });
check({ about: 'the newest from one who may pin, ids not held among them', pins: ['c2', 'zz'] });

packets.push({ about: 'a roster of a later epoch: `mod` is a member again', from: owner.id, text: stringify({ t: 'roster', r: r2.toJson() }) });
check({
  about: "the moderator's pins and switches count no longer: the owner's list, q's `nc` and p's off switch again",
  pins: ['p', 'q'],
  shown: ['p', 'q', 'c3', 'c5'],
  hidden: ['c1', 'c2', 'r3', 'r4'],
  open: { p: false, q: false },
});

console.log(JSON.stringify({
  about:
    'Pinned messages and comments turned off (PROTOCOL.md). A reader whose name is none of these, in `link`, hears ' +
    '`packets` in order, each sent by `from` (sealed with the space\'s key). After the packet at index `after` of each ' +
    'of `checks`, it holds: `pins`, the pinned ids in order; `shown`, messages it shows; `hidden`, messages it doesn\'t ' +
    "show; `open`, whether comments on each post are on. `noComments` is each message's `nc` as read.",
  link: space.link,
  keys: { owner: owner.id, mod: mod.id, member: member.id, other: other.id },
  packets,
  checks,
  noComments: { q: true, p: false, c5: false },
}, null, 2));
