// Pushes as ../vectors/push.json holds every Uplink library to them (js/test/push.test.ts), and a chat's side of them
// against a hub of the test's own.
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:test/test.dart';
import 'package:uplink_sdk/uplink_sdk.dart';

final v = jsonDecode(File('../vectors/push.json').readAsStringSync()) as Map<String, Object?>;
final keys = PushKeys.of(fromHex(v['key'] as String));

Map<String, Object?> hintJson(Hint h) => {
      'id': h.id,
      'from': h.from,
      'n': h.name,
      'at': h.at,
      'kinds': [for (final k in h.kinds) k.name],
      'to': h.to,
      'rp': h.replyTo,
      'th': h.thread,
    };

List<PushKind> kindsOf(Object? l) => [for (final k in l as List) PushKind.values.byName(k as String)];

List<Map<String, Object?>> cases(String part) => (v[part] as List).cast<Map<String, Object?>>();

/// A hub of the test's own: one room for everyone in it, push registrations answered ok where it says it takes pushes,
/// and every JSON frame with "push" kept in [frames], with who sent it in `by`.
class PushHub {
  PushHub._(this._server, this.push);

  static Future<PushHub> start({bool push = true}) async {
    final h = PushHub._(await HttpServer.bind(InternetAddress.loopbackIPv4, 0), push);
    h._server.listen(h._serve);
    return h;
  }

  final HttpServer _server;
  final bool push;
  final frames = <Map<String, Object?>>[];
  final _conns = <String, WebSocket>{};

  String get url => 'ws://127.0.0.1:${_server.port}/hub';

  Future<void> close() => _server.close(force: true);

  Future<void> _serve(HttpRequest r) async {
    final ws = await WebSocketTransformer.upgrade(r);
    ws.add(jsonEncode({'hello': 'ab' * 16, 'v2': true, if (push) 'push': true}));
    String? id;
    ws.listen((data) {
      if (id == null) {
        id = (jsonDecode(data as String) as Map)['id'] as String;
        _conns[id!] = ws;
        ws.add(jsonEncode({'ok': true}));
        return;
      }
      if (data is List<int>) {
        // A packet to the room: to everyone else in it, from this name.
        final b = Uint8List.fromList(data);
        final payload = b[0] == FrameKind.toRoomOne ? b.sublist(33) : b.sublist(17);
        final out = [FrameKind.toRoom, ...b.sublist(1, 17), ...fromHex(id!), ...payload];
        for (final e in _conns.entries) {
          if (e.key != id) e.value.add(out);
        }
        return;
      }
      final o = jsonDecode(data as String) as Map<String, Object?>;
      if (o['join'] is String) {
        ws.add(jsonEncode({'room': o['join'], 'ok': true, 'members': <String>[]}));
        return;
      }
      final kind = o['push'];
      if (kind is! String) return;
      frames.add({'by': id, ...o});
      if (push && (kind == 'reg' || kind == 'unreg')) {
        ws.add(jsonEncode({'push': 'ok', 'about': kind, if (o['s'] != null) 's': o['s']}));
      }
    }, onError: (_) {});
  }

  List<Map<String, Object?>> sent(String by, String kind) =>
      frames.where((f) => f['by'] == by && f['push'] == kind).toList();
}

Future<void> until(String what, bool Function() ok) async {
  for (var i = 0; i < 300; i++) {
    if (ok()) return;
    await Future<void>.delayed(const Duration(milliseconds: 10));
  }
  fail('never: $what');
}

void main() {
  test('the keys and buckets are the vectors', () {
    expect(keys.scope, v['scope']);
    expect(keys.token, v['token']);
    expect(toHex(keys.hintKey), v['hint_key']);
    expect(toHex(keys.replyKey), v['reply_key']);
    for (final b in cases('buckets')) {
      expect(keys.bucket(b['id'] as String), b['bucket']);
    }
    expect(PushKeys.of(Space.fromLink(v['space_link'] as String).key).scope, v['scope']);
  });

  test('kept push keys are the vectors', () {
    final k = v['kept'] as Map<String, Object?>;
    expect(keys.toJson(), k['json']);
    expect(jsonEncode(keys.toJson()), k['text']);
    for (final j in [k['json'], jsonDecode(k['text'] as String)]) {
      final back = PushKeys.fromJson(j)!;
      expect((back.scope, back.token, toHex(back.hintKey), toHex(back.replyKey)),
          (keys.scope, keys.token, toHex(keys.hintKey), toHex(keys.replyKey)));
      expect(openHintBase64(back, cases('sealed').first['h'] as String), isNotNull);
    }
    for (final c in (k['refused'] as List).cast<Map<String, Object?>>()) {
      expect(PushKeys.fromJson(c['json']), isNull, reason: c['about'] as String);
    }
  });

  test('hints seal byte for byte, and open', () {
    for (final c in cases('sealed')) {
      final signer = Keys.fromHex(c['signer'] as String);
      final i = c['hint'] as Map<String, Object?>;
      final h = Hint(
        id: i['id'] as String,
        name: i['n'] as String,
        at: i['at'] as int,
        kinds: kindsOf(i['kinds']),
        to: (i['to'] as List).cast<String>(),
        replyTo: i['rp'] as String?,
        thread: i['th'] as String?,
      );
      final sealed = sealHintWithNonce(keys, signer, h, fromHex(c['nonce'] as String));
      expect(base64.encode(sealed), c['h'], reason: c['about'] as String);
      expect(hintFrame(keys, h, sealed), c['frame'], reason: c['about'] as String);
      expect(hintJson(openHintBase64(keys, c['h'] as String)!), c['opened'], reason: c['about'] as String);
    }
  });

  test('what opens is the vectors', () {
    for (final c in cases('opens')) {
      final h = openHintBase64(keys, c['h'] as String);
      expect(h == null ? null : hintJson(h), c['opened'], reason: c['about'] as String);
    }
  });

  test('what shows, to whom, is the vectors', () {
    for (final c in cases('shows')) {
      final roster = Roster.fromJson(c['roster'])!;
      final h = openHintBase64(keys, c['h'] as String)!;
      final got = hintShows(h, me: c['me'] as String, roster: roster, wants: kindsOf(c['wants']), now: v['now'] as int);
      expect(got?.name, c['shows'], reason: c['about'] as String);
    }
  });

  test('the frames are the vectors', () {
    for (final c in cases('registrations')) {
      final r = c['reg'] as Map<String, Object?>;
      final reg = PushRegistration(
        platform: r['platform'] as String,
        token: r['token'] as String,
        wants: kindsOf(r['wants']),
        env: r['env'] as String?,
        app: r['app'] as String?,
        ios: r['ios'] as String?,
      );
      Map<String, Object?>? got;
      try {
        got = regFrame(keys, reg, c['me'] as String);
      } on ArgumentError {
        got = null;
      }
      expect(got, c['frame'], reason: c['about'] as String);
    }
    expect(unregFrame(keys.scope), v['unreg']);
    expect(unregFrame(null), v['unreg_all']);
  });

  group('a chat', () {
    late PushHub hub;
    final hubs = <Hub>[];
    Future<SpaceChat> chat(Keys k, Space space, String name) async {
      final h = await Hub.connect(hub.url, k, 't');
      hubs.add(h);
      return SpaceChat.open(h, space, name);
    }

    tearDown(() async {
      for (final h in hubs) {
        await h.close();
      }
      hubs.clear();
      await hub.close();
    });

    test("a leader's post and a reply hand the relay hints that say nothing but whom to wake", () async {
      hub = await PushHub.start();
      final owner = Keys.generate(), reader = Keys.generate();
      final space = Space.create('Signals', owner);
      final chatO = await chat(owner, space, 'Leader');
      final chatR = await chat(reader, space, 'Reader');
      final p = chatO.pushKeys;

      await chatO.registerPush(
          const PushRegistration(platform: 'fcm', token: 'tok-1', wants: [PushKind.leaderPost, PushKind.replyToMe]));
      expect(hub.sent(owner.id, 'reg'), [
        {
          'by': owner.id,
          'push': 'reg',
          's': p.scope,
          'st': p.token,
          'p': 'fcm',
          'tok': 'tok-1',
          'w': ['lp', 'rm'],
          'rb': p.bucket(owner.id)
        },
      ]);

      final post = await chatO.send('Long BTC at 97k');
      await until('the post\'s hint', () => hub.sent(owner.id, 'hint').length == 1);
      final lp = hub.sent(owner.id, 'hint').single;
      // The sealed hint (h) is random base64, which may hold any three letters: only the rest is looked at for words.
      expect(jsonEncode({...lp}..remove('h')), isNot(contains('97k')));
      expect(lp['w'], ['lp']);
      expect(lp.containsKey('rb'), false);
      final opened = openHintBase64(p, lp['h'] as String)!;
      expect([
        opened.id,
        opened.from,
        opened.kinds,
        opened.to
      ], [
        post.id,
        owner.id,
        [PushKind.leaderPost],
        <String>[]
      ]);
      expect(hintShows(opened, me: reader.id, roster: chatR.roster, wants: [PushKind.leaderPost]), PushKind.leaderPost);

      await until('the post, heard', () => chatR.messages.any((m) => m.id == post.id));
      final comment = await chatR.send('Why 97?', thread: post.id);
      await until('the comment\'s hint', () => hub.sent(reader.id, 'hint').length == 1);
      final rm = hub.sent(reader.id, 'hint').single;
      expect(rm['rb'], [p.bucket(owner.id)]);
      final reply = openHintBase64(p, rm['h'] as String)!;
      expect([
        reply.id,
        reply.to,
        reply.thread
      ], [
        comment.id,
        [owner.id],
        post.id
      ]);
      expect(hintShows(reply, me: owner.id, roster: chatO.roster, wants: [PushKind.replyToMe]), PushKind.replyToMe);

      // A reply to a comment wakes the comment's writer: the parent's, at any depth.
      await until('the comment, heard', () => chatO.messages.any((m) => m.id == comment.id));
      final answer = await chatO.send('Support', thread: post.id, replyTo: comment.id);
      await until('the answer\'s hint', () => hub.sent(owner.id, 'hint').length == 2);
      final back = openHintBase64(p, hub.sent(owner.id, 'hint').last['h'] as String)!;
      expect([
        back.id,
        back.to,
        back.kinds
      ], [
        answer.id,
        [reader.id],
        [PushKind.replyToMe]
      ]);

      // A member's own post wakes nobody; nor a comment answering oneself; nor what the automod holds.
      final before = hub.frames.length;
      await chatR.send('gm');
      await chatO.send('me again', thread: post.id, replyTo: post.id);
      final held = await chatR.send('you are a stupid bitch', thread: post.id);
      expect(held.automod?.action, AutomodAction.hold);
      await expectLater(chatR.send('kill yourself', thread: post.id), throwsA(isA<AutomodBlocked>()));
      await chatO.unregisterPush();
      expect(hub.frames.length, before + 1);
      expect(hub.frames.last, {'by': owner.id, 'push': 'unreg', 's': p.scope});
    });

    test('put out of the space, a device takes itself off its pushes', () async {
      hub = await PushHub.start();
      final owner = Keys.generate(), reader = Keys.generate();
      final space = Space.create('Kick', owner);
      final chatO = await chat(owner, space, 'Owner');
      final chatR = await chat(reader, space, 'Reader');
      final removed = chatR.next((e) => e is RemovedEvent ? true : null);
      chatO.remove(reader.id);
      await removed;
      await until('the unregistering', () => hub.sent(reader.id, 'unreg').length == 1);
      expect(hub.sent(reader.id, 'unreg').single['s'], chatR.pushKeys.scope);
    });

    test('a relay that sends no pushes is told nothing, and refuses a registration', () async {
      hub = await PushHub.start(push: false);
      final owner = Keys.generate();
      final c = await chat(owner, Space.create('Plain', owner), 'Leader');
      await c.send('A post');
      await expectLater(
        c.registerPush(PushRegistration(platform: 'apns', token: 'ab' * 32, wants: const [PushKind.leaderPost])),
        throwsA(isA<HubException>().having((e) => e.message, 'message', contains('sends no pushes'))),
      );
      await Future<void>.delayed(const Duration(milliseconds: 50));
      expect(hub.frames, isEmpty);
    });
  });
}
