// Writes vectors/moderation.json: `node vectors/moderation.ts > vectors/moderation.json` (Node 24 or later). Every key is
// fixed and signatures are deterministic (RFC 6979), so the file comes out the same each time, but for `reports.sealed`
// (sealing draws a nonce): readers only open it.
import {
  Keys, Role, Roster, Space, TIMEOUT_FOREVER, byScalars, evidenceOf, mayBanBy, mayDeleteBy, mayHideBy, mayRemoveBy, maySetRoleBy,
  mayTimeoutBy, openReport, reportOf, sealReport, signPacket, stringify, toHex, verifyEvidence,
} from '../js/src/index.ts';

const owner = Keys.fromHex('a1'.repeat(32));
const admin = Keys.fromHex('f6'.repeat(32));
const mod = Keys.fromHex('d4'.repeat(32));
const mod2 = Keys.fromHex('c3'.repeat(32));
const member = Keys.fromHex('b2'.repeat(32));
const other = Keys.fromHex('e5'.repeat(32));
const spammer = Keys.fromHex('97'.repeat(32));
const space = new Space({ seed: '5c'.repeat(32), name: 'Moderation', owner: owner.publicHex, kind: 'text' });
const room = space.chatRoom;
const T = 1_765_000_000_000;

// The owner names `admin` an admin and `mod` and `mod2` moderators (who may ban, in a new roster); later, in a new
// epoch, `mod` a member again.
const first = Roster.firstIn(owner.publicHex, space.kind, room).nextBy(owner.id);
first.grantAdmin(owner, admin.id);
first.assigned.set(mod.id, Role.MODERATOR);
first.assigned.set(mod2.id, Role.MODERATOR);
const r1 = first.signedBy(owner);
const again = r1.nextBy(owner.id);
again.assigned.set(mod.id, Role.MEMBER);
const r2 = again.signedBy(owner);

const packets: { about: string; from: string; text: string }[] = [];
const checks: Record<string, unknown>[] = [];
const say = (about: string, keys: Keys, kind: string, fields: Record<string, unknown>) => {
  const text = signPacket(keys, room, kind, fields);
  packets.push({ about, from: keys.id, text });
  return text;
};
const msg = (id: string, at: number, x: string, more: Record<string, unknown> = {}) => ({ id, x, at: T + at, n: 'Someone', ...more });
const check = (c: Record<string, unknown>) => checks.push({ after: packets.length - 1, ...c });

// --- hide ---------------------------------------------------------------------------------------------------------------
const p1 = say('a post by a member', member, 'msg', msg('p1', 1000, 'hello'));
say('a post by another', other, 'msg', msg('p2', 1100, 'hi there'));
say("the moderator hides p1, heard before the roster that makes them one: kept, not counted", mod, 'hide', { id: 'p1', on: true, at: T + 1200 });
check({ about: 'nobody who may hide has hidden anything', shown: ['p1', 'p2'], held: [] });
packets.push({ about: 'the roster: an admin and two moderators', from: owner.id, text: stringify({ t: 'roster', r: r1.toJson() }) });
check({ about: "the moderator's hide counts now: p1 is held for review", shown: ['p2'], hidden: ['p1'], held: ['p1'] });
say('a comment under p1 while it is held: it waits for it', other, 'msg', msg('c1', 1300, 'a comment', { th: 'p1' }));
check({ about: 'c1 waits', hidden: ['p1', 'c1'], held: ['p1'] });
say('the other moderator shows p1 again, later', mod2, 'hide', { id: 'p1', on: false, at: T + 1250 });
check({ about: 'the newest hide that counts is off: p1 is shown again, and c1 with it', shown: ['p1', 'p2', 'c1'], held: [] });
say("p1's own writer hides it: never counted", member, 'hide', { id: 'p1', on: true, at: T + 1400 });
say('a hide whose `on` is not true or false: not read', mod, 'hide', { id: 'p1', on: 1, at: T + 1500 });
say('a hide with no id: not read', mod, 'hide', { id: '', on: true, at: T + 1500 });
check({ about: 'none of those changed anything', shown: ['p1', 'p2', 'c1'], held: [] });
const hideP2 = say('a moderator hides p2', mod, 'hide', { id: 'p2', on: true, at: T + 1500 });
const showP2 = say('and the other shows it, as late: the packet whose text sorts last wins', mod2, 'hide', { id: 'p2', on: false, at: T + 1500 });
const p2Held = byScalars(hideP2, showP2) > 0;
check({ about: 'p2 as the packet that sorts last says', ...(p2Held ? { hidden: ['p2'], held: ['p2'] } : { shown: ['p2'], held: [] }) });
const p3 = say('a post by a moderator', mod, 'msg', msg('p3', 1600, 'from a moderator'));
say('the other moderator hides it: not above its writer, not counted', mod2, 'hide', { id: 'p3', on: true, at: T + 1700 });
check({ about: 'p3 is shown', shown: ['p3'] });
say('the admin hides p3', admin, 'hide', { id: 'p3', on: true, at: T + 1800 });
check({ about: 'p3 is held', hidden: ['p3'], held: p2Held ? ['p2', 'p3'] : ['p3'] });
say('the admin deletes p3: a deletion wins', admin, 'del', { id: 'p3' });
check({ about: 'p3 is gone, held or not', hidden: ['p3'], held: p2Held ? ['p2'] : [] });

// --- timeouts -----------------------------------------------------------------------------------------------------------
say('a moderator times the member out, everywhere, from T+2000 to T+3000', mod, 'tmo', { mb: member.id, u: T + 3000, at: T + 2000, rs: 'cool off' });
say('the member writes while timed out: not taken', member, 'msg', msg('m1', 2500, 'still here'));
say('and reacts while timed out: not taken', member, 'react', { id: 'p2', e: '👍', on: true, at: T + 2550 });
say('and after it ended: taken', member, 'msg', msg('m2', 3500, 'back'));
check({ about: 'm1 is out, m2 in; no reaction on p2', shown: ['m2'], hidden: ['m1'], reactions: { p2: 0 } });
say('a moderator times another out in one channel only', mod, 'tmo', { mb: other.id, ch: 'c1', u: T + 9000, at: T + 2000 });
say('who writes in the group room meanwhile: taken', other, 'msg', msg('o1', 2500, 'in the group room'));
say('the other moderator times the first out: as high, not counted', mod2, 'tmo', { mb: mod.id, u: T + 9000, at: T + 2000 });
say('the member times themselves out: not counted', member, 'tmo', { mb: member.id, u: T + 9000, at: T + 4000 });
say('who writes meanwhile: taken', mod, 'msg', msg('d1', 2100, 'a moderator writes'));
check({ about: 'o1 and d1 are taken', shown: ['o1', 'd1'] });
say('the moderator times the member out again, from T+3600 to T+5000', mod, 'tmo', { mb: member.id, u: T + 5000, at: T + 3600 });
say('the member writes at T+3700: not taken', member, 'msg', msg('m3', 3700, 'again'));
say('the moderator lifts it early, at T+3800 (`u` 0)', mod, 'tmo', { mb: member.id, u: 0, at: T + 3800 });
say('the member writes at T+3900: taken', member, 'msg', msg('m4', 3900, 'free'));
check({ about: 'what was said during it stays out: m3; m4 is in', shown: ['m2', 'm4'], hidden: ['m1', 'm3'] });
say('the owner times another out until it is lifted', owner, 'tmo', { mb: other.id, u: TIMEOUT_FOREVER, at: T + 4000 });
say('who writes much later: not taken', other, 'msg', msg('o2', 900_000, 'later'));
say('a timeout that ends before it starts: not read', owner, 'tmo', { mb: spammer.id, u: T + 5000, at: T + 6000 });
say('a timeout naming no member: not read', owner, 'tmo', { mb: 'someone', u: T + 7000, at: T + 6000 });
say('a timeout with a bad channel id: not read', owner, 'tmo', { mb: spammer.id, ch: 'Not A Channel', u: T + 7000, at: T + 6000 });
say('who those would time out writes: taken', spammer, 'msg', msg('s0', 6500, 'unaffected'));
check({ about: 'o2 is out; s0 is in', shown: ['s0'], hidden: ['o2'] });

// --- bans ---------------------------------------------------------------------------------------------------------------
say('the spammer writes', spammer, 'msg', msg('s1', 7000, 'buy now'));
say('a moderator bans them with a `ban` packet', mod, 'ban', { mb: spammer.id, on: true, at: T + 7100, rs: 'spam' });
say('they write again: not taken, as from one the roster bans', spammer, 'msg', msg('s2', 7200, 'buy again'));
say('a member bans a moderator: not counted', member, 'ban', { mb: mod2.id, on: true, at: T + 7150 });
say('a moderator bans the admin: not above them, not counted', mod2, 'ban', { mb: admin.id, on: true, at: T + 7150 });
check({ about: 'the spammer is banned; s1, said before, stays', banned: [spammer.id], shown: ['s1'], hidden: ['s2'] });
say('the other moderator lifts the ban', mod2, 'ban', { mb: spammer.id, on: false, at: T + 7300 });
say('they write again: taken', spammer, 'msg', msg('s3', 7400, 'sorry'));
check({ about: 'the ban is lifted', banned: [], shown: ['s1', 's3'], hidden: ['s2'] });

// --- where reports go ---------------------------------------------------------------------------------------------------
check({ about: "none said: the owner's key", reportKeys: [owner.publicHex] });
say('a moderator says where reports go: not counted', mod, 'rkeys', { ks: [mod.publicHex], at: T + 8000 });
say('the admin does', admin, 'rkeys', { ks: [admin.publicHex, mod2.publicHex], at: T + 8100 });
say('a list naming a key twice: not read', owner, 'rkeys', { ks: [owner.publicHex, owner.publicHex], at: T + 8200 });
check({ about: "the admin's list", reportKeys: [admin.publicHex, mod2.publicHex] });

// --- a roster that takes the moderator's role away ----------------------------------------------------------------------
say('the moderator hides p2 again', mod, 'hide', { id: 'p2', on: true, at: T + 9000 });
say('and bans the spammer again', mod, 'ban', { mb: spammer.id, on: true, at: T + 9100 });
check({ about: 'p2 held, the spammer banned', hidden: ['p2'], held: ['p2'], banned: [spammer.id] });
packets.push({ about: 'a roster of a later epoch: `mod` is a member again', from: owner.id, text: stringify({ t: 'roster', r: r2.toJson() }) });
check({
  about: "the moderator's hides, timeouts and bans count no longer: p2 shown, m1 and m3 taken, the spammer not banned",
  shown: ['p2', 'm1', 'm3', 'm4'],
  held: [],
  banned: [],
  // The other's timeout is the owner's: it still counts.
  hidden: ['o2'],
});

// --- who may (3.1): by roster r1 with the spammer a banned moderator -----------------------------------------------------
const banning = r1.nextBy(owner.id);
banning.assigned.set(spammer.id, Role.MODERATOR);
banning.banned.add(spammer.id);
const rb = banning.signedBy(owner);
const people = { owner, admin, mod, mod2, member, spammer };
const scalars = { owner: 'a1', admin: 'f6', mod: 'd4', mod2: 'c3', member: 'b2', spammer: '97' };
const may: Record<string, unknown>[] = [];
for (const [an, a] of Object.entries(people)) {
  for (const [tn, t] of Object.entries(people)) {
    may.push({
      actor: an,
      target: tn,
      delete: mayDeleteBy(rb, a.id, t.id),
      hide: mayHideBy(rb, a.id, t.id),
      timeout: mayTimeoutBy(rb, a.id, t.id),
      ban: mayBanBy(rb, a.id, t.id),
      remove: mayRemoveBy(rb, a.id, t.id),
      setRole: Object.fromEntries(['admin', 'moderator', 'member'].map((role) => [role, maySetRoleBy(rb, a.id, t.id, role)])),
    });
  }
}

// --- evidence and reports -----------------------------------------------------------------------------------------------
const edit = signPacket(member, room, 'edit', { id: 'p1', x: 'hello, edited', ed: T + 1100 });
const ev = evidenceOf({ packet: p1, editPacket: edit })!;
const foreignEdit = signPacket(other, room, 'edit', { id: 'p1', x: 'words put in their mouth', ed: T + 1100 });
const evidence = [
  { about: 'a message alone', text: evidenceOf({ packet: p3, editPacket: null }), room, reads: verifyEvidence(evidenceOf({ packet: p3, editPacket: null })!, room) },
  { about: 'a message and its latest edit', text: ev, room, reads: verifyEvidence(ev, room) },
  { about: 'its words changed', text: ev.replace('hello, edited', 'hello, altered'), room, reads: null },
  { about: 'in another room', text: ev, room: 'cd'.repeat(16), reads: null },
  { about: 'an edit by someone else', text: stringify([p1, foreignEdit]), room, reads: null },
  { about: 'not a list', text: stringify(p1), room, reads: null },
];
const report = { t: 'report', rm: room, tg: { m: 'p1' }, r: 'scam', nt: 'asks for money', ev, at: T + 10_000 };
const sealed = sealReport(member, owner.publicHex, report);
const opened = openReport(owner, member.id, sealed);
if (!opened || openReport(admin, member.id, sealed) !== null) throw new Error('a report opens for its key alone');
const reads = [
  { about: 'a report of a message', json: report, reads: true, reason: 'scam' },
  { about: 'a report of a member, in a channel', json: { t: 'report', rm: room, ch: 'c1', tg: { u: other.id }, r: 'abuse', at: T }, reads: true, reason: 'abuse' },
  { about: 'a reason not known: read as other', json: { t: 'report', rm: room, tg: { u: other.id }, r: 'rude', at: T }, reads: true, reason: 'other' },
  { about: 'both a message and a member: not read', json: { t: 'report', rm: room, tg: { m: 'p1', u: other.id }, r: 'spam', at: T }, reads: false },
  { about: 'no target: not read', json: { t: 'report', rm: room, r: 'spam', at: T }, reads: false },
  { about: 'no room: not read', json: { t: 'report', tg: { m: 'p1' }, r: 'spam', at: T }, reads: false },
  { about: 'a bad channel id: not read', json: { t: 'report', rm: room, ch: 'C 1', tg: { m: 'p1' }, r: 'spam', at: T }, reads: false },
  { about: 'no time: not read', json: { t: 'report', rm: room, tg: { m: 'p1' }, r: 'spam' }, reads: false },
];
for (const r of reads) if ((reportOf(r.json, member.id, member.publicHex) !== null) !== r.reads) throw new Error(r.about);

console.log(JSON.stringify({
  about:
    'Moderation (PROTOCOL.md): hiding for review, timeouts, `ban` packets, where reports go, who may, evidence and ' +
    'reports. A reader whose name is none of these, in `link`, hears `packets` in order, each sent by `from` (sealed ' +
    "with the space's key). After the packet at index `after` of each of `checks`, it holds: `shown`, messages it " +
    "shows; `hidden`, messages it doesn't show; `held`, the ids held for review, in any order; `banned`, everyone " +
    'banned, sorted; `reportKeys`, the keys reports go to, in order; `reactions`, how many reactions each message has. ' +
    '`may` is who may do what to whom by `mayRoster` (believed for `link`). `evidence` is what checks out (`reads`, or ' +
    'null) in `room`. `reports.sealed` (hex) opens for `owner` from `member` to `reports.opened`, and for nobody else; ' +
    "`reports.reads` are report JSON with whether it is read, and its reason as read.",
  link: space.link,
  keys: Object.fromEntries(Object.entries(people).map(([n, k]) => [n, { id: k.id, key: k.publicHex, scalar: scalars[n as keyof typeof scalars].repeat(32) }])),
  packets,
  checks,
  mayRoster: JSON.parse(stringify(rb.toJson())),
  may,
  evidence,
  reports: { sealed: toHex(sealed), opened, reads },
}, null, 2));
