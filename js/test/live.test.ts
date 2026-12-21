// Against a real relay: `UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub npm test`. Skipped without it.
// A relay of your own for it: `dart run bin/relay.dart --port 8787` in github.com/UplinkMessenger/relay.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { AutomodApproval, type ChatEvent, Hub, Keys, Roster, Space, SpaceAutomod, SpaceChat, seal } from '../src/index.ts';

const url = process.env.UPLINK_TEST_HUB;
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const said = (text: string) => (e: ChatEvent) => (e.type === 'message' && e.message.text === text ? true : undefined);

test('two installs talk in a space; a latecomer catches up; a ban holds', { skip: !url }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Global chat', owner);

  const a = await Hub.connect(url!, owner, 'sdk-test');
  const chatA = await SpaceChat.open(a, space, 'Platform');
  const b = await Hub.connect(url!, Keys.generate(), 'sdk-test');
  const chatB = await SpaceChat.open(b, Space.fromLink(space.link), 'Guest');

  const heardA = chatB.next(said('hello from the platform'));
  await chatA.send('hello from the platform');
  assert.ok(await heardA, 'b heard a');
  const heardB = chatA.next(said('hello back'));
  await chatB.send('hello back');
  assert.ok(await heardB, 'a heard b');

  // b takes a name: a is told, and b's messages carry it.
  const renamed = chatA.next((e) => (e.type === 'hello' && e.person.id === b.id && e.person.name === 'Guest Two' ? true : undefined));
  chatB.rename(' Guest Two ');
  assert.ok(await renamed, 'a heard the new name');
  assert.equal(chatB.name, 'Guest Two');
  const named = chatA.next((e) => (e.type === 'message' && e.message.text === 'named now' ? e.message.name : undefined));
  await chatB.send('named now');
  assert.equal(await named, 'Guest Two');

  // Someone who comes later is handed what the hub kept.
  const c = await Hub.connect(url!, Keys.generate(), 'sdk-test');
  const chatC = await SpaceChat.open(c, space, 'Late');
  await sleep(1500);
  const texts = chatC.messages.map((m) => m.text);
  assert.ok(texts.includes('hello from the platform') && texts.includes('hello back'), `c caught up: ${texts}`);

  // The owner bans b: everyone stops hearing b.
  chatA.ban(b.id);
  await sleep(800);
  assert.ok(chatC.roster.banned.has(b.id), 'c took the owner\'s roster');
  const heardBanned = chatC.next(said('am I still here?'), 2000).then(() => true, () => false);
  await chatB.send('am I still here?').catch(() => {});
  assert.equal(await heardBanned, false, 'nobody hears a banned install');

  for (const h of [a, b, c]) h.close();
});

test('a roster held from before is believed where the owner signed it; a close says its code', { skip: !url, timeout: 30_000 }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Held roster', owner);
  const guest = Keys.generate();
  // Signed by the owner and kept by a page, say, but no longer among the room's newest packets (here: never said).
  const next = Roster.first(space.owner, space.kind).next();
  next.banned.add(guest.id);
  const held = next.signedBy(owner);
  const hubs: Hub[] = [];
  const hub = async (keys: Keys, device = 'sdk-test') => {
    const h = await Hub.connect(url!, keys, device);
    hubs.push(h);
    return h;
  };
  try {
    const chatB = await SpaceChat.open(await hub(Keys.generate()), space, 'Guest', { roster: held });
    assert.equal(chatB.roster.version, held.version);
    assert.ok(chatB.roster.banned.has(guest.id));
    // One the owner didn't sign is not believed.
    const forged = held.clone();
    forged.sig = null;
    const chatC = await SpaceChat.open(await hub(Keys.generate()), space, 'Guest', { roster: forged });
    assert.equal(chatC.roster.version, 0);

    // The same name and device again takes the first one's place: it is told 4409. Closing one's own says no code.
    const d1 = await hub(guest, 'same device');
    const replaced = new Promise<number | null>((ok) => d1.on((e) => void (e.type === 'closed' && ok(e.code))));
    const d2 = await hub(guest, 'same device');
    assert.equal(await replaced, 4409);
    const mine = new Promise<number | null>((ok) => d2.on((e) => void (e.type === 'closed' && ok(e.code))));
    d2.close();
    assert.equal(await mine, null);
  } finally {
    for (const h of hubs) h.close();
  }
});

test('a history is held to the roster as live messages are', { skip: !url }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Held to the roster', owner);
  const a = await Hub.connect(url!, owner, 'sdk-test');
  const chatA = await SpaceChat.open(a, space, 'Owner');
  const bannedId = Keys.generate().id;
  chatA.ban(bannedId);

  // The owner, answering a newcomer's catching up, names a banned writer and a member beside themselves: unsigned
  // words are believed only as the answerer's own.
  const b = await Hub.connect(url!, Keys.generate(), 'sdk-test');
  const chatB = await SpaceChat.open(b, space, 'Newcomer');
  await sleep(1000);
  assert.ok(chatB.roster.banned.has(bannedId), 'b took the owner\'s roster');
  const own = chatB.next(said('from the owner'));
  a.sendRoomTo(space.chatRoom, b.id, seal(space.key, JSON.stringify({ t: 'hist', to: b.id, m: [
    { id: 'aaaaaaaaaaaaaaaa', x: 'from the banned', at: 1, n: 'Banned', f: bannedId },
    { id: 'bbbbbbbbbbbbbbbb', x: 'from a member', at: 2, n: 'Member', f: '0123456789abcdef0123456789abcdef' },
    { id: 'cccccccccccccccc', x: 'from the owner', at: 3, n: 'Owner', f: a.id },
  ] })));
  assert.ok(await own, 'b took the owner\'s own words');
  assert.deepEqual(chatB.messages.map((m) => m.text), ['from the owner'], "b took another's unsigned words from a history");
  for (const h of [a, b]) h.close();
});

test('the automod: blocked unsent, held until the owner lets it through, the approval handed to a latecomer, rules signed', { skip: !url, timeout: 30_000 }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Automod', owner);
  const a = await Hub.connect(url!, owner, 'sdk-test');
  const chatA = await SpaceChat.open(a, space, 'Owner');
  const b = await Hub.connect(url!, Keys.generate(), 'sdk-test');
  const chatB = await SpaceChat.open(b, space, 'Member');
  const c = await Hub.connect(url!, Keys.generate(), 'sdk-test');
  const chatC = await SpaceChat.open(c, space, 'Other member');
  await sleep(500);

  // What it blocks never goes out.
  await assert.rejects(chatB.send('n1gg3r'), /blocked by the automod: slur/);

  // What it holds goes out held: its writer sees it, the owner is told, another member isn't shown it.
  const held = chatA.next((e) => (e.type === 'held' && e.message.text === 'you are a stupid bitch' ? e : undefined));
  const sent = await chatB.send('you are a stupid bitch');
  assert.equal(sent.automod?.action, 'hold');
  const h = await held;
  assert.equal(h.verdict.reasons[0]!.category, 'harassment');
  assert.ok(chatA.mayReview && !chatC.mayReview);
  await sleep(300);
  assert.ok(!chatC.messages.some((m) => m.text === 'you are a stupid bitch'), 'a member is not shown what is held');
  assert.equal(chatC.held.length, 1);

  // The owner lets it through: everyone is shown it.
  const shown = chatC.next(said('you are a stupid bitch'));
  const unmarked = chatB.next((e) => (e.type === 'released' && e.id === h.message.id ? true : undefined));
  chatA.approve(h.message.id);
  assert.ok(await shown, 'c was shown it once let through');
  assert.ok(await unmarked, 'its writer is told');
  assert.equal(chatB.messages.find((m) => m.id === h.message.id)?.automod, undefined, 'and it is no longer marked');
  assert.equal(chatA.held.length, 0);

  // Someone who comes later is handed the approval with the history, signed by the owner.
  const d = await Hub.connect(url!, Keys.generate(), 'sdk-test');
  const chatD = await SpaceChat.open(d, space, 'Late');
  await sleep(1500);
  assert.ok(chatD.messages.some((m) => m.text === 'you are a stupid bitch'), 'the latecomer was shown it');
  assert.equal(chatD.held.length, 0);

  // The owner turns it off: what it would have held is shown. A member can't set it.
  assert.throws(() => chatB.setAutomod({ ...chatB.automod, level: 'off' }), /only the owner and admins/);
  const off = Promise.all([chatB, chatC].map((x) => x.next((e) => (e.type === 'automod' && e.rules.level === 'off' ? true : undefined))));
  chatA.setAutomod({ ...chatA.automod, level: 'off' });
  await off; // who writes next, and who reads it
  const plain = chatC.next(said('kys'));
  await chatB.send('kys');
  assert.ok(await plain, 'nothing held with the automod off');

  // A bad name is shown as a stand-in, once it is back on.
  chatA.setAutomod({ ...chatA.automod, level: 'standard' });
  await sleep(300);
  const named = chatC.next((e) => (e.type === 'hello' && e.person.id === b.id ? e.person.name : undefined));
  chatB.rename('xX_n1gger_Xx');
  assert.equal(await named, `Member ${b.id.slice(0, 4)}`);

  for (const x of [a, b, c, d]) x.close();
});

test('the automod: a member\'s own approval stands in nobody\'s way; an admin\'s rules heard before their roster are taken with it', { skip: !url, timeout: 30_000 }, async () => {
  const owner = Keys.generate();
  const space = Space.create('Automod holes', owner);
  const a = await Hub.connect(url!, owner, 'sdk-test');
  const chatA = await SpaceChat.open(a, space, 'Owner');
  const bKeys = Keys.generate();
  const b = await Hub.connect(url!, bKeys, 'sdk-test');
  const chatB = await SpaceChat.open(b, space, 'Member');
  const c = await Hub.connect(url!, Keys.generate(), 'sdk-test');
  const chatC = await SpaceChat.open(c, space, 'Other');
  await sleep(500);

  // The member approves their own held message with an edit far in the future, then the owner lets it through.
  const held = chatA.next((e) => (e.type === 'held' ? e : undefined));
  const sent = await chatB.send('you are a stupid bitch');
  await held;
  const forged = AutomodApproval.sign(space.chatRoom, sent.id, Number.MAX_SAFE_INTEGER, 'you are a stupid bitch', bKeys);
  b.sendRoom(space.chatRoom, seal(space.key, JSON.stringify({ t: 'amok', a: forged.toJson() })));
  await sleep(300);
  assert.equal(chatC.held.length, 1, 'still held after the member\'s own approval');
  const shown = chatC.next(said('you are a stupid bitch'));
  chatA.approve(sent.id);
  assert.ok(await shown, 'the owner\'s approval counts all the same');

  // A member's own rules, at a version far ahead, then an admin's said before the roster that makes them one: the
  // member's never taken, the admin's taken once it comes.
  const mine = SpaceAutomod.sign(space.chatRoom, { ...chatC.automod, level: 'off' }, 1_000_000, bKeys);
  b.sendRoom(space.chatRoom, seal(space.key, JSON.stringify({ t: 'automod', a: mine.toJson() })));
  const admin = Keys.generate();
  const rules = SpaceAutomod.sign(space.chatRoom, { ...chatC.automod, level: 'strict' }, 1, admin);
  a.sendRoom(space.chatRoom, seal(space.key, JSON.stringify({ t: 'automod', a: rules.toJson() })));
  await sleep(300);
  assert.equal(chatC.automod.level, 'standard', 'not trusted yet');
  const strict = chatC.next((e) => (e.type === 'automod' && e.rules.level === 'strict' ? true : undefined));
  chatA.setRole(admin.id, 'admin');
  assert.ok(await strict, 'taken with the roster that makes its signer an admin');

  for (const x of [a, b, c]) x.close();
});
