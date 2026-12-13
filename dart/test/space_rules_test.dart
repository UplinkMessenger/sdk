// What a space's chat believes (`PROTOCOL.md`), shown against a relay of your own:
// `UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub dart test test/space_rules_test.dart`. Each test was first written to show a
// weakness found in the audit of 2026-12-11, and then turned round when it was fixed (`core/tests/space_rules.rs`).
@TestOn('vm')
library;

import 'dart:convert';
import 'dart:io';

import 'package:test/test.dart';
import 'package:uplink_sdk/uplink_sdk.dart';

void main() {
  final url = Platform.environment['UPLINK_TEST_HUB'];
  final skip = url == null ? 'set UPLINK_TEST_HUB to a relay of your own' : false;
  final hubs = <Hub>[];
  tearDown(() async {
    for (final h in hubs) {
      await h.close();
    }
    hubs.clear();
  });

  int now() => DateTime.now().millisecondsSinceEpoch;
  String id(int n) => n.toRadixString(16).padLeft(2, '0') * 8;
  Future<void> sleep(int ms) => Future<void>.delayed(Duration(milliseconds: ms));

  Future<Hub> connect([Keys? keys]) async {
    final h = await Hub.connect(url!, keys ?? Keys.generate(), 'rules');
    hubs.add(h);
    return h;
  }

  /// Someone with nothing but the link: on the hub, in the room, sealing with the space's key by hand.
  Future<Hub> stranger(Space space) async {
    final h = await connect();
    await h.join(space.chatRoom, space.chatToken);
    return h;
  }

  void say(Hub hub, Space space, String text) => hub.sendRoom(space.chatRoom, seal(space.key, text));

  Map<String, Object?> msg(String id, String text, int at) => {'id': id, 'x': text, 'at': at, 'n': 'Someone'};

  Future<Message> message(SpaceChat chat, String id) =>
      chat.next((e) => e is MessageEvent && e.message.id == id ? e.message : null, timeout: const Duration(seconds: 8));

  /// A feed: the owner posts, newcomers comment. Answers the owner's chat and a reader's, the reader holding the roster.
  Future<({Keys owner, Space space, SpaceChat leader, SpaceChat reader})> feed() async {
    final owner = Keys.generate();
    final space = Space.create('Signals', owner);
    final leader = await SpaceChat.open(await connect(owner), space, 'Leader');
    leader.updateRoster((r) {
      r.roles.add(Role(id: 'commenter', name: 'Commenter', rank: 5, perms: [Perm.invite, Perm.comment]));
      r.newcomer = 'commenter';
    });
    final reader = await SpaceChat.open(await connect(), space, 'Reader');
    for (var i = 0; i < 50 && reader.roster.sig == null; i++) {
      await sleep(100);
    }
    expect(reader.roster.room, space.chatRoom, reason: "a roster of the feed's own");
    return (owner: owner, space: space, leader: leader, reader: reader);
  }

  test('nobody posts as the owner', () async {
    final (:owner, :space, :leader, :reader) = await feed();
    final room = space.chatRoom;
    final a = await stranger(space);
    // A history nobody asked for, saying the owner wrote this: unsigned, it is nobody's word but the stranger's.
    say(a, space, jsonEncode({'t': 'hist', 'm': [{...msg(id(2), 'Sell everything', now()), 'f': owner.id}]}));
    // Signed, but by the stranger: it is the stranger's, and the stranger may only comment.
    say(a, space, signPacket(a.keys, room, 'msg', msg(id(3), 'my own post', now())));
    // Signed by the owner for another space.
    final other = Space.create('Other', owner);
    say(a, space, signPacket(owner, other.chatRoom, 'msg', msg(id(4), 'from the other space', now())));
    // The owner's own words, changed on the way.
    final real = signPacket(owner, room, 'msg', msg(id(5), 'buy', now()));
    say(a, space, real.replaceAll('"buy"', '"sell"'));
    await sleep(300);
    final hears = reader.next((e) => e is MessageEvent ? e.message : null);
    final post = await leader.send("The leader's post");
    final heard = await hears;
    expect(heard.id, post.id);
    expect(heard.signed && heard.from == owner.id, isTrue);
    expect(reader.messages, hasLength(1), reason: 'and nothing else');
    // What the owner signed is the owner's, whoever hands it on.
    final hands = message(reader, id(6));
    final signed = signPacket(owner, room, 'msg', msg(id(6), 'a real post', now()));
    say(a, space, jsonEncode({'t': 'hist', 'm': [{'f': '0' * 32, 'p': signed}]}));
    expect((await hands).from, owner.id);
  }, skip: skip);

  test("a signed message changes only by its writer's signature", () async {
    final (:owner, :space, :leader, :reader) = await feed();
    final first = reader.next((e) => e is MessageEvent ? e.message : null);
    final post = await leader.send('First words');
    expect((await first).id, post.id);
    // The relay (here, the owner's own connection, sending unsigned) says the owner edited and deleted it.
    say(leader.hub, space, jsonEncode({'t': 'edit', 'id': post.id, 'x': 'Changed by the relay', 'ed': now() + 1}));
    say(leader.hub, space, jsonEncode({'t': 'del', 'id': post.id}));
    // An old edit of the owner's, said again after a newer one.
    final older = signPacket(owner, space.chatRoom, 'edit', {'id': post.id, 'x': 'older', 'ed': now() + 1000});
    final newer = signPacket(owner, space.chatRoom, 'edit', {'id': post.id, 'x': 'newer', 'ed': now() + 2000});
    say(leader.hub, space, newer);
    say(leader.hub, space, older);
    final after = reader.next((e) => e is MessageEvent ? e.message : null);
    await leader.send('after');
    expect((await after).text, 'after');
    expect(reader.messages.firstWhere((m) => m.id == post.id).text, 'newer');
  }, skip: skip);

  test('an edited message is handed on with its edit, both signed', () async {
    final owner = Keys.generate();
    final space = Space.create('Edited', owner);
    final chat = await SpaceChat.open(await connect(owner), space, 'Owner');
    final m = await chat.send('First words');
    chat.edit(m.id, 'Better words');
    final a = await stranger(space);
    final hist = a.next((e) {
      if (e is! RoomPacket) return null;
      final j = jsonDecode(utf8.decode(open(space.key, e.payload)!)) as Map<String, Object?>;
      return j['t'] == 'hist' ? (j['m'] as List).cast<Map<String, Object?>>() : null;
    });
    say(a, space, jsonEncode({'t': 'sync?', 'since': 0, 'v': 0}));
    final list = await hist;
    expect(list, hasLength(2));
    // Its own fields beside it, as they stand now, for readers that don't know packets.
    expect(list[0]['x'], 'Better words');
    expect(list[0]['ed'], isA<int>());
    expect(list[0].keys.toSet().intersection({'k', 't', 'sg'}), isEmpty);
    expect(openSigned(list[0]['p'] as String, 'msg', space.chatRoom)?.writer, owner.id);
    expect(openSigned(list[1]['p'] as String, 'edit', space.chatRoom)?.fields['x'], 'Better words');
  }, skip: skip);

  test('an unsigned message is handed on with its words as last edited', () async {
    final space = Space.create('Unsigned', Keys.generate());
    final chat = await SpaceChat.open(await connect(), space, 'Reader');
    final a = await stranger(space);
    final heard = message(chat, id(12));
    say(a, space, jsonEncode({'t': 'msg', ...msg(id(12), 'first', now())}));
    expect((await heard).signed, isFalse);
    final edited = chat.next((e) => e is EditedEvent ? e.text : null);
    final at = now() + 1;
    say(a, space, jsonEncode({'t': 'edit', 'id': id(12), 'x': 'second', 'ed': at}));
    expect(await edited, 'second');
    final hist = a.next((e) {
      if (e is! RoomPacket) return null;
      final j = jsonDecode(utf8.decode(open(space.key, e.payload)!)) as Map<String, Object?>;
      return j['t'] == 'hist' ? (j['m'] as List).cast<Map<String, Object?>>() : null;
    });
    say(a, space, jsonEncode({'t': 'sync?', 'since': 0, 'v': 0}));
    final list = await hist;
    expect(list, hasLength(1));
    expect((list[0]['x'], list[0]['ed'], list[0]['f']), ('second', at, a.id));
  }, skip: skip);

  test('whoever is banned changes nothing through somebody else', () async {
    final owner = Keys.generate();
    final space = Space.create('Lobby', owner);
    final chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
    final reader = await SpaceChat.open(await connect(), space, 'Reader');
    final a = await stranger(space), b = await stranger(space);
    final room = space.chatRoom;
    final before = message(reader, id(1));
    say(a, space, signPacket(a.keys, room, 'msg', msg(id(1), 'before', now())));
    await before;
    final ban = reader.next((e) => e is RosterEvent ? e.roster : null);
    chatO.ban(a.id);
    expect((await ban).banned, contains(a.id));
    // Signed by the one banned, sent by somebody who isn't: live, and in a history.
    final edit = signPacket(a.keys, room, 'edit', {'id': id(1), 'x': 'after the ban', 'ed': now() + 1});
    final next = message(reader, id(2));
    say(b, space, edit);
    say(b, space, jsonEncode({'t': 'hist', 'm': [{'f': a.id, 'p': edit}]}));
    say(b, space, signPacket(b.keys, room, 'msg', msg(id(2), 'next', now())));
    await next;
    expect(reader.messages.firstWhere((m) => m.id == id(1)).text, 'before');
  }, skip: skip);

  test('a message too deep to hand on is not sent', () async {
    final space = Space.create('Deep', Keys.generate());
    final chat = await SpaceChat.open(await connect(), space, 'Writer');
    Object? deep(int n) => n == 0 ? 1 : [deep(n - 1)];
    // In the message, its list of cards, the card and the data: four.
    Embed card(int n) => Embed('card', title: 'x', data: {'a': deep(n)});
    expect((await chat.send('', embeds: [card(44)])).embeds, hasLength(1));
    await expectLater(chat.send('', embeds: [card(45)]), throwsArgumentError);
    await expectLater(chat.send('', embeds: [card(100)]), throwsArgumentError);
  }, skip: skip);

  test('bounds on what anyone says', () async {
    final space = Space.create('Lobby', Keys.generate());
    final reader = await SpaceChat.open(await connect(), space, 'Reader');
    final a = await stranger(space);
    final room = space.chatRoom;
    // Dated far ahead: dropped, so it can't stay last for ever.
    say(a, space, signPacket(a.keys, room, 'msg', msg(id(7), 'pinned by its date', 9000000000000000)));
    // Anyone may write in a lobby; an edit is cut as a message is.
    final short = message(reader, id(8));
    say(a, space, signPacket(a.keys, room, 'msg', msg(id(8), 'short', now())));
    await short;
    final edited = reader.next((e) => e is EditedEvent ? e.text.runes.length : null);
    say(a, space, signPacket(a.keys, room, 'edit', {'id': id(8), 'x': 'x' * 40000, 'ed': now()}));
    expect(await edited, 4000);
    expect(reader.messages.map((m) => m.id), isNot(contains(id(7))));
    // A name is cut too.
    final hello = reader.next((e) => e is HelloEvent && e.person.id == a.id ? e.person.name : null);
    say(a, space, jsonEncode({'t': 'hi', 'n': ' ${'n' * 1000}'}));
    expect(await hello, 'n' * 64);
  }, skip: skip);

  test('a comment waits for its post', () async {
    final (:owner, :space, leader: _, :reader) = await feed();
    final a = await stranger(space);
    final room = space.chatRoom;
    final comment = {...msg(id(9), 'Buy now: https://evil.example', now()), 'th': id(10)};
    say(a, space, signPacket(a.keys, room, 'msg', comment));
    // Nothing named by it is here, so it isn't shown, as a post or as anything.
    await sleep(2000);
    expect(reader.messages, isEmpty);
    // Its post arriving lets it in, under the post.
    final post = message(reader, id(10)), under = message(reader, id(9));
    say(a, space, signPacket(owner, room, 'msg', msg(id(10), "The leader's post", now())));
    expect((await under).thread, (await post).id);
    // `th` names the post, never a comment: one that names a comment is dropped.
    say(a, space, signPacket(a.keys, room, 'msg', {...msg(id(11), 'under a comment', now()), 'th': id(9)}));
    await sleep(500);
    expect(reader.messages, hasLength(2));
    // A reply under the comment names the post in `th` and the comment in `pa`.
    final reply = await reader.send('a reply', thread: id(9));
    expect([reply.thread, reply.parent, reply.depth, reply.raw['pa']], [id(10), id(9), 2, id(9)]);
  }, skip: skip);

  test('a roster is good in its own space alone', () async {
    final (:owner, :space, leader: _, :reader) = await feed();
    final before = reader.roster;
    var lobby = Roster.firstIn(owner.publicHex, SpaceKind.text, 'cd' * 16);
    for (final n in ['aa', 'bb']) {
      lobby = (lobby.nextBy(owner.id)..banned.add(n * 16)).signedBy(owner);
    }
    expect(lobby.newerThan(before), isTrue);
    final a = await stranger(space);
    say(a, space, jsonEncode({'t': 'roster', 'r': lobby.toJson()}));
    await sleep(2000);
    expect(reader.roster.toJson(), before.toJson(), reason: "the lobby's roster changes nothing in the feed");
  }, skip: skip);

  test('one asker is answered a few times', () async {
    final owner = Keys.generate();
    final space = Space.create('Busy', owner);
    final chat = await SpaceChat.open(await connect(owner), space, 'Owner');
    for (var i = 0; i < 3; i++) {
      await chat.send('line $i');
    }
    final a = await stranger(space);
    var answers = 0;
    a.events.listen((e) {
      if (e is! RoomPacket) return;
      final clear = open(space.key, e.payload);
      if (clear != null && (jsonDecode(utf8.decode(clear)) as Map)['t'] == 'hist') answers++;
    });
    for (var i = 0; i < 6; i++) {
      say(a, space, jsonEncode({'t': 'sync?', 'since': 0, 'v': 0}));
    }
    await sleep(3000);
    expect(answers, 3);
  }, skip: skip);

  test("the owner's roster replaces an admin's at the ceiling", () async {
    final owner = Keys.generate(), admin = Keys.generate();
    final space = Space.create('Frozen', owner);
    final chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
    chatO.grantAdmin(admin.id);
    final frozen = (chatO.roster.nextBy(admin.id)
          ..version = versionMost
          ..banned.add('ab' * 16))
        .signedBy(admin);
    final taken = chatO.next((e) => e is RosterEvent ? e.roster.version : null);
    final a = await stranger(space);
    say(a, space, jsonEncode({'t': 'roster', 'r': frozen.toJson()}));
    expect(await taken, versionMost);
    chatO.unban('ab' * 16);
    expect((chatO.roster.epoch, chatO.roster.version), (2, 1));
    expect(chatO.roster.banned, isEmpty);
  }, skip: skip);

  test("a ban takes an admin's role, and only the owner lifts one that left it", () async {
    final owner = Keys.generate(), a = Keys.generate(), b = Keys.generate();
    final space = Space.create('Admins', owner);
    final chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
    final chatB = await SpaceChat.open(await connect(b), space, 'B');
    Future<void> reach(SpaceChat c, Roster r) async {
      for (var i = 0; i < 50 && c.roster.sig != r.sig; i++) {
        await sleep(100);
      }
      expect(c.roster.sig, r.sig);
    }

    chatO.grantAdmin(a.id);
    chatO.grantAdmin(b.id);
    chatO.ban(a.id);
    expect(chatO.roster.assigned.containsKey(a.id) || chatO.roster.adminGrants.containsKey(a.id), isFalse);
    chatO.unban(a.id);
    expect(chatO.roster.canManage(a.id), isFalse, reason: 'back as anyone is');
    // Banned and still named one, as a library from before wrote it: the other admin lets them in, as no admin.
    chatO.grantAdmin(a.id);
    chatO.updateRoster((r) => r.banned.add(a.id));
    await reach(chatB, chatO.roster);
    expect(() => chatB.updateRoster((r) => r.banned.remove(a.id)), throwsA(isA<NotAllowed>()));
    chatB.unban(a.id);
    expect(chatB.roster.banned, isEmpty);
    expect((chatB.roster.canManage(a.id), chatB.roster.canManage(b.id)), (false, true));
    await reach(chatO, chatB.roster);
    // The owner may leave them one.
    chatO.grantAdmin(a.id);
    chatO.updateRoster((r) => r.banned.add(a.id));
    chatO.unban(a.id);
    expect(chatO.roster.canManage(a.id), isTrue);
  }, skip: skip);

  test("an unsigned deletion counts only from above, and never of what whoever runs the chat signed", () async {
    final k = [for (var i = 0; i < 8; i++) Keys.generate()];
    final [owner, a, b, mod, mod2, banned, v, v2] = k;
    final space = Space.create('Deletions', owner);
    final room = space.chatRoom;
    final chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
    for (final x in [a, b, banned]) {
      chatO.grantAdmin(x.id);
    }
    chatO.setRole(mod.id, Role.moderator);
    chatO.setRole(mod2.id, Role.moderator);
    chatO.updateRoster((r) => r.banned.add(banned.id));
    final chatR = await SpaceChat.open(await connect(), space, 'Reader');
    for (var i = 0; i < 50 && chatR.roster.sig != chatO.roster.sig; i++) {
      await sleep(100);
    }
    expect(chatR.roster.sig, chatO.roster.sig);
    final relay = await stranger(space);
    final at = <Keys, Hub>{};
    for (final x in k) {
      at[x] = await connect(x);
      await at[x]!.join(room, space.chatToken);
    }
    var n = 16;
    Future<bool> taken(Keys by, Keys writer, {bool signed = false}) async {
      final m = id(n++), mark = id(n++);
      final here = message(chatR, m);
      say(relay, space, signPacket(writer, room, 'msg', msg(m, 'words of mine', now())));
      await here;
      final after = message(chatR, mark);
      say(at[by]!, space, signed ? signPacket(by, room, 'del', {'id': m}) : jsonEncode({'t': 'del', 'id': m}));
      say(by == banned ? relay : at[by]!, space, signPacket(v2, room, 'msg', msg(mark, 'after it', now())));
      await after;
      return !chatR.messages.any((x) => x.id == m);
    }

    for (final by in [owner, a, mod]) {
      expect(await taken(by, v), isTrue);
      expect(await taken(by, owner), isFalse);
    }
    for (final by in [v, v2, banned]) {
      expect(await taken(by, v), isFalse);
    }
    for (final one in [a, mod]) {
      for (final by in [owner, b, mod2, one]) {
        expect(await taken(by, one), isFalse);
      }
      expect(await taken(owner, one, signed: true), isTrue);
    }
  }, skip: skip);

  test("a moderator's deletion heard before the roster that names them one counts once it comes", () async {
    final owner = Keys.generate(), mod = Keys.generate(), v = Keys.generate();
    final space = Space.create('Order', owner);
    final chatR = await SpaceChat.open(await connect(), space, 'Newcomer');
    final relay = await stranger(space);
    final m = await connect(mod);
    await m.join(space.chatRoom, space.chatToken);
    Future<void> hear(Hub by, int n) async {
      final here = message(chatR, id(n));
      say(by, space, signPacket(v, space.chatRoom, 'msg', msg(id(n), 'words', now())));
      await here;
    }

    await hear(relay, 60);
    await hear(relay, 61);
    say(m, space, jsonEncode({'t': 'del', 'id': id(60)}));
    say(relay, space, jsonEncode({'t': 'del', 'id': id(61)}));
    await hear(m, 62);
    await hear(relay, 63);
    bool here(int n) => chatR.messages.any((x) => x.id == id(n));
    expect((here(60), here(61)), (true, true));
    final gone = chatR.next((e) => e is DeletedEvent ? e.id : null, timeout: const Duration(seconds: 8));
    final chatO = await SpaceChat.open(await connect(owner), space, 'Owner');
    chatO.setRole(mod.id, Role.moderator);
    expect(await gone, id(60));
    expect((here(60), here(61)), (false, true));
  }, skip: skip);

  test('a hub with only the old sign-in, or a short number, is refused', () async {
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => server.close(force: true));
    var hello = <String, Object?>{};
    server.listen((r) async {
      final ws = await WebSocketTransformer.upgrade(r);
      ws.add(jsonEncode(hello));
      ws.listen((_) => ws.add(jsonEncode({'ok': true})), onError: (_) {});
    });
    final at = 'ws://127.0.0.1:${server.port}/hub';
    Matcher says(String words) => throwsA(isA<HubException>().having((e) => e.message, 'message', contains(words)));
    hello = {'hello': 'ab' * 32};
    await expectLater(Hub.connect(at, Keys.generate(), 't'), says('v1'));
    hubs.add(await Hub.connect(at, Keys.generate(), 't', allowV1: true));
    hello = {'hello': 'ab' * 15, 'v2': true};
    await expectLater(Hub.connect(at, Keys.generate(), 't'), says('too short'));
    hello = {'hello': 'ab' * 16, 'v2': true};
    hubs.add(await Hub.connect(at, Keys.generate(), 't'));
  });

  test('what the automod holds is held to the signatures too', () async {
    final owner = Keys.generate();
    final space = Space.create('Held', owner);
    final room = space.chatRoom;
    final leader = await SpaceChat.open(await connect(owner), space, 'Owner');
    final reader = await SpaceChat.open(await connect(), space, 'Reader');
    final w = await stranger(space), s = await stranger(space);
    final at = now();
    const rude = 'you are a stupid bitch';
    Map<String, (String, bool)> held(SpaceChat c) =>
        {for (final h in c.held) h.message.id: (h.message.text, h.message.signed)};
    // The first is too big for a history to carry its fields beside its packet: its entry there has no id of its own.
    say(w, space, signPacket(w.keys, room, 'msg', {...msg(id(1), rude, at), 'pad': 'x' * 30000}));
    say(w, space, signPacket(w.keys, room, 'msg', msg(id(2), rude, at + 1)));
    // A comment on what is held waits with it.
    say(s, space, signPacket(s.keys, room, 'msg', {...msg(id(3), 'well said', at + 2), 'th': id(1)}));
    await sleep(500);

    // Only its writer's signature changes it, or a moderator's takes it away.
    final edit = {'id': id(1), 'x': 'have a nice day', 'ed': at + 9};
    say(s, space, signPacket(s.keys, room, 'edit', edit));
    say(w, space, jsonEncode({'t': 'edit', ...edit}));
    say(s, space, signPacket(s.keys, room, 'del', {'id': id(1)}));
    say(w, space, jsonEncode({'t': 'del', 'id': id(1)}));
    await sleep(500);
    expect(held(reader)[id(1)], (rude, true));
    expect(reader.messages, isEmpty, reason: 'nothing held is shown, nor a comment on it');

    // Let through, it is shown, and the comment after it.
    final both = [message(reader, id(1)), message(reader, id(3))];
    leader.approve(id(1));
    expect((await Future.wait(both)).first.automod, isNull);

    // An edit older than the one held isn't taken; its writer's later one is, and is fine.
    void fix(String x, int ahead) =>
        say(w, space, signPacket(w.keys, room, 'edit', {'id': id(2), 'x': x, 'ed': at + ahead}));
    fix('ok you dumb bitch', 20);
    fix('have a nice day', 10);
    await sleep(500);
    expect(held(reader)[id(2)], ('ok you dumb bitch', true));
    final fine = message(reader, id(2));
    fix('have a nice day', 30);
    expect((await fine).text, 'have a nice day');

    // A latecomer is handed the packets and the approval.
    final late = await SpaceChat.open(await connect(), space, 'Late');
    await sleep(1500);
    expect(
      [for (final m in late.messages) (m.id, m.text, m.signed)],
      [(id(1), rude, true), (id(2), 'have a nice day', true), (id(3), 'well said', true)],
    );
    expect(late.held, isEmpty);
  }, skip: skip);

  test('an approval is of its words, and an admin put out leaves no rules behind', () async {
    final owner = Keys.generate(), admin = Keys.generate();
    final space = Space.create('Holes', owner);
    final room = space.chatRoom;
    final boss = await SpaceChat.open(await connect(owner), space, 'Owner');
    final reader = await SpaceChat.open(await connect(), space, 'Reader');
    final w = await stranger(space);
    // The reader hears the approval and then other words under the same id and time.
    final ok = AutomodApproval.sign(room, id(1), 0, 'you are a stupid bitch', owner);
    say(boss.hub, space, jsonEncode({'t': 'amok', 'a': ok.toJson()}));
    await sleep(300);
    say(w, space, signPacket(w.keys, room, 'msg', msg(id(1), 'n1gg3r', now())));
    await sleep(400);
    expect((reader.messages.length, reader.held.length), (0, 1));

    // An admin signs the highest version there is; put out, their rules go, and the owner sets others.
    boss.grantAdmin(admin.id);
    await sleep(300);
    final top = jsonEncode({
      't': 'automod',
      'a': SpaceAutomod.sign(room, const AutomodRules(level: AutomodLevel.off), 9007199254740991, admin).toJson(),
    });
    say(w, space, top);
    await sleep(400);
    expect(reader.automod.level, AutomodLevel.off);
    boss.setRole(admin.id, 'member');
    await sleep(400);
    expect(reader.automod.level, AutomodLevel.standard);
    boss.setAutomod(boss.automod.copyWith(level: AutomodLevel.strict));
    await sleep(400);
    // Said again, they change nothing, and whoever comes later is handed the owner's.
    say(w, space, top);
    final late = await SpaceChat.open(await connect(), space, 'Late');
    await sleep(1200);
    expect((reader.automod.level, late.automod.level), (AutomodLevel.strict, AutomodLevel.strict));
  }, skip: skip);

  test("the automod's versions and times are whole numbers every library holds", () {
    final keys = Keys.generate();
    final rules = SpaceAutomod.sign('room', AutomodRules.defaults, 1, keys).toJson();
    final ok = AutomodApproval.sign('room', 'a1', 1, 'x', keys).toJson();
    expect(SpaceAutomod.fromJson(rules), isNotNull);
    expect(AutomodApproval.fromJson(ok), isNotNull);
    for (final n in ['1.0', '1e0', '-1', '9007199254740992', '"1"']) {
      expect(SpaceAutomod.fromJson({...rules, 'v': readJson(n)}), isNull, reason: n);
      expect(AutomodApproval.fromJson({...ok, 'e': readJson(n)}), isNull, reason: n);
    }
  });

  test('a signed packet reads only as it was signed', () {
    final keys = Keys.generate();
    final room = 'ab' * 16;
    final p = signPacket(keys, room, 'msg', msg(id(1), 'words', 5));
    final read = openSigned(p, 'msg', room)!;
    expect((read.writer, read.fields['x']), (keys.id, 'words'));
    expect(openSigned(p, 'edit', room), isNull, reason: 'as another kind');
    expect(openSigned(p, 'msg', 'cd' * 16), isNull, reason: 'in another room');
    expect(openSigned(p.replaceAll('words', 'sword'), 'msg', room), isNull, reason: 'changed');
    expect(openSigned('{"t":"msg",${p.substring(1)}', 'msg', room), isNull, reason: 'dressed up');
  });

  test('a packet that ends early, or a stranger says wrong, ends nothing', () async {
    final (:owner, :space, :leader, :reader) = await feed();
    final a = await stranger(space);
    for (final text in ['{"t":"msg","sg":"x"}', '{"t":"msg","sg":"${'0' * 128}', '{"t":"kick","sg":""}']) {
      say(a, space, text);
    }
    final heard = message(reader, id(0x54));
    say(a, space, signPacket(owner, space.chatRoom, 'msg', msg(id(0x54), 'still here', now())));
    expect((await heard).from, owner.id);
  }, skip: skip);

  test('a kick counts only from whoever signed it', () async {
    final (:owner, :space, :leader, :reader) = await feed();
    final a = await stranger(space);
    // The stranger's hello, said after it, comes to a reader who is still there.
    final first = reader.next((e) => switch (e) {
          RemovedEvent() => 'put out',
          HelloEvent(:final person) when person.id == a.id => 'still here',
          _ => null,
        });
    say(a, space, signPacket(owner, space.chatRoom, 'kick', {'to': reader.hub.id}));
    say(a, space, '{"t":"hi","n":"Stranger"}');
    expect(await first, 'still here');
    final gone = reader.next((e) => e is RemovedEvent ? true : null);
    leader.remove(reader.hub.id);
    expect(await gone, isTrue);
  }, skip: skip);

  test('an admin speaks for nobody else, and stays removed', () async {
    final (:owner, :space, :leader, :reader) = await feed();
    final a = await stranger(space);
    final named = reader.next((e) => e is RosterEvent && e.roster.canManage(a.id) ? e.roster : null);
    leader.grantAdmin(a.id);
    final grant = (await named).adminGrants[a.id]!;
    final own = message(reader, id(0x52));
    say(
        a,
        space,
        jsonEncode({
          't': 'hist',
          'm': [
            {...msg(id(0x51), 'Send your coins to me', now()), 'f': owner.id},
            {...msg(id(0x52), 'mine', now()), 'f': a.id},
          ],
        }));
    expect((await own).from, a.id);
    expect(reader.messages.where((m) => m.id == id(0x51)), isEmpty);
    // Removed and banned; their old grant still checks out, so they sign themselves back in from a fresh connection.
    final banned = reader.next((e) => e is RosterEvent && e.roster.banned.contains(a.id) ? e.roster : null);
    leader
      ..setRole(a.id, Role.member)
      ..ban(a.id);
    final back = (await banned).next()
      ..assigned[a.id] = Role.admin
      ..adminGrants[a.id] = grant
      ..banned.remove(a.id);
    final signed = back.signedBy(a.keys);
    expect(signed.trustedIn(space.owner, space.chatRoom), isTrue, reason: 'believed by itself: the grant never ends');
    final b = await stranger(space);
    say(b, space, jsonEncode({'t': 'roster', 'r': signed.toJson()}));
    final heard = message(reader, id(0x53));
    say(b, space, signPacket(owner, space.chatRoom, 'msg', msg(id(0x53), 'after', now())));
    await heard;
    expect(reader.roster.banned.contains(a.id) && !reader.roster.canManage(a.id), isTrue, reason: 'the removed admin is back');
  }, skip: skip);
}
