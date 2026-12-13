// Pinned messages and comments turned off (PROTOCOL.md): the shared vectors, and the chat's own sending, on a relay kept
// in memory here (`js/test/pins.test.ts`).
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:test/test.dart';
import 'package:uplink_sdk/uplink_sdk.dart';

/// A relay in memory: what one says reaches everyone else in the room, a turn later, in order.
class _Relay {
  final _ears = <String, _FakeHub>{};
  final _queue = <void Function()>[];

  void _later(void Function() f) {
    _queue.add(f);
    if (_queue.length == 1) {
      Timer.run(() {
        while (_queue.isNotEmpty) {
          _queue.removeAt(0)();
        }
      });
    }
  }

  void speak(String from, String room, List<int> payload) => _later(() {
        for (final MapEntry(key: id, value: ear) in [..._ears.entries]) {
          if (id != from) ear._hear(RoomPacket(room, from, Uint8List.fromList(payload)));
        }
      });

  void speakTo(String from, String room, String to, List<int> payload) =>
      _later(() => _ears[to]?._hear(RoomPacket(room, from, Uint8List.fromList(payload))));

  Hub hub(Keys keys) => _ears[keys.id] = _FakeHub(keys, this);

  Future<void> settle() => Future<void>.delayed(const Duration(milliseconds: 5));
}

/// A hub that is only a door to a [_Relay].
class _FakeHub implements Hub {
  _FakeHub(this.keys, this._relay) : id = keys.id;

  @override
  final Keys keys;
  @override
  final String id;
  final _Relay _relay;
  final _events = StreamController<HubEvent>.broadcast(sync: true);

  /// A relay that takes no push hints: nothing is said for them.
  @override
  final HubInfo info = const HubInfo(react: false, roomOne: false, v2: true, now: 0, since: 0, held: 0);

  void _hear(HubEvent e) => _events.add(e);

  @override
  Stream<HubEvent> get events => _events.stream;

  @override
  bool get closed => false;

  @override
  Future<List<String>> join(
    String room,
    String token, {
    Map<String, Object?>? readOnly,
    Duration timeout = const Duration(seconds: 15),
  }) async =>
      [];

  @override
  void leave(String room) {}

  @override
  void sendRoom(String room, List<int> payload, {bool keep = false}) => _relay.speak(id, room, payload);

  @override
  void sendRoomTo(String room, String to, List<int> payload) => _relay.speakTo(id, room, to, payload);

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

/// A space in memory: its owner, a moderator, a member, and a reader.
Future<({SpaceChat o, SpaceChat m, SpaceChat w, SpaceChat r, _Relay relay, Space space})> _group() async {
  final relay = _Relay();
  final owner = Keys.generate();
  final space = Space.create('Group', owner);
  final o = await SpaceChat.open(relay.hub(owner), space, 'Owner');
  final m = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Moderator');
  final w = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Member');
  final r = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Reader');
  o.setRole(m.hub.id, Role.moderator);
  await relay.settle();
  return (o: o, m: m, w: w, r: r, relay: relay, space: space);
}

const _wait = Duration(seconds: 2);

void main() {
  test('the vectors: pins and comment switches, judged by the roster held at each point', () async {
    final v = jsonDecode(File('../vectors/pins.json').readAsStringSync()) as Map<String, Object?>;
    final space = Space.fromLink(v['link'] as String);
    final relay = _Relay();
    final chat = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Reader');
    final packets = (v['packets'] as List).cast<Map<String, Object?>>();
    var next = 0;
    for (final c in (v['checks'] as List).cast<Map<String, Object?>>()) {
      for (; next <= (c['after'] as int); next++) {
        relay.speak(packets[next]['from'] as String, space.chatRoom, seal(space.key, packets[next]['text'] as String));
      }
      await relay.settle();
      final about = c['about'];
      final shown = {for (final m in chat.messages) m.id};
      if (c['pins'] != null) expect(chat.pins, c['pins'], reason: 'pins: $about');
      for (final id in (c['shown'] as List? ?? const [])) {
        expect(shown, contains(id), reason: '$id shown: $about');
      }
      for (final id in (c['hidden'] as List? ?? const [])) {
        expect(shown, isNot(contains(id)), reason: '$id not shown: $about');
      }
      for (final MapEntry(key: id, value: open) in ((c['open'] as Map<String, Object?>?) ?? const {}).entries) {
        expect(chat.commentsOpen(id), open, reason: 'comments on $id: $about');
      }
    }
    for (final MapEntry(key: id, value: nc) in (v['noComments'] as Map<String, Object?>).entries) {
      expect(chat.messages.where((m) => m.id == id).firstOrNull?.noComments, nc, reason: 'nc of $id');
    }
  });

  test('pins: a moderator pins and unpins, everyone holds the same order, and a newcomer is handed it', () async {
    final (:o, :m, :w, :r, :relay, :space) = await _group();
    final a = await o.send('first');
    final b = await w.send('second');
    await relay.settle();
    expect(m.mayPin, isTrue);
    expect(w.mayPin, isFalse);
    expect(() => w.pin(a.id),
        throwsA(isA<NotAllowed>().having((e) => e.toString(), 'text', contains('only the owner and those who manage messages pin'))));
    final told = r.next((e) => e is PinsEvent ? e.ids : null, timeout: _wait);
    m.pin(a.id);
    expect(await told, [a.id]);
    m.pin(b.id);
    await relay.settle();
    expect(r.pins, [b.id, a.id], reason: 'the newest pin is #1');
    expect([for (final x in r.pinned) x.text], ['second', 'first']);
    o.unpin(b.id);
    await relay.settle();
    expect([o.pins, m.pins, w.pins, r.pins], [[a.id], [a.id], [a.id], [a.id]]);
    expect(() => m.pin('nothing'), throwsArgumentError);
    expect(() => m.setPins([a.id, a.id]),
        throwsA(isA<ArgumentError>().having((e) => e.message, 'message', startsWith('not a pin list'))));
    expect(() => m.setPins([for (var i = 0; i <= pinsMost; i++) 'm$i']), throwsArgumentError);
    final late = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Late');
    await relay.settle();
    await relay.settle();
    expect(late.pins, [a.id]);
  });

  test('comments off: per post, from the start or later, by its writer or a moderator, and on again', () async {
    final (:o, :m, :w, :r, :relay, :space) = await _group();
    final p = await w.send('A post with comments off', comments: false);
    expect(p.raw['nc'], isTrue);
    await relay.settle();
    expect(r.commentsOpen(p.id), isFalse);
    await expectLater(r.send('a comment', thread: p.id),
        throwsA(isA<NotAllowed>().having((e) => e.toString(), 'text', contains('comments are turned off on this post'))));
    expect(r.mayTurnComments(p.id), isFalse);
    expect(() => r.setComments(p.id, open: true), throwsA(isA<NotAllowed>()));
    final told = r.next((e) => e is CommentsEvent ? e : null, timeout: _wait);
    m.setComments(p.id, open: true);
    final e = await told;
    expect([e.id, e.open], [p.id, true]);
    final c1 = await r.send('a comment', thread: p.id);
    await relay.settle();
    expect([for (final x in o.children(p.id)) x.id], [c1.id]);
    // Its writer turns them off: what is written from now on isn't taken; what was stays.
    w.setComments(p.id, open: false);
    await relay.settle();
    expect(o.commentsOpen(p.id), isFalse);
    expect([for (final x in o.children(p.id)) x.id], [c1.id]);
    // A newcomer is handed the post, its comment and the switches.
    final late = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Late');
    await relay.settle();
    await relay.settle();
    expect(late.commentsOpen(p.id), isFalse);
    expect([for (final x in late.children(p.id)) x.id], [c1.id]);
    // A post with comments on, as ever: no `nc` in what is sent.
    final q = await o.send('An open post');
    expect(q.raw.containsKey('nc'), isFalse);
    expect(r.commentsOpen(q.id), isTrue);
  });
}
