// Every library reproduces ../vectors/members.json (members-only spaces), as this does.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  Keys, MemberList, Space, boxKey, conversationKey, derive, fromHex, membersBase, membersDigest, membersRoom, memberOf,
  openBox, openFrame, owedEpochs, parse, sealBox, sealFrame, stringify, toHex, utf8, type Member,
} from '../src/index.ts';

const v = JSON.parse(readFileSync(new URL('../../vectors/members.json', import.meta.url), 'utf8'));
const owner = Keys.fromHex(v.keys.owner);
const member = Keys.fromHex(v.keys.member);
const room = v.space.chat_room;

test('the room is bound to the owner', () => {
  assert.equal(owner.publicHex, v.space.owner);
  assert.equal(membersBase(v.space.seed), v.space.base);
  assert.equal(membersRoom(v.space.base, v.space.owner), room);
  const s = new Space({ seed: v.space.seed, name: 'x', owner: v.space.owner, membersOnly: true });
  assert.equal(s.chatRoom, room);
  assert.equal(new Space({ seed: v.space.seed, name: 'x', owner: v.space.owner }).chatRoom, v.space.open_chat_room);
});

test("the members' digest", () => {
  const ms = v.members.entries.map(memberOf) as Member[];
  assert.equal(stringify(v.members.entries), v.members.json);
  assert.equal(membersDigest(ms), v.members.digest);
});

test('a list: its signed bytes, JSON and signature', () => {
  const l = MemberList.fromJson(parse(v.list.json))!;
  assert.equal(new TextDecoder().decode(l.signedBytes()), v.list.signed);
  assert.equal(stringify(l.toJson()), v.list.json);
  assert.equal(toHex(owner.sign(utf8(v.list.signed))), v.list.sig);
  assert.equal(l.sig, v.list.sig);
  assert.equal(l.admins.values().next().value, v.list.grant);
});

test('a box and a frame', () => {
  const b = v.box;
  const k = { key: fromHex(b.key), at: b.at };
  assert.equal(toHex(boxKey(owner, member.public, room, b.epoch)), b.box_key);
  assert.equal(sealBox(owner, member.publicHex, room, b.epoch, k, fromHex(b.nonce)), b.box);
  const got = openBox(member, owner.publicHex, room, b.epoch, b.box)!;
  assert.equal(toHex(got.key), b.key);
  assert.equal(got.at, b.at);
  assert.equal(openBox(member, owner.publicHex, room, b.epoch + 1, b.box), null, 'another epoch');
  const f = v.frame;
  assert.equal(toHex(sealFrame(f.epoch, fromHex(f.key), utf8(f.clear), fromHex(f.nonce))), f.frame);
  assert.equal(new TextDecoder().decode(openFrame(fromHex(f.key), fromHex(f.frame))!), f.clear);
  assert.equal(toHex(derive(conversationKey(owner, member.public), 'members invite')), v.invite_key);
});

test('what each history policy owes', () => {
  for (const c of v.owed) assert.deepEqual(owedEpochs(c.policy, c.member, c.epochs, c.manager), c.owed, JSON.stringify(c.policy));
});

test('which list takes the place of which', () => {
  for (const c of v.order) {
    const l = MemberList.fromJson(parse(c.list));
    const held = c.held === null ? null : MemberList.fromJson(parse(c.held));
    assert.equal(l !== null && l.replaces(held, v.space.owner, room), c.takes, c.why);
  }
});

test('what is read as a list', () => {
  for (const c of v.reads) assert.equal(MemberList.fromJson(parse(c.json)) !== null, c.read, c.why);
});
