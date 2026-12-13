// Comments three levels deep and reactions (PROTOCOL.md, Threads and Reactions): the shared vectors, and the chat's own
// sending, on a relay kept in memory here (`js/test/threads.test.ts`).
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

/// A tree as the vectors write it.
Object? _shape(ThreadNode n) => {
      'id': n.id,
      'depth': n.depth,
      'deleted': n.message == null,
      'children': [for (final c in n.children) _shape(c)],
    };

/// A feed in memory: the owner posts; newcomers only comment.
Future<({SpaceChat o, SpaceChat c, SpaceChat r, _Relay relay, Space space})> _feed() async {
  final relay = _Relay();
  final owner = Keys.generate();
  final space = Space.create('Feed', owner);
  final o = await SpaceChat.open(relay.hub(owner), space, 'Owner');
  o.updateRoster((r) {
    r.roles.add(Role(id: 'commenter', name: 'Commenter', rank: 5, perms: [Perm.invite, Perm.comment]));
    r.newcomer = 'commenter';
  });
  final c = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Commenter');
  final r = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Reader');
  // Each asks for what it missed, and is handed the roster.
  o.announceRoster();
  await relay.settle();
  return (o: o, c: c, r: r, relay: relay, space: space);
}

const _wait = Duration(seconds: 2);

void main() {
  test('the vectors: a tree three deep, in the same order in every library, and what is dropped', () async {
    final v = jsonDecode(File('../vectors/threads.json').readAsStringSync()) as Map<String, Object?>;
    final space = Space.fromLink(v['link'] as String);
    final relay = _Relay();
    final chat = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Reader');
    // Each packet as the relay hands it on, from whoever it names.
    for (final p in (v['packets'] as List).cast<Map<String, Object?>>()) {
      relay.speak(p['from'] as String, space.chatRoom, seal(space.key, p['text'] as String));
    }
    await relay.settle();
    expect(_shape(chat.tree('p')!), v['tree']);
    final ids = {for (final m in chat.messages) m.id};
    for (final d in (v['dropped'] as List).cast<String>()) {
      expect(ids, isNot(contains(d)), reason: '$d is not shown');
    }
    for (final MapEntry(key: id, value: n) in (v['children'] as Map<String, Object?>).entries) {
      expect(chat.childCount(id), n, reason: 'children of $id');
    }
    for (final MapEntry(key: id, value: n) in (v['replies'] as Map<String, Object?>).entries) {
      expect(chat.replyCount(id), n, reason: 'replies under $id');
    }
    for (final MapEntry(key: id, value: want) in (v['reactions'] as Map<String, Object?>).entries) {
      expect([
        for (final x in chat.reactions(id)) {'emoji': x.emoji, 'by': x.by}
      ], want, reason: 'reactions on $id');
    }
    expect(threadDepthMost, 3);
  });

  test("an emoji is a reaction's: short, trimmed, no white space or controls, joiners and tags allowed", () {
    for (final e in [
      '\u{1F44D}',
      '❤️',
      '\u{1F468}‍\u{1F469}‍\u{1F467}',
      '\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}',
      'x',
      'x' * 16,
    ]) {
      expect(isEmoji(e), isTrue, reason: e);
    }
    for (final e in ['', ' ', 'a b', ' x', 'x\n', '​', 'x' * 17, '\u0007', 7]) {
      expect(isEmoji(e), isFalse, reason: '$e');
    }
  });

  test('one who may only comment replies at every depth, and no deeper', () async {
    final (:o, :c, :r, :relay, space: _) = await _feed();
    expect(c.roster.roleOf(c.hub.id).id, 'commenter');
    await expectLater(
      c.send('a post of my own'),
      throwsA(isA<NotAllowed>().having((e) => e.toString(), 'text', contains('let you comment, not post'))),
    );
    final p = await o.send('The post');
    await relay.settle();
    final c1 = await c.send('a comment', thread: p.id);
    await relay.settle();
    final r2 = await c.send('a reply', thread: c1.id);
    await relay.settle();
    final r3 = await c.send('a reply to the reply', thread: r2.id);
    expect([c1.depth, r2.depth, r3.depth], [1, 2, 3]);
    expect([c1.thread, r2.thread, r3.thread], [p.id, p.id, p.id], reason: 'every depth names the post');
    expect([c1.parent, r2.parent, r3.parent], [p.id, c1.id, r2.id]);
    expect(c1.raw.containsKey('pa'), isFalse, reason: 'a comment is the bytes it was');
    expect(r3.raw['pa'], r2.id);
    await expectLater(
      c.send('a fourth level', thread: r3.id),
      throwsA(isA<ArgumentError>()
          .having((e) => e.message, 'message', 'too deep: replies nest $threadDepthMost levels at most')),
    );
    await relay.settle();
    for (final chat in [o, r]) {
      final t = chat.tree(p.id)!;
      expect(t.children[0].children[0].children[0].id, r3.id);
      expect(chat.children(r2.id)[0].id, r3.id);
      expect([chat.childCount(p.id), chat.replyCount(p.id)], [1, 3]);
    }
  });

  test('the automod holds a reply three deep, and a moderator lets it through', () async {
    final (:o, :c, :r, :relay, space: _) = await _feed();
    final p = await o.send('The post');
    await relay.settle();
    final c1 = await c.send('a comment', thread: p.id);
    await relay.settle();
    final r2 = await c.send('a reply', thread: c1.id);
    await relay.settle();
    final held = r.next((e) => e is HeldEvent ? e.message : null, timeout: _wait);
    final r3 = await c.send('you are a stupid bitch', thread: r2.id);
    // As before: the writer is told it is held, and it goes.
    expect(r3.automod?.action, AutomodAction.hold);
    expect((await held).id, r3.id);
    await relay.settle();
    expect(r.children(r2.id), isEmpty, reason: 'out of sight');
    expect(r.held.first.message.depth, 3);
    await expectLater(
      c.send('blocked words: kill yourself', thread: r2.id),
      throwsA(isA<AutomodBlocked>().having((e) => e.toString(), 'text', startsWith('blocked by the automod: '))),
    );
    final shown = r.next((e) => e is MessageEvent && e.message.id == r3.id ? e.message : null, timeout: _wait);
    o.approve(r3.id);
    expect((await shown).depth, 3);
    expect([for (final m in r.children(r2.id)) m.id], [r3.id]);
    expect(r.held, isEmpty);
  });

  test('a reply held a level up keeps its own replies waiting, and they come with it', () async {
    final (:o, :c, :r, :relay, space: _) = await _feed();
    final p = await o.send('The post');
    await relay.settle();
    final c1 = await c.send('you are a stupid bitch', thread: p.id);
    await relay.settle();
    // The writer replies under their own held comment; the others hold the comment, so the reply waits.
    final r2 = await c.send('and a reply', thread: c1.id);
    await relay.settle();
    expect(r.childCount(c1.id), 0);
    expect(r.messages.any((m) => m.id == r2.id), isFalse);
    o.approve(c1.id);
    await relay.settle();
    expect([for (final m in r.children(c1.id)) m.id], [r2.id]);
  });

  test('deleting a comment leaves its replies under a placeholder', () async {
    final (:o, :c, :r, :relay, space: _) = await _feed();
    final p = await o.send('The post');
    await relay.settle();
    final c1 = await c.send('a comment', thread: p.id);
    final lone = await c.send('a lone comment', thread: p.id);
    await relay.settle();
    final r2 = await o.send('a reply', thread: c1.id);
    await relay.settle();
    c
      ..delete(c1.id)
      ..delete(lone.id);
    await relay.settle();
    for (final chat in [o, r]) {
      final t = chat.tree(p.id)!;
      expect([
        for (final n in t.children) [n.id, n.message == null],
      ], [
        [c1.id, true],
      ]);
      expect(t.children[0].children[0].id, r2.id);
      expect(chat.childCount(c1.id), 1);
    }
    // A placeholder may still be answered.
    final r2b = await c.send('still here', thread: c1.id);
    expect(r2b.depth, 2);
  });

  test('a comment with replies edited into what the automod holds, then let through, is in the tree once', () async {
    final (:o, :c, :r, :relay, space: _) = await _feed();
    final p = await o.send('The post');
    await relay.settle();
    final c1 = await c.send('a comment', thread: p.id);
    await relay.settle();
    await o.send('a reply', thread: c1.id);
    await relay.settle();
    c.edit(c1.id, 'you are a stupid bitch');
    await relay.settle();
    expect(r.tree(p.id)!.children[0].message, isNull, reason: 'held: its reply stays, under a placeholder');
    o.approve(c1.id);
    await relay.settle();
    final t = r.tree(p.id)!;
    expect([
      for (final n in t.children) [n.id, n.message?.text],
    ], [
      [c1.id, 'you are a stupid bitch'],
    ]);
    expect(t.children[0].children, hasLength(1));
  });

  test('reactions: signed, once a person an emoji, taken back, and handed to a newcomer', () async {
    final (:o, :c, :r, :relay, :space) = await _feed();
    const up = '\u{1F44D}', party = '\u{1F389}';
    final p = await o.send('The post');
    await relay.settle();
    final c1 = await c.send('a comment', thread: p.id);
    await relay.settle();
    final r2 = await c.send('a reply', thread: c1.id);
    await relay.settle();
    final heard = o.next((e) => e is ReactionEvent && e.from == r.hub.id ? e : null, timeout: _wait);
    r
      ..react(r2.id, up)
      ..react(r2.id, up);
    c.react(r2.id, up);
    o.react(p.id, party);
    final e = await heard;
    expect([e.id, e.from, e.emoji, e.on], [r2.id, r.hub.id, up, true]);
    await relay.settle();
    expect([
      for (final x in o.reactions(r2.id)) [x.emoji, x.count, x.mine],
    ], [
      [up, 2, false],
    ]);
    expect([...r.reactions(r2.id)[0].by]..sort(), [r.hub.id, c.hub.id]..sort());
    expect(r.reactions(r2.id)[0].mine, isTrue);
    r.unreact(r2.id, up);
    await relay.settle();
    expect([
      for (final x in o.reactions(r2.id)) x.by
    ], [
      [c.hub.id],
    ]);
    expect(() => r.react(r2.id, 'a b'),
        throwsA(isA<ArgumentError>().having((e) => '${e.message}', 'message', startsWith('not a reaction'))));
    expect(() => r.react('nothing', up),
        throwsA(isA<ArgumentError>().having((e) => e.message, 'message', 'no such message')));
    for (var i = 0; i < 20; i++) {
      r.react(c1.id, 'e$i');
    }
    expect(() => r.react(c1.id, 'e20'),
        throwsA(isA<StateError>().having((e) => e.message, 'message', startsWith('too many'))));
    // A newcomer is handed the messages, then their reactions, each by its own signature.
    final late = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Late');
    await relay.settle();
    await relay.settle();
    expect([for (final n in late.tree(p.id)!.children[0].children) n.id], [r2.id]);
    expect([
      for (final x in late.reactions(r2.id)) [x.emoji, x.by],
    ], [
      [
        up,
        [c.hub.id],
      ],
    ]);
    expect([for (final x in late.reactions(p.id)) x.emoji], [party]);
    expect(late.reactions(c1.id), hasLength(20));
  });

  test("a reply under a comment wakes the comment's writer, not the post's", () {
    Message m(Map<String, Object?> j) => Message.fromJson({'id': 'm', 'x': 'x', 'at': 1, ...j}, 'w')!;
    expect(parentOf(m({'th': 'p', 'pa': 'c1'})), 'c1');
    expect(parentOf(m({'th': 'p'})), 'p');
    expect(parentOf(m({'th': 'p', 'pa': 'c1', 'rp': {'id': 'q'}})), 'q');
    expect(parentOf(m({})), isNull);
  });
}
