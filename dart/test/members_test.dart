// Members-only spaces: held to ../vectors/members.json, and run against a relay in this process: a removed member,
// given every raw packet said after, opens none; all, fromJoin and lastDays give a newcomer what they say; an open space
// says what it always did.
@TestOn('vm')
library;

import 'dart:convert';
import 'dart:io';

import 'package:test/test.dart';
import 'package:uplink_sdk/uplink_sdk.dart';

import 'relay.dart';

void main() {
  final v = jsonDecode(File('../vectors/members.json').readAsStringSync()) as Map<String, Object?>;
  final keysV = v['keys'] as Map<String, Object?>;
  final sp = v['space'] as Map<String, Object?>;
  final owner = Keys.fromHex(keysV['owner'] as String);
  final member = Keys.fromHex(keysV['member'] as String);
  final room = sp['chat_room'] as String;

  test('the room, bound to its owner, and no link', () {
    expect(owner.publicHex, sp['owner']);
    expect(membersBase(sp['seed'] as String), sp['base']);
    expect(membersRoom(sp['base'] as String, sp['owner'] as String), room);
    final s = Space(seed: sp['seed'] as String, name: 'x', owner: sp['owner'] as String, membersOnly: true);
    expect(s.chatRoom, room);
    expect(() => s.link, throwsStateError);
    expect(Space(seed: sp['seed'] as String, name: 'x', owner: sp['owner'] as String).chatRoom, sp['open_chat_room']);
    expect(() => Space(seed: sp['seed'] as String, name: 'x', membersOnly: true), throwsArgumentError);
  });

  test('the members, the list, its signature', () {
    final ms = v['members'] as Map<String, Object?>;
    final members = [for (final e in ms['entries'] as List) Member.of(e)!];
    expect(jsonEncode([for (final m in members) m.entry]), ms['json']);
    expect(membersDigest(members), ms['digest']);
    final lv = v['list'] as Map<String, Object?>;
    final l = MemberList.fromJson(readJson(lv['json'] as String))!;
    expect(utf8.decode(l.signedBytes()), lv['signed']);
    expect(jsonEncode(l.toJson()), lv['json']);
    expect(toHex(owner.sign(lv['signed'] as String)), lv['sig']);
  });

  test('a box, a frame, an invite key', () {
    final b = v['box'] as Map<String, Object?>;
    final epoch = b['epoch'] as int;
    final k = EpochKey(fromHex(b['key'] as String), b['at'] as int);
    expect(toHex(boxKey(owner, member.public, room, epoch)), b['box_key']);
    final sealed = sealBox(owner, member.publicHex, room, epoch, k, fromHex(b['nonce'] as String));
    expect(sealed, b['box']);
    final got = openBox(member, owner.publicHex, room, epoch, sealed)!;
    expect(toHex(got.key), b['key']);
    expect(got.at, k.at);
    expect(openBox(member, owner.publicHex, room, epoch + 1, sealed), isNull);
    final f = v['frame'] as Map<String, Object?>;
    final fk = fromHex(f['key'] as String);
    final fr = sealFrame(f['epoch'] as int, fk, utf8.encode(f['clear'] as String), fromHex(f['nonce'] as String));
    expect(toHex(fr), f['frame']);
    expect(utf8.decode(openFrame(fk, fr)!), f['clear']);
    expect(frameEpoch(fr), f['epoch']);
    expect(toHex(inviteKey(owner, member.public)), v['invite_key']);
  });

  test('the epochs each policy owes', () {
    for (final c in (v['owed'] as List).cast<Map<String, Object?>>()) {
      final p = c['policy'] as Map<String, Object?>;
      final policy = switch (p['kind']) {
        'all' => HistoryPolicy.all,
        'fromJoin' => HistoryPolicy.fromJoin,
        _ => HistoryPolicy.lastDays(p['days'] as int),
      };
      final m = c['member'] as Map<String, Object?>;
      final epochs = [for (final e in (c['epochs'] as List).cast<Map<String, Object?>>()) (e['e'] as int, e['at'] as int)];
      expect(owedEpochs(policy, m['joinEpoch'] as int, m['joinedAt'] as int, epochs, manager: c['manager'] == true),
          c['owed'], reason: '$c');
    }
  });

  test('which list replaces which, and what is read as one', () {
    for (final c in (v['order'] as List).cast<Map<String, Object?>>()) {
      final l = MemberList.fromJson(readJson(c['list'] as String));
      final h = c['held'];
      final held = h is String ? MemberList.fromJson(readJson(h)) : null;
      expect(l != null && l.replaces(held, sp['owner'] as String, room), c['takes'] == true, reason: '${c['why']}');
    }
    for (final c in (v['reads'] as List).cast<Map<String, Object?>>()) {
      Object? j;
      try {
        j = readJson(c['json'] as String);
      } on FormatException {
        j = null;
      }
      expect(MemberList.fromJson(j) != null, c['read'] == true, reason: '${c['why']}');
    }
  });

  test('lastDays: a newcomer is given the epochs that ended within those days', () {
    final o = Keys.generate();
    final space = Space.createMembersOnly('Days', o);
    final st = MembersState(o.publicHex, space.chatRoom);
    const t0 = 1700000000000;
    st.apply(planUpdate(st, o, t0, policy: HistoryPolicy.lastDays(3)));
    for (var d = 1; d <= 5; d++) {
      st.apply(planUpdate(st, o, t0 + d * dayMs, rotate: true));
    }
    final carol = Keys.generate();
    final u = planUpdate(st, o, t0 + 5 * dayMs + 3600000, add: [carol.publicHex]);
    final got = [
      for (final b in u.boxes)
        if (b.id == carol.id) b.epoch,
    ]..sort();
    for (final b in u.boxes.where((b) => b.id == carol.id)) {
      expect(openBox(carol, o.publicHex, space.chatRoom, b.epoch, b.box), isNotNull);
    }
    expect(got, [3, 4, 5, 6]);
    expect(u.list.epoch, 6);
  });

  group('with a relay', () {
    late Relay relay;
    setUp(() async => relay = await Relay.start());
    tearDown(() => relay.close());

    test('kept push keys follow the members\' key', () async {
      List<PushKeys> told(Tester t) => [for (final e in t.events) if (e is PushKeysEvent) e.keys];
      String fields(PushKeys k) => jsonEncode(k.toJson());
      final ownerKeys = Keys.generate();
      final space = Space.createMembersOnly('Paid', ownerKeys);
      final o = await Tester.connect(relay, ownerKeys);
      await o.open(space);
      final alice = await Tester.connect(relay);
      final bob = await Tester.connect(relay);
      o.chat.addMembers([alice.keys.publicHex, bob.keys.publicHex]);
      await alice.openInvite();
      await settle();
      // What Alice's app keeps, with no registration: the push keys, not the space's key.
      final before = jsonEncode(alice.chat.pushKeys.toJson());
      expect(before, isNot(contains(toHex(space.key))));
      expect(told(alice), isEmpty, reason: 'told of at open');

      o.chat.removeMember(bob.keys.id);
      await eventually(() => told(alice).isNotEmpty && told(o).length == 2);
      final t = told(alice);
      expect(t, hasLength(1));
      expect(t.single.scope, isNot((jsonDecode(before) as Map)['s']));
      expect(fields(t.single), fields(alice.chat.pushKeys));
      // The owner made the first key with the first members, then the next: told of each.
      expect(fields(told(o).last), fields(t.single));

      // Kept as text, read back in a background handler, they open a hint said after the turn; those kept before don't.
      final after = PushKeys.fromJson(jsonDecode(jsonEncode(t.single.toJson())))!;
      final old = PushKeys.fromJson(jsonDecode(before))!;
      final hintsFrom = relay.hints.length;
      await o.chat.send('after');
      await eventually(() => relay.hints.length > hintsFrom);
      final (scope, h, _) = relay.hints[hintsFrom];
      expect(scope, after.scope);
      expect(openHintBase64(after, h)?.from, o.keys.id, reason: 'opens with the kept keys');
      expect(openHintBase64(old, h), isNull, reason: 'opens with keys kept before');
    });

    test('a removed member opens nothing said after', () async {
      final ownerKeys = Keys.generate();
      final space = Space.createMembersOnly('Paid', ownerKeys);
      final o = await Tester.connect(relay, ownerKeys);
      await o.open(space);
      final alice = await Tester.connect(relay);
      final bob = await Tester.connect(relay);
      final l = o.chat.addMembers([alice.keys.publicHex, bob.keys.publicHex]);
      expect((l.version, l.count), (1, 2));
      await alice.openInvite();
      await bob.openInvite();
      const reg = PushRegistration(platform: 'fcm', token: 'device', wants: [PushKind.leaderPost, PushKind.replyToMe]);
      await alice.chat.registerPush(reg);
      await bob.chat.registerPush(reg);
      final before = await o.chat.send('before');
      await eventually(() => bob.texts.contains('before') && alice.texts.contains('before'));
      expect(relay.hints.last.$3, contains(bob.keys.id), reason: 'a hint wakes Bob while he is a member');
      final bobPush = bob.chat.pushKeys;
      final bobState = MembersState.fromJson(bob.chat.membersState, space.owner, space.chatRoom);
      expect(bobState.keys, isNotEmpty);
      // What is on its way from before is let land first: Bob was a member when it was said.
      await settle();
      final from = relay.frames.length;
      final l2 = o.chat.removeMember(bob.keys.id);
      expect(l2.epoch, 2);
      expect(l2.out, [bob.keys.id]);
      await eventually(() => bob.removed);
      // Alice sends only once she holds the new epoch's key: until then her install rightly refuses to send.
      await eventually(() => MembersState.fromJson(alice.chat.membersState, space.owner, space.chatRoom).newestKey == 2);
      final hintsFrom = relay.hints.length;
      final afterPost = await o.chat.send('after');
      await alice.chat.send('after too');
      await eventually(() => alice.texts.contains('after'));
      // Threads at every depth, and reactions, go under the epoch too.
      final comment = await alice.chat.send('a comment', thread: before.id);
      await eventually(() => o.texts.contains('a comment'));
      final reply = await o.chat.send('a reply', thread: comment.id);
      await o.chat.send('a reply to the reply', thread: reply.id);
      o.chat.react(afterPost.id, '👍');
      await eventually(
          () => alice.texts.contains('a reply to the reply') && alice.chat.reactions(afterPost.id).isNotEmpty);
      expect(alice.chat.tree(before.id)!.children[0].children[0].children[0].message?.text, 'a reply to the reply');
      await settle();
      // Pushes: Alice followed the key to its new scope; Bob is left where nobody hints, and opens none of them.
      final alicePush = alice.chat.pushKeys;
      expect(alicePush.scope, isNot(bobPush.scope));
      final hints = relay.hints.sublist(hintsFrom);
      expect(hints.any((x) => x.$3.contains(alice.keys.id)), isTrue);
      for (final (_, h, to) in hints) {
        expect(to, isNot(contains(bob.keys.id)), reason: 'a hint wakes Bob');
        expect(openHintBase64(bobPush, h), isNull, reason: 'a hint Bob opens');
        expect(openHintBase64(alicePush, h), isNotNull);
      }
      final tried = [space.key, for (final k in bobState.keys.values) k.key];
      final after = relay.frames.sublist(from);
      expect(after, isNotEmpty);
      for (final (_, payload) in after) {
        final e = frameEpoch(payload)!;
        if (e > 0) {
          for (final k in tried) {
            expect(openFrame(k, payload), isNull, reason: 'epoch $e opens for Bob');
          }
          continue;
        }
        final j = readJson(utf8.decode(openFrame(space.key, payload)!)) as Map<String, Object?>;
        expect(['members', 'mpage', 'mkeys', 'mkeys?', 'members?'], contains(j['t']));
        if (j['t'] == 'mkeys') {
          for (final x in (j['x'] as List).cast<List<Object?>>()) {
            expect(openBox(bob.keys, j['k'] as String, space.chatRoom, x[1] as int, x[2] as String), isNull);
          }
        }
      }
      expect(bob.texts, isNot(contains('after')));
    });

    Future<(Tester, Tester)> history(HistoryPolicy policy) async {
      final ownerKeys = Keys.generate();
      final space = Space.createMembersOnly('History', ownerKeys);
      final o = await Tester.connect(relay, ownerKeys);
      await o.open(space);
      o.chat.setHistoryPolicy(policy);
      final alice = await Tester.connect(relay);
      o.chat.addMember(alice.keys.publicHex);
      await alice.openInvite();
      await o.chat.send('one');
      o.chat.rotateKeys();
      await settle();
      await o.chat.send('two');
      await settle();
      final carol = await Tester.connect(relay);
      o.chat.addMember(carol.keys.publicHex);
      await carol.openInvite();
      await settle();
      await o.chat.send('three');
      await eventually(() => carol.texts.contains('three'));
      await settle();
      return (o, carol);
    }

    test('all: a newcomer reads everything', () async {
      final (_, carol) = await history(HistoryPolicy.all);
      expect(carol.texts, ['one', 'two', 'three']);
    });

    test('fromJoin: a newcomer reads only what was said after they joined', () async {
      final (o, carol) = await history(HistoryPolicy.fromJoin);
      expect(o.chat.memberList!.epoch, 4);
      expect(carol.texts, ['three']);
      final st = MembersState.fromJson(carol.chat.membersState, o.chat.space.owner, o.chat.room);
      expect(st.keys.keys, [4]);
    });

    test('an open space says what it always did', () async {
      final keys = Keys.generate();
      final space = Space.create('Open', keys);
      final p = await Tester.connect(relay, keys);
      await p.open(space);
      await p.chat.send('hello');
      await settle();
      expect(relay.frames, isNotEmpty);
      for (final (_, payload) in relay.frames) {
        expect(open(space.key, payload), isNotNull, reason: "not sealed with the space's key alone");
      }
      expect(relay.joins.every((j) => !j.containsKey('mo')), isTrue);
      expect(p.chat.memberList, isNull);
      expect(space.link, isNotEmpty);
      expect(() => p.chat.addMember(keys.publicHex), throwsStateError);
    });
  });
}
