// Members-only spaces: held to ../vectors/members.json, and run against a relay in this process: a removed member,
// given every raw packet said after, opens none; all, fromJoin and lastDays give a newcomer what they say; an open space
// says what it always did.
@TestOn('vm')
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:test/test.dart';
import 'package:uplink_sdk/uplink_sdk.dart';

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
    late _Relay relay;
    setUp(() async => relay = await _Relay.start());
    tearDown(() => relay.close());

    test('a removed member opens nothing said after', () async {
      final ownerKeys = Keys.generate();
      final space = Space.createMembersOnly('Paid', ownerKeys);
      final o = await _Tester.connect(relay, ownerKeys);
      await o.open(space);
      final alice = await _Tester.connect(relay);
      final bob = await _Tester.connect(relay);
      final l = o.chat.addMembers([alice.keys.publicHex, bob.keys.publicHex]);
      expect((l.version, l.count), (1, 2));
      await alice.openInvite();
      await bob.openInvite();
      const reg = PushRegistration(platform: 'fcm', token: 'device', wants: [PushKind.leaderPost, PushKind.replyToMe]);
      await alice.chat.registerPush(reg);
      await bob.chat.registerPush(reg);
      final before = await o.chat.send('before');
      await _eventually(() => bob.texts.contains('before') && alice.texts.contains('before'));
      expect(relay.hints.last.$3, contains(bob.keys.id), reason: 'a hint wakes Bob while he is a member');
      final bobPush = bob.chat.pushKeys;
      final bobState = MembersState.fromJson(bob.chat.membersState, space.owner, space.chatRoom);
      expect(bobState.keys, isNotEmpty);
      // What is on its way from before is let land first: Bob was a member when it was said.
      await _settle();
      final from = relay.frames.length;
      final l2 = o.chat.removeMember(bob.keys.id);
      expect(l2.epoch, 2);
      expect(l2.out, [bob.keys.id]);
      await _eventually(() => bob.removed);
      final hintsFrom = relay.hints.length;
      final afterPost = await o.chat.send('after');
      await alice.chat.send('after too');
      await _eventually(() => alice.texts.contains('after'));
      // Threads at every depth, and reactions, go under the epoch too.
      final comment = await alice.chat.send('a comment', thread: before.id);
      await _eventually(() => o.texts.contains('a comment'));
      final reply = await o.chat.send('a reply', thread: comment.id);
      await o.chat.send('a reply to the reply', thread: reply.id);
      o.chat.react(afterPost.id, '👍');
      await _eventually(
          () => alice.texts.contains('a reply to the reply') && alice.chat.reactions(afterPost.id).isNotEmpty);
      expect(alice.chat.tree(before.id)!.children[0].children[0].children[0].message?.text, 'a reply to the reply');
      await _settle();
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

    Future<(_Tester, _Tester)> history(HistoryPolicy policy) async {
      final ownerKeys = Keys.generate();
      final space = Space.createMembersOnly('History', ownerKeys);
      final o = await _Tester.connect(relay, ownerKeys);
      await o.open(space);
      o.chat.setHistoryPolicy(policy);
      final alice = await _Tester.connect(relay);
      o.chat.addMember(alice.keys.publicHex);
      await alice.openInvite();
      await o.chat.send('one');
      o.chat.rotateKeys();
      await _settle();
      await o.chat.send('two');
      await _settle();
      final carol = await _Tester.connect(relay);
      o.chat.addMember(carol.keys.publicHex);
      await carol.openInvite();
      await _settle();
      await o.chat.send('three');
      await _eventually(() => carol.texts.contains('three'));
      await _settle();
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
      final p = await _Tester.connect(relay, keys);
      await p.open(space);
      await p.chat.send('hello');
      await _settle();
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

Future<void> _settle() => Future.delayed(const Duration(milliseconds: 150));

Future<void> _eventually(bool Function() ok) async {
  for (var i = 0; i < 300; i++) {
    if (ok()) return;
    await Future.delayed(const Duration(milliseconds: 10));
  }
  fail('not in time');
}

class _Tester {
  _Tester(this.keys, this.hub) {
    invitesFrom(hub).listen(invites.add);
  }

  static Future<_Tester> connect(_Relay r, [Keys? keys]) async {
    final k = keys ?? Keys.generate();
    return _Tester(k, await Hub.connect(r.url, k, 't'));
  }

  final Keys keys;
  final Hub hub;
  final invites = <Invite>[];
  final events = <ChatEvent>[];
  late SpaceChat chat;

  Future<void> open(Space space, [MembersState? st]) async {
    chat = await SpaceChat.open(hub, space, 'x', members: st);
    chat.events.listen(events.add);
  }

  Future<void> openInvite() async {
    await _eventually(() => invites.isNotEmpty);
    final i = invites.last;
    await open(i.space, i.members);
  }

  List<String> get texts => [for (final m in chat.messages) m.text];
  bool get removed => events.any((e) => e is RemovedEvent);
}

/// A relay in this process: it signs in anyone, keeps what is kept, and records every room packet.
class _Relay {
  _Relay._(this._server) : url = 'ws://127.0.0.1:${_server.port}/hub';

  static Future<_Relay> start() async {
    final r = _Relay._(await HttpServer.bind(InternetAddress.loopbackIPv4, 0));
    r._server.listen((req) async {
      final ws = await WebSocketTransformer.upgrade(req);
      r._serve(ws);
    });
    return r;
  }

  final HttpServer _server;
  final String url;
  final _conns = <WebSocket, String>{};
  final _rooms = <String, Set<WebSocket>>{};
  final _kept = <String, List<Uint8List>>{};
  final _held = <String, List<Uint8List>>{};
  final frames = <(String, Uint8List)>[];
  final joins = <Map<String, Object?>>[];

  /// Push registrations by scope, and every hint handed in: its scope, its sealed `h`, and who it would wake.
  final regs = <String, Set<String>>{};
  final hints = <(String, String, List<String>)>[];

  void _serve(WebSocket ws) {
    ws.add(jsonEncode({'hello': 'ab' * 16, 'v2': true, 'one': true, 'push': true}));
    String? id;
    ws.listen((data) {
      if (id == null) {
        id = (jsonDecode(data as String) as Map)['id'] as String;
        _conns[ws] = id!;
        ws.add(jsonEncode({'ok': true}));
        for (final p in _held.remove(id) ?? const <Uint8List>[]) {
          ws.add(p);
        }
        return;
      }
      if (data is String) {
        final j = jsonDecode(data) as Map<String, Object?>;
        final join = j['join'];
        final about = j['push'];
        if (about is String) {
          final scope = j['s'] as String? ?? '';
          switch (about) {
            case 'reg':
              (regs[scope] ??= {}).add(id!);
            case 'unreg':
              regs[scope]?.remove(id);
            case 'hint':
              hints.add((scope, j['h'] as String, [...?regs[scope]?.where((x) => x != id)]));
          }
          ws.add(jsonEncode({'push': 'ok', 'about': about, 's': j['s']}));
        } else if (join is String) {
          joins.add(j);
          (_rooms[join] ??= {}).add(ws);
          ws.add(jsonEncode({'room': join, 'ok': true, 'members': []}));
          for (final k in _kept[join] ?? const <Uint8List>[]) {
            ws.add(k);
          }
        } else if (j['leave'] is String) {
          _rooms[j['leave']]?.remove(ws);
        }
        return;
      }
      final b = Uint8List.fromList(data as List<int>);
      switch (b[0]) {
        case 0x02 || 0x03 || 0x09:
          final room = toHex(b.sublist(1, 17));
          final to = b[0] == 0x09 ? toHex(b.sublist(17, 33)) : null;
          final payload = b.sublist(b[0] == 0x09 ? 33 : 17);
          if (!(_rooms[room]?.contains(ws) ?? false)) return;
          final f = Uint8List.fromList([0x02, ...b.sublist(1, 17), ...fromHex(id!), ...payload]);
          frames.add((room, payload));
          if (b[0] == 0x03) (_kept[room] ??= []).add(f);
          for (final o in _rooms[room]!) {
            if (o != ws && (to == null || _conns[o] == to)) o.add(f);
          }
        case 0x01:
          final to = toHex(b.sublist(5, 21));
          final f = Uint8List.fromList([0x01, ...fromHex(id!), ...b.sublist(21)]);
          final there = [for (final e in _conns.entries) if (e.value == to) e.key];
          if (there.isEmpty) {
            (_held[to] ??= []).add(f);
          }
          for (final o in there) {
            o.add(f);
          }
      }
    }, onDone: () {
      _conns.remove(ws);
      for (final s in _rooms.values) {
        s.remove(ws);
      }
    });
  }

  Future<void> close() => _server.close(force: true);
}
