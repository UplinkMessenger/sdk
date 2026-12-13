// Groups and channels, and group profiles (../PROTOCOL.md): the shared vectors, a group's channels sharing its roster,
// and a members-only group whose one list and one removal cover every channel. On the relay in memory of relay.ts.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  type ChatEvent, type Invite, Keys, MembersAdmin, Role, Space, SpaceChat, channelEpochKey, channelRoom, channelSeed,
  fromHex, frameEpoch, membersBase, openFrame, openGroupProfile, seal, toHex,
} from '../src/index.ts';
import { Relay, asHub, settle } from './relay.ts';

const vectors = JSON.parse(readFileSync(new URL('../../vectors/groups.json', import.meta.url), 'utf8'));

test('the vectors: what is made from the seeds', () => {
  const d = vectors.derived;
  const group = Space.fromLink(vectors.link);
  const made = (s: Space) => ({ chatRoom: s.chatRoom, chatToken: s.chatToken, key: toHex(s.key), room: s.room, token: s.token });
  assert.deepEqual({ seed: group.seed, ...made(group) }, d.group);
  for (const [id, want] of Object.entries(d.channels) as [string, Record<string, string>][]) {
    const c = Space.channel(group, id);
    assert.deepEqual({ seed: channelSeed(group.seed, id), ...made(c), roomFrom: channelRoom(group.chatRoom, id) }, want, id);
    assert.equal(c.seed, want.seed);
    assert.equal(c.rosterRoom, group.chatRoom);
  }
  const m = d.membersOnly;
  const mg = new Space({ seed: m.seed, name: 'Members', owner: m.owner, kind: 'text', membersOnly: true });
  assert.equal(membersBase(mg.seed), m.base);
  assert.equal(mg.chatRoom, m.chatRoom);
  const c = Space.channel(mg, m.channel);
  assert.equal(c.chatRoom, m.channelRoom);
  assert.deepEqual(c.membersJoin, m.join);
  assert.equal(toHex(channelEpochKey(fromHex(m.groupEpochKey), m.channel)), m.channelEpochKey);
});

test('the vectors: channels, a profile, and what a channel takes by the group\'s roster and list', async () => {
  const group = Space.fromLink(vectors.link);
  const relay = new Relay();
  const hub = relay.hub(Keys.generate());
  const chat = await SpaceChat.open(asHub(hub), group, 'Reader');
  const chats = new Map<string, SpaceChat>([['group', chat]]);
  let next = 0;
  for (const c of vectors.checks) {
    for (; next <= c.after; next++) {
      const p = vectors.packets[next];
      if (!chats.has(p.in)) chats.set(p.in, await chat.openChannel(p.in));
      const at = p.in === 'group' ? group : Space.channel(group, p.in);
      hub.emit({ type: 'roomPacket', room: at.chatRoom, from: p.from, payload: seal(at.key, new TextEncoder().encode(p.text)) });
    }
    await settle();
    const x = chats.get(c.in)!;
    const shown = new Set(x.messages.map((m) => m.id));
    if (c.channels) assert.deepEqual(x.channels, c.channels, `channels: ${c.about}`);
    if (c.profile) assert.deepEqual(x.profile, c.profile, `profile: ${c.about}`);
    for (const id of c.shown ?? []) assert.ok(shown.has(id), `${id} shown: ${c.about}`);
    for (const id of c.hidden ?? []) assert.ok(!shown.has(id), `${id} not shown: ${c.about}`);
    for (const [id, open] of Object.entries(c.open ?? {})) assert.equal(x.commentsOpen(id), open, `comments on ${id}: ${c.about}`);
  }
  for (const o of vectors.outside) assert.equal(openGroupProfile(o.packet, o.room, o.owner) !== null, o.ok, o.about);
});

test("a group: the owner lists channels and a profile, each channel goes by the group's roster", async () => {
  const relay = new Relay();
  const ownerKeys = Keys.generate();
  const group = Space.create('A club', ownerKeys);
  const owner = await SpaceChat.open(asHub(relay.hub(ownerKeys)), group, 'Owner');
  const member = await SpaceChat.open(asHub(relay.hub(Keys.generate())), Space.fromLink(group.link), 'Member');
  await settle();
  assert.throws(() => member.setChannels([{ id: 'x', name: 'X' }]), /only the owner sets a group's channels/);
  assert.throws(() => owner.setChannels([{ id: 'Not ok', name: 'X' }]), /not a channel id/);
  assert.throws(() => owner.setChannels([{ id: 'a', name: 'A' }, { id: 'a', name: 'B' }]), /listed twice/);
  const told = member.next((e: ChatEvent) => (e.type === 'channels' ? e.channels.map((c) => c.id) : undefined), 2000);
  owner.setChannels([
    { id: 'general', name: 'General' },
    { id: 'news', name: 'News', kind: 'posts', place: 1, emoji: '📣' },
    { id: 'qa', name: 'Q&A', kind: 'posts', place: 2, noComments: true },
  ]);
  assert.deepEqual(await told, ['general', 'news', 'qa']);
  owner.setProfile({ name: 'A club', description: 'For people who like things', topics: ['things', 'stuff'], links: [{ kind: 'web', url: 'https://club.example' }] });
  await settle();
  assert.equal(member.profile?.description, 'For people who like things');
  assert.deepEqual(openGroupProfile(owner.profilePacket!, group.chatRoom, group.owner)?.profile.topics, ['things', 'stuff']);
  assert.throws(() => member.setProfile({ name: 'mine' }), /only the owner/);

  const [oNews, mNews, oQa, mQa] = [await owner.openChannel('news'), await member.openChannel('news'), await owner.openChannel('qa'), await member.openChannel('qa')];
  await assert.rejects(member.openChannel('nope'), /no such channel/);
  assert.equal(mNews.channel?.name, 'News');
  assert.equal(mNews.group, member);
  // In a channel for posts, only those who lead the group post; everyone comments.
  await assert.rejects(mNews.send('my news'), /only those who lead the group post in this channel/);
  const post = await oNews.send('Big news');
  await settle();
  const c = await mNews.send('Nice', { thread: post.id });
  await settle();
  assert.deepEqual(oNews.children(post.id).map((x) => x.id), [c.id]);
  // In one with comments off, they wait for a switch.
  const q = await oQa.send('Ask me anything, once I turn comments on');
  await settle();
  assert.equal(mQa.commentsOpen(q.id), false);
  await assert.rejects(mQa.send('first!', { thread: q.id }), /comments are turned off on this post/);
  oQa.setComments(q.id, true);
  await settle();
  await mQa.send('a question', { thread: q.id });
  await settle();
  assert.equal(oQa.children(q.id).length, 1);

  // A role given from a channel is given in the group, and every channel holds it.
  oNews.setRole(member.hub.id, Role.MODERATOR);
  await settle();
  for (const x of [member, mNews, mQa]) assert.equal(x.roster.roleOf(member.hub.id).id, Role.MODERATOR);
  await mNews.send('my news, as a moderator');
  await settle();
  assert.ok(oNews.messages.some((m) => m.text === 'my news, as a moderator'));

  // A newcomer is handed the channels and the profile with the group's history.
  const late = await SpaceChat.open(asHub(relay.hub(Keys.generate())), Space.fromLink(group.link), 'Late');
  await settle();
  assert.deepEqual(late.channels.map((x) => x.id), ['general', 'news', 'qa']);
  assert.equal(late.profile?.name, 'A club');
  // Closing the group closes its channels.
  member.close();
  assert.equal(relay.rooms.get(mNews.room)?.has(member.hub as never) ?? false, false);
});

test('a space with no channels listed is as ever: no channels, no profile, a channel nobody can open', async () => {
  const relay = new Relay();
  const keys = Keys.generate();
  const space = Space.create('Plain', keys);
  const chat = await SpaceChat.open(asHub(relay.hub(keys)), space, 'Owner');
  assert.deepEqual(chat.channels, []);
  assert.equal(chat.profile, null);
  assert.equal(chat.channel, null);
  await assert.rejects(chat.openChannel('general'), /no such channel/);
  await assert.rejects(SpaceChat.open(asHub(relay.hub(keys)), Space.channel(space, 'general'), 'x'), /opened from its group/);
  assert.throws(() => Space.channel(space, 'general').link, /has no link/);
});

test('a members-only group: one list covers every channel, and a removal shuts the removed out of all of them', async () => {
  const relay = new Relay(true);
  const ownerKeys = Keys.generate();
  const group = Space.createMembersOnly('Members', ownerKeys);
  const admin = await MembersAdmin.open({ hub: asHub(relay.hub(ownerKeys)), keys: ownerKeys, space: group, name: 'Host' });
  const aliceKeys = Keys.generate();
  const aliceHub = relay.hub(aliceKeys);
  const invites: Invite[] = [];
  SpaceChat.onInvite(asHub(aliceHub), (i) => invites.push(i));
  admin.addMembers([aliceKeys.publicHex]);
  // Said under the group's first epoch, which the first list starts.
  admin.chat.setChannels([{ id: 'general', name: 'General' }, { id: 'news', name: 'News', kind: 'posts' }]);
  await settle();
  const alice = await SpaceChat.open(asHub(aliceHub), invites[0]!.space, 'Alice', { members: invites[0]!.members });
  await settle();
  assert.deepEqual(alice.channels.map((c) => c.id), ['general', 'news']);
  const hostGeneral = await admin.chat.openChannel('general');
  const aliceGeneral = await alice.openChannel('general');
  await hostGeneral.send('welcome');
  await aliceGeneral.send('thanks');
  await settle();
  assert.deepEqual(aliceGeneral.messages.map((m) => m.text), ['welcome', 'thanks']);
  assert.deepEqual(hostGeneral.messages.map((m) => m.text), ['welcome', 'thanks']);
  // What is said in a channel is sealed with the channel's own key of the epoch, not the group's.
  const room = hostGeneral.room;
  const groupKeys = [...admin.chat.membersState!.keys.values()].map((k) => k.key);
  const frames = relay.frames.filter((f) => f.room === room);
  assert.ok(frames.length > 0 && frames.every((f) => frameEpoch(f.payload)! > 0));
  for (const f of frames) for (const k of groupKeys) assert.equal(openFrame(k, f.payload), null);
  // A stranger with the seed is not let into a channel, nor someone naming another group's room.
  const stranger = relay.hub(Keys.generate());
  const ch = Space.channel(group, 'general');
  await assert.rejects(stranger.joinRoom(ch.chatRoom, ch.chatToken, { mo: ch.membersJoin }), /not a member/);
  await assert.rejects(stranger.joinRoom(ch.chatRoom, ch.chatToken, { mo: { ...ch.membersJoin, c: 'news' } }), /not that room/);
  // Removed: out of the group and every channel at once, and nothing said after opens with what they held.
  const removed: string[] = [];
  alice.on((e) => void (e.type === 'removed' && removed.push('group')));
  aliceGeneral.on((e) => void (e.type === 'removed' && removed.push('general')));
  const held = [...alice.membersState!.keys.values()].map((k) => channelEpochKey(k.key, 'general'));
  admin.removeMember(aliceKeys.id);
  await settle();
  assert.deepEqual(removed.sort(), ['general', 'group']);
  assert.ok(!relay.rooms.get(room)!.has(aliceHub));
  const from = relay.frames.length;
  await hostGeneral.send('after');
  await settle();
  for (const f of relay.frames.slice(from).filter((x) => x.room === room)) for (const k of held) assert.equal(openFrame(k, f.payload), null);
});
