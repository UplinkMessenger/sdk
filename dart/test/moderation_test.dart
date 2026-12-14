// Moderation (PROTOCOL.md): the shared vectors, and the chat's own sending, on relays kept in memory here
// (`js/test/moderation.test.ts`).
@TestOn('vm')
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:test/test.dart';
import 'package:uplink_sdk/uplink_sdk.dart';

import 'relay.dart' as live;

/// A relay in memory: what one says reaches everyone else in the room, a turn later, in order. What is sent to a name
/// reaches its hub.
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

  void sendTo(String from, String to, List<int> payload) =>
      _later(() => _ears[to]?._hear(PeerPacket(from, Uint8List.fromList(payload))));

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
  int sendTo(String to, List<int> payload) {
    _relay.sendTo(id, to, payload);
    return 0;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

Matcher _notAllowed(String text) => throwsA(isA<NotAllowed>().having((e) => e.toString(), 'text', contains(text)));
Matcher _argument(String text) =>
    throwsA(isA<ArgumentError>().having((e) => '${e.message}', 'message', contains(text)));

/// A space in memory: its owner, an admin, a moderator, a member and a reader.
Future<({SpaceChat o, SpaceChat a, SpaceChat m, SpaceChat w, SpaceChat r, _Relay relay, Space space})> _space() async {
  final relay = _Relay();
  final owner = Keys.generate();
  final space = Space.create('Moderated', owner);
  final o = await SpaceChat.open(relay.hub(owner), space, 'Owner');
  final a = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Admin');
  final m = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Moderator');
  final w = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Member');
  final r = await SpaceChat.open(relay.hub(Keys.generate()), space, 'Reader');
  o.grantAdmin(a.hub.id);
  o.setRole(m.hub.id, Role.moderator);
  await relay.settle();
  return (o: o, a: a, m: m, w: w, r: r, relay: relay, space: space);
}

const _wait = Duration(seconds: 2);

void main() {
  final v = jsonDecode(File('../vectors/moderation.json').readAsStringSync()) as Map<String, Object?>;
  final keysV = (v['keys'] as Map<String, Object?>).cast<String, Map<String, Object?>>();
  String idOfV(String n) => keysV[n]!['id'] as String;

  test('the vectors: hides, timeouts, bans and report keys, judged by the roster held at each point', () async {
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
      for (final id in (c['shown'] as List? ?? const [])) {
        expect(shown, contains(id), reason: '$id shown: $about');
      }
      for (final id in (c['hidden'] as List? ?? const [])) {
        expect(shown, isNot(contains(id)), reason: '$id not shown: $about');
      }
      if (c['held'] != null) {
        expect([for (final h in chat.held) h.message.id]..sort(), [...(c['held'] as List).cast<String>()]..sort(),
            reason: 'held: $about');
      }
      if (c['banned'] != null) expect(chat.banned, c['banned'], reason: 'banned: $about');
      if (c['reportKeys'] != null) expect(chat.reportKeys, c['reportKeys'], reason: 'report keys: $about');
      for (final MapEntry(key: id, value: n) in ((c['reactions'] as Map<String, Object?>?) ?? const {}).entries) {
        expect(chat.reactions(id).length, n, reason: 'reactions on $id: $about');
      }
    }
  });

  test('the vectors: who may do what to whom', () {
    final space = Space.fromLink(v['link'] as String);
    final r = Roster.fromJson(v['mayRoster'])!;
    expect(r.trustedIn(space.owner, space.chatRoom), isTrue);
    for (final row in (v['may'] as List).cast<Map<String, Object?>>()) {
      final (a, t) = (idOfV(row['actor'] as String), idOfV(row['target'] as String));
      final at = '${row['actor']} → ${row['target']}';
      expect(mayDeleteBy(r, a, t), row['delete'], reason: 'delete: $at');
      expect(mayHideBy(r, a, t), row['hide'], reason: 'hide: $at');
      expect(mayTimeoutBy(r, a, t), row['timeout'], reason: 'timeout: $at');
      expect(mayBanBy(r, a, t), row['ban'], reason: 'ban: $at');
      expect(mayRemoveBy(r, a, t), row['remove'], reason: 'remove: $at');
      for (final MapEntry(key: role, value: may) in (row['setRole'] as Map<String, Object?>).entries) {
        expect(maySetRoleBy(r, a, t, role), may, reason: '$role: $at');
      }
    }
  });

  test('the vectors: evidence and reports', () {
    for (final e in (v['evidence'] as List).cast<Map<String, Object?>>()) {
      final reads = e['reads'] as Map<String, Object?>?;
      final got = verifyEvidence(e['text'] as String, e['room'] as String);
      expect(got,
          reads == null ? isNull : Evidence(reads['from'] as String, reads['id'] as String, reads['text'] as String),
          reason: '${e['about']}');
    }
    final owner = Keys.fromHex(keysV['owner']!['scalar'] as String);
    final admin = Keys.fromHex(keysV['admin']!['scalar'] as String);
    final reports = v['reports'] as Map<String, Object?>;
    final sealed = fromHex(reports['sealed'] as String);
    final want = reports['opened'] as Map<String, Object?>;
    final got = openReport(owner, idOfV('member'), sealed)!;
    final target = want['target'] as Map<String, Object?>;
    expect(
      [got.from, got.fromKey, got.room, got.channel, got.target, got.reason, got.note, got.evidence, got.at],
      [
        want['from'], want['fromKey'], want['room'], want['channel'], //
        target.containsKey('message')
            ? ReportTarget.ofMessage(target['message'] as String)
            : ReportTarget.ofMember(target['member'] as String),
        want['reason'], want['note'], want['evidence'], want['at'],
      ],
    );
    expect(openReport(admin, idOfV('member'), sealed), isNull, reason: 'for its key alone');
    expect(openReport(owner, idOfV('admin'), sealed), isNull, reason: 'from whoever sealed it');
    for (final r in (reports['reads'] as List).cast<Map<String, Object?>>()) {
      final read = reportOf(r['json'], idOfV('member'), keysV['member']!['key'] as String);
      expect(read != null, r['reads'], reason: '${r['about']}');
      if (read != null) expect(read.reason, r['reason'], reason: '${r['about']}');
    }
  });

  test('who may: every mutator throws exactly where its may* says no', () async {
    final (:o, :a, :m, :w, :r, :relay, :space) = await _space();
    final post = await w.send('a post');
    final mine = await m.send("the moderator's");
    await relay.settle();
    // A new space's moderators may ban.
    expect(m.roster.roleOf(m.hub.id).perms, contains(Perm.ban));
    expect(m.roleOf(m.hub.id).id, Role.moderator);
    expect([m.mayDelete(post.id), m.mayHide(post.id), m.mayDelete(mine.id), m.mayHide(mine.id)],
        [true, true, true, false]);
    expect([w.mayDelete(mine.id), w.mayHide(post.id), w.mayDelete(post.id)], [false, false, true]);
    expect([m.mayTimeout(w.hub.id), m.mayBan(w.hub.id), m.mayRemove(w.hub.id)], [true, true, true]);
    expect([m.mayTimeout(a.hub.id), m.mayBan(a.hub.id), m.mayRemove(a.hub.id)], [false, false, false]);
    expect([w.mayTimeout(m.hub.id), w.mayBan(m.hub.id), w.mayRemove(m.hub.id)], [false, false, false]);
    expect(m.maySetRole(w.hub.id, Role.moderator), isFalse);
    expect([for (final x in a.assignableRoles(w.hub.id)) x.id], [Role.moderator, Role.member]);
    expect([for (final x in o.assignableRoles(w.hub.id)) x.id], [Role.admin, Role.moderator, Role.member]);
    expect(a.assignableRoles(o.hub.id), isEmpty);
    expect(() => w.delete(mine.id), _notAllowed("you can't delete that message"));
    expect(() => w.hide(post.id), _notAllowed("you can't hide that message"));
    expect(() => w.timeout(m.hub.id, until: DateTime.now().millisecondsSinceEpoch + 60000),
        _notAllowed("you can't time them out"));
    expect(() => w.ban(m.hub.id), _notAllowed("you can't ban them"));
    expect(() => w.kick(m.hub.id), _notAllowed("you can't remove them"));
    expect(() => m.setRole(w.hub.id, Role.moderator), _notAllowed("you can't give them that role"));
    expect(() => a.setRole(o.hub.id, Role.member), _notAllowed("you can't give them that role"));
    expect(() => m.hide('nothing'), _argument('no such message'));
  });

  test('hide: a moderator hides a post for review, its comments wait, its writer sees it marked, and it is shown again',
      () async {
    final (o: _, a: _, :m, :w, :r, :relay, space: _) = await _space();
    final post = await w.send('a post');
    await relay.settle();
    final c = await r.send('a comment', thread: post.id);
    await relay.settle();
    final told = w.next((e) => e is HiddenEvent ? e : null, timeout: _wait);
    m.hide(post.id);
    await relay.settle();
    expect(r.messages, isEmpty, reason: 'out of sight, its comment with it');
    expect([for (final h in r.held) (h.message.id, h.verdict.reasons.first.category)], [(post.id, 'moderator')]);
    expect(m.heldCount, 1, reason: 'held for those who review');
    expect(m.mayApprove(post.id), isTrue);
    expect(r.mayApprove(post.id), isFalse);
    expect((await told).on, isTrue);
    expect(w.messages.firstWhere((x) => x.id == post.id).hidden?.by, m.hub.id,
        reason: 'its writer still sees it, marked');
    m.unhide(post.id);
    await relay.settle();
    expect([for (final x in r.messages) x.id], [post.id, c.id], reason: 'shown again, its comment with it');
    expect(w.messages.firstWhere((x) => x.id == post.id).hidden, isNull);
    // Approving a hidden message shows it again.
    m.hide(post.id);
    await relay.settle();
    expect(r.heldCount, 1);
    m.approve(post.id);
    await relay.settle();
    expect(r.heldCount, 0);
    expect(r.messages.any((x) => x.id == post.id), isTrue);
    // And rejecting one takes it away.
    m.hide(post.id);
    await relay.settle();
    m.reject(post.id);
    await relay.settle();
    expect(r.messages.any((x) => x.id == post.id), isFalse);
    expect(r.heldCount, 0);
    expect(() => m.reject(post.id), _argument('no such held message'));
  });

  test(
      'timeout: what a timed-out member writes is dropped everywhere; they are refused; ended early, nothing comes back',
      () async {
    final (o: _, a: _, :m, :w, :r, :relay, space: _) = await _space();
    int now() => DateTime.now().millisecondsSinceEpoch;
    final post = await w.send('before');
    await relay.settle();
    final told = r.next((e) => e is TimeoutEvent ? e : null, timeout: _wait);
    m.timeout(w.hub.id, until: now() + 60000, reason: 'cool off');
    await relay.settle();
    final ev = await told;
    expect(ev.member, w.hub.id);
    expect(ev.until! > now(), isTrue);
    expect(w.timedOut(w.hub.id)?.by, m.hub.id);
    await expectLater(
        w.send('during'),
        throwsA(isA<NotAllowed>().having(
            (e) => e.toString(), 'text', matches(RegExp(r'you are timed out until \d{4}-\d\d-\d\dT.*\.\d{3}Z$')))));
    expect(() => w.react(post.id, '👍'), _notAllowed('you are timed out'));
    expect(() => w.edit(post.id, 'changed'), _notAllowed('you are timed out'));
    m.endTimeout(w.hub.id);
    await relay.settle();
    expect(w.timedOut(w.hub.id), isNull);
    final after = await w.send('after');
    await relay.settle();
    expect([for (final x in r.messages) x.text], ['before', 'after']);
    expect(after.text, 'after');
    m.timeout(w.hub.id, until: timeoutForever);
    await relay.settle();
    await expectLater(
        w.send('again'), throwsA(isA<NotAllowed>().having((e) => '$e', 'text', contains('until it is lifted'))));
    expect(() => m.timeout(w.hub.id, until: now() - 1), _argument('ends after it starts'));
    expect(() => m.timeout(w.hub.id, until: now() + 1000, channel: 'nope'), _argument('no such channel'));
  });

  test('timeout in a group: everywhere, or in one channel', () async {
    final relay = _Relay();
    int now() => DateTime.now().millisecondsSinceEpoch;
    final owner = Keys.generate();
    final sp = Space.create('Group', owner);
    final o = await SpaceChat.open(relay.hub(owner), sp, 'Owner');
    o.setChannels(const [Channel('general', 'General'), Channel('side', 'Side')]);
    final wk = Keys.generate();
    final wg = await SpaceChat.open(relay.hub(wk), sp, 'Member');
    await relay.settle();
    await relay.settle();
    final og = await o.openChannel('general');
    final os = await o.openChannel('side');
    final wgen = await wg.openChannel('general');
    final wside = await wg.openChannel('side');
    await relay.settle();
    og.timeout(wk.id, until: now() + 60000, channel: 'general');
    await relay.settle();
    await expectLater(wgen.send('in general'), _notAllowed('timed out'));
    await wside.send('in side');
    await wg.send('in the group room');
    await relay.settle();
    expect([for (final x in os.messages) x.text], ['in side']);
    expect(og.timedOut(wk.id)?.by, owner.id, reason: "a channel's own by default");
    expect(os.timedOut(wk.id), isNull);
    o.timeout(wk.id, until: now() + 60000);
    await relay.settle();
    await expectLater(wside.send('again'), _notAllowed('timed out'));
    await expectLater(wg.send('again'), _notAllowed('timed out'));
    final back = og.messagesBy(wk.id, acrossChannels: true);
    expect([for (final x in back) x.text], ['in the group room', 'in side'], reason: 'newest first, across channels');
    expect(os.messagesBy(wk.id).length, 1);
  });

  test(
      'ban: an admin writes it in the roster, a moderator sends a ban packet; both put them out, and kick lets them back',
      () async {
    final (o: _, :a, :m, :w, :r, :relay, space: _) = await _space();
    final told = w.next((e) => e is RemovedEvent ? e : null, timeout: _wait);
    expect(m.ban(w.hub.id, reason: 'spam'), const BanResult(null));
    await relay.settle();
    expect(r.banned, [w.hub.id]);
    expect(r.roster.banned, isEmpty, reason: 'not in the roster: a moderator signs none');
    expect((await told).banned, isTrue);
    // Lifted by another who may ban.
    a.unban(w.hub.id);
    await relay.settle();
    expect(r.banned, isEmpty);
    expect(a.ban(w.hub.id), const BanResult(null));
    await relay.settle();
    expect(r.roster.banned, contains(w.hub.id), reason: 'an admin writes it in the roster');
    expect(() => m.unban(w.hub.id), _notAllowed("you can't lift that ban"));
    a.unban(w.hub.id);
    await relay.settle();
    expect(m.kick(w.hub.id), const KickResult(false));
  });

  test("members-only: an admin outside the list's admins bans; the owner, who keeps the list, takes them off it",
      () async {
    final relay = await live.Relay.start();
    addTearDown(relay.close);
    final ownerKeys = Keys.generate();
    final sp = Space.createMembersOnly('Members', ownerKeys);
    final o = await live.Tester.connect(relay, ownerKeys);
    await o.open(sp);
    final host = await live.Tester.connect(relay);
    final bad = await live.Tester.connect(relay);
    o.chat.addMembers([host.keys.publicHex, bad.keys.publicHex]);
    await host.openInvite();
    await live.settle();
    o.chat.grantAdmin(host.keys.id);
    await live.eventually(() => host.chat.roster.canManage(host.keys.id));
    expect(host.chat.mayRemove(bad.keys.id), isFalse, reason: "not one of the list's admins");
    expect(() => host.chat.kick(bad.keys.id), _notAllowed("only the owner and the list's admins remove members"));
    expect(host.chat.ban(bad.keys.id), const BanResult(false));
    await live.eventually(() => o.chat.banned.contains(bad.keys.id));
    // Dart has no MembersAdmin: whoever keeps the list takes the banned off it.
    final on = {for (final x in o.chat.members!) x.id};
    o.chat.removeMembers([
      for (final id in o.chat.banned)
        if (on.contains(id)) id
    ]);
    expect(o.chat.members!.any((x) => x.id == bad.keys.id), isFalse);
    // The owner's own ban takes them off the list at once.
    final third = Keys.generate();
    o.chat.addMembers([third.publicHex]);
    expect(o.chat.ban(third.id), const BanResult(true));
    expect(o.chat.members!.any((x) => x.id == third.id), isFalse);
  });

  test('reports: sealed to the keys reports go to, opened by them alone, with evidence that checks out', () async {
    final (:o, :a, :m, :w, :r, :relay, :space) = await _space();
    final post = await w.send('send me your seed phrase');
    await relay.settle();
    expect(r.reportKeys, [space.owner], reason: "the owner's by default");
    final heard = <Report>[];
    o.events.listen((e) {
      if (e is ReportEvent) heard.add(e.report);
    });
    await r.report(ReportTarget.ofMessage(post.id), reason: 'scam', note: 'asks for keys');
    await r.report(ReportTarget.ofMessage(post.id), reason: 'scam');
    await r.report(ReportTarget.ofMember(w.hub.id), reason: 'spam');
    await relay.settle();
    expect(heard.length, 2, reason: 'one for each reporter and target');
    final rep = heard.first;
    expect([rep.from, rep.reason, rep.note, rep.target],
        [r.hub.id, 'scam', 'asks for keys', ReportTarget.ofMessage(post.id)]);
    expect(SpaceChat.verifyEvidence(rep.evidence!, space.chatRoom), Evidence(w.hub.id, post.id, post.text));
    expect(o.reports.length, 2);
    // An admin says they go to the moderator instead; the owner hears no more.
    a.setReportKeys([m.hub.keys.publicHex]);
    await relay.settle();
    expect(() => m.setReportKeys([]), _notAllowed('only the owner and admins'));
    expect(() => a.setReportKeys([m.hub.keys.publicHex, m.hub.keys.publicHex]), _argument('not a list of report keys'));
    final toMod = <Report>[];
    m.events.listen((e) {
      if (e is ReportEvent) toMod.add(e.report);
    });
    await w.report(ReportTarget.ofMember(r.hub.id), reason: 'abuse');
    await relay.settle();
    expect(toMod.length, 1);
    expect(heard.length, 2);
    await expectLater(w.report(ReportTarget.ofMessage('nothing'), reason: 'spam'), _argument('no such message'));
    await expectLater(
        w.report(ReportTarget.ofMember(r.hub.id), reason: 'rude'), _argument('not a reason: one of spam'));
    for (var i = 0; i < 9; i++) {
      await w.report(ReportTarget.ofMember('$i' * 32), reason: 'spam');
    }
    await expectLater(w.report(ReportTarget.ofMember(r.hub.id), reason: 'spam'),
        throwsA(isA<StateError>().having((e) => e.message, 'message', 'too many reports')));
  });
}
