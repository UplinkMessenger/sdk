// Writes ../vectors/members.json: what every library must reproduce of members-only spaces (PROTOCOL.md, "Members-only
// spaces"), from fixed inputs, so the file is the same each time. `node scripts/members-vectors.ts > ../vectors/members.json`.
import {
  Keys, MemberList, Roster, Space, boxKey, conversationKey, derive, fromHex, membersBase, membersDigest, membersRoom,
  memberEntry, owedEpochs, sortMembers, sealBox, sealFrame, stringify, toHex, utf8, type HistoryPolicy, type Member,
} from '../src/index.ts';

const owner = Keys.fromHex('11'.repeat(32));
const admin = Keys.fromHex('22'.repeat(32));
const member = Keys.fromHex('33'.repeat(32));
const stranger = Keys.fromHex('44'.repeat(32));
const seed = '5a'.repeat(32);
const space = new Space({ seed, name: 'Paid signals', owner: owner.publicHex, kind: 'text', membersOnly: true });
const room = space.chatRoom;
const o = owner.publicHex;

const m = (k: Keys, j: number, at: number): Member => ({ key: k.publicHex, id: k.id, joinEpoch: j, joinedAt: at });
const members = [m(admin, 1, 1_700_000_000_000), m(member, 2, 1_700_000_100_000)];
const grant = toHex(owner.sign(Roster.grantMessageIn(o, room, admin.id)));
const admins = new Map([[admin.id, grant]]);
const base = { room, epoch: 2, epochAt: 1_700_000_100_000, members, admins };

const list = (k: Keys, f: Partial<Parameters<typeof MemberList.sign>[1]> & { version: number }) =>
  MemberList.sign(k, { ...base, policy: { kind: 'all' }, out: [], ...f } as Parameters<typeof MemberList.sign>[1]);
const json = (l: MemberList) => stringify(l.toJson());

const v1 = list(owner, { version: 1, policy: { kind: 'lastDays', days: 30 }, out: [stranger.id] });
const v2 = list(admin, { version: 2 });
const changedAdmins = list(admin, { version: 3, admins: new Map() });
const v3 = list(owner, { version: 3, admins: new Map() });
const removedAdmin = list(admin, { version: 4, admins: new Map() });
const older = list(owner, { version: 2, admins: new Map() });
const olderEpoch = list(owner, { version: 9, epoch: 1, admins: new Map() });
const strangers = list(stranger, { version: 9, admins: new Map() });
const atCeiling = list(owner, { version: 2 ** 31 - 1 });
const adminPast = list(admin, { version: 2 ** 31 });
const ownerPast = list(owner, { version: 2 ** 31 });
const otherRoom = MemberList.sign(owner, { ...base, room: membersRoom(membersBase('6b'.repeat(32)), o), version: 1, policy: { kind: 'all' }, out: [] });

const epochs = [
  { e: 1, at: 1_000 * 86_400_000 },
  { e: 2, at: 1_010 * 86_400_000 },
  { e: 3, at: 1_020 * 86_400_000 },
  { e: 4, at: 1_021 * 86_400_000 },
];
const joined = { joinEpoch: 4, joinedAt: 1_021 * 86_400_000 + 3_600_000 };
const owed = (policy: HistoryPolicy, manager = false) => ({ policy, manager, member: joined, epochs, owed: owedEpochs(policy, joined, epochs, manager) });

const epochKey = { key: fromHex('7c'.repeat(32)), at: 1_700_000_100_000 };
const nonce = fromHex('0102030405060708090a0b0c');
const clear = '{"t":"hi","n":"Alice","a":false}';

const pair = [stranger.id, admin.id].sort();
const out = {
  about:
    'Members-only spaces (PROTOCOL.md): the room bound to its owner, a member list (signed bytes, JSON, signature, digest of its members), a box (one epoch\'s key sealed to one member), a frame (an epoch\'s 4 bytes, then sealed), the invite key, which epochs each history policy owes a member, and which lists take the place of which. Written by js/scripts/members-vectors.ts.',
  keys: { owner: owner.scalarHex, admin: admin.scalarHex, member: member.scalarHex, stranger: stranger.scalarHex },
  space: { seed, owner: o, base: membersBase(seed), chat_room: room, open_chat_room: new Space({ seed, name: 'x', owner: o }).chatRoom },
  members: { entries: sortMembers(members).map(memberEntry), json: stringify(sortMembers(members).map(memberEntry)), digest: membersDigest(members) },
  list: { grant, signed: new TextDecoder().decode(v1.signedBytes()), json: json(v1), sig: v1.sig },
  box: {
    issuer: 'owner', member: 'member', epoch: 2, key: toHex(epochKey.key), at: epochKey.at, nonce: toHex(nonce),
    box_key: toHex(boxKey(owner, member.public, room, 2)),
    box: sealBox(owner, member.publicHex, room, 2, epochKey, nonce),
  },
  frame: { epoch: 2, key: toHex(epochKey.key), nonce: toHex(nonce), clear, frame: toHex(sealFrame(2, epochKey.key, utf8(clear), nonce)) },
  invite_key: toHex(derive(conversationKey(owner, member.public), 'members invite')),
  owed: [owed({ kind: 'all' }), owed({ kind: 'fromJoin' }), owed({ kind: 'lastDays', days: 1 }), owed({ kind: 'lastDays', days: 2 }), owed({ kind: 'lastDays', days: 11 }), owed({ kind: 'fromJoin' }, true)],
  order: [
    { why: 'the owner\'s first', list: json(v1), held: null, takes: true },
    { why: 'an admin the list names', list: json(v2), held: json(v1), takes: true },
    { why: 'never back', list: json(v1), held: json(v2), takes: false },
    { why: 'an admin changes who may sign', list: json(changedAdmins), held: json(v2), takes: false },
    { why: 'the owner takes an admin away', list: json(v3), held: json(v2), takes: true },
    { why: 'the admin taken away signs on', list: json(removedAdmin), held: json(v3), takes: false },
    { why: 'a lower version', list: json(older), held: json(v2), takes: false },
    { why: 'an earlier epoch', list: json(olderEpoch), held: json(v2), takes: false },
    { why: 'a stranger', list: json(strangers), held: null, takes: false },
    { why: 'another space\'s', list: json(otherRoom), held: null, takes: false },
    { why: 'changed on the way', list: json(v2).replace('"n":2', '"n":3'), held: json(v1), takes: false },
    { why: 'an admin past 2^31 - 1', list: json(adminPast), held: json(atCeiling), takes: false },
    { why: 'the owner past 2^31 - 1', list: json(ownerPast), held: json(atCeiling), takes: true },
  ],
  reads: [
    { why: 'whole', json: json(v1), read: true },
    { why: 'a field no library knows', json: json(v1).replace('{"rm"', '{"zz":1,"rm"'), read: false },
    { why: 'a version written 1.0', json: json(v1).replace('"v":1,', '"v":1.0,'), read: false },
    { why: 'epoch 0', json: json(v1).replace('"ke":2,', '"ke":0,'), read: false },
    { why: 'lastDays with no days', json: json(v1).replace(',"hd":30', ''), read: false },
    { why: 'days with all', json: json(v2).replace('"h":"all"', '"h":"all","hd":3'), read: false },
    { why: 'another policy', json: json(v2).replace('"h":"all"', '"h":"some"'), read: false },
    { why: 'out not in order', json: json(v1).replace(`"out":["${stranger.id}"]`, `"out":["${pair[1]}","${pair[0]}"]`), read: false },
    { why: 'out in order', json: json(v1).replace(`"out":["${stranger.id}"]`, `"out":["${pair[0]}","${pair[1]}"]`), read: true },
    { why: 'an id in upper case', json: json(v1).replace(`"out":["${stranger.id}"]`, `"out":["${stranger.id.toUpperCase()}"]`), read: false },
    { why: 'more members than a list holds', json: json(v1).replace('"n":2,', '"n":20001,'), read: false },
  ],
};
process.stdout.write(`${JSON.stringify(out, null, 2)}\n`);
