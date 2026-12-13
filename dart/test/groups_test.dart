// Groups and channels, and group profiles: held to ../vectors/groups.json, and run against a relay in this process: a
// group's channels share its roster, and a members-only group's one list and one removal cover every channel
// (`core/tests/groups.rs`, `js/test/groups.test.ts`).
@TestOn('vm')
library;

import 'dart:convert';
import 'dart:io';

import 'package:test/test.dart';
import 'package:uplink_sdk/uplink_sdk.dart';

import 'relay.dart';

Map<String, Object?> _made(Space sp) =>
    {'chatRoom': sp.chatRoom, 'chatToken': sp.chatToken, 'key': toHex(sp.key), 'room': sp.room, 'token': sp.token};

Matcher _notAllowed(String text) => throwsA(isA<NotAllowed>().having((e) => e.toString(), 'text', contains(text)));

void main() {
  final v = jsonDecode(File('../vectors/groups.json').readAsStringSync()) as Map<String, Object?>;

  test('what is made from the seeds is as the vectors say', () {
    final d = v['derived'] as Map<String, Object?>;
    final group = Space.fromLink(v['link'] as String);
    expect({'seed': group.seed, ..._made(group)}, d['group']);
    for (final MapEntry(key: id, value: want) in (d['channels'] as Map<String, Object?>).entries) {
      final c = Space.channel(group, id);
      final got = {
        'seed': channelSeed(group.seed, id),
        ..._made(c),
        'roomFrom': channelRoom(group.chatRoom, id),
      };
      expect(got, want, reason: id);
      expect(c.rosterRoom, group.chatRoom);
      expect(c.channelOf!.id, id);
      expect(c.name, id);
      expect(() => c.link, throwsStateError, reason: 'a channel has no link of its own');
      expect(c.toInviteJson, throwsStateError);
      expect(c == Space.channel(group, id), isTrue);
      expect(c == Space(seed: c.seed, name: c.name, owner: c.owner, kind: c.kind), isFalse);
    }
    expect(() => Space.channel(group, 'Not ok'), throwsArgumentError);
    expect(() => Space.channel(Space.channel(group, 'qa'), 'x'), throwsArgumentError);
    final m = d['membersOnly'] as Map<String, Object?>;
    final mg = Space(seed: m['seed'] as String, name: 'Members', owner: m['owner'] as String, membersOnly: true);
    expect(membersBase(mg.seed), m['base']);
    expect(mg.chatRoom, m['chatRoom']);
    final c = Space.channel(mg, m['channel'] as String, 'x');
    expect(c.chatRoom, m['channelRoom']);
    expect(c.membersOnly, isTrue);
    expect(c.membersJoin, m['join']);
    expect(toHex(channelEpochKey(fromHex(m['groupEpochKey'] as String), m['channel'] as String)), m['channelEpochKey']);
    for (final o in (v['outside'] as List).cast<Map<String, Object?>>()) {
      final got = openGroupProfile(o['packet'] as String, o['room'] as String, o['owner'] as String) != null;
      expect(got, o['ok'], reason: '${o['about']}');
    }
  });

  test('channels and profiles: written as every reader reads them', () {
    expect([
      for (final c
          in channelsOf([channelJson(const Channel('b', 'B', place: 1)), channelJson(const Channel('a', 'A'))])!)
        c.id
    ], [
      'a',
      'b'
    ]);
    expect(channelJson(const Channel('qa', 'Q', kind: 'posts', emoji: '📣', about: 'x', place: 2, noComments: true)),
        {'id': 'qa', 'n': 'Q', 'k': 'posts', 'e': '📣', 'ds': 'x', 'o': 2, 'nc': true});
    expect(() => checkChannels([const Channel('a', 'A'), const Channel('a', 'B')]), throwsArgumentError);
    expect(() => checkChannels([const Channel('a', '  ')]), throwsArgumentError);
    expect(() => checkChannels([const Channel('a', 'A', kind: '')]), throwsArgumentError);
    expect(() => checkChannels([const Channel('a', 'A', emoji: 'not one')]), throwsArgumentError);
    expect(() => checkChannels([for (var i = 0; i <= channelsMost; i++) Channel('c$i', 'C')]), throwsArgumentError);
    final p = const GroupProfile(
      name: '  A group ',
      topics: ['x', ' x ', ''],
      links: [ProfileLink('web', 'https://example.com')],
    );
    expect(profileJson(p), {
      'n': 'A group',
      'ln': [
        {'k': 'web', 'u': 'https://example.com'}
      ],
      'tp': ['x'],
    });
    expect(() => profileJson(const GroupProfile(avatar: 'http://no.example')), throwsArgumentError);
    expect(() => profileJson(const GroupProfile(requestKeys: ['zz'])), throwsArgumentError);
    expect(() => profileJson(const GroupProfile(links: [ProfileLink('', 'https://example.com')])), throwsArgumentError);
  });

  group('with a relay', () {
    late Relay relay;
    setUp(() async => relay = await Relay.start());
    tearDown(() => relay.close());

    test("the vectors: channels, a profile, and what a channel takes by the group's roster and list", () async {
      final group = Space.fromLink(v['link'] as String);
      final reader = await Tester.connect(relay);
      await reader.open(group);
      final chats = <String, SpaceChat>{'group': reader.chat};
      final packets = (v['packets'] as List).cast<Map<String, Object?>>();
      var next = 0;
      for (final c in (v['checks'] as List).cast<Map<String, Object?>>()) {
        for (; next <= (c['after'] as int); next++) {
          final p = packets[next];
          final at = p['in'] as String;
          if (!chats.containsKey(at)) {
            await settle();
            chats[at] = await reader.chat.openChannel(at);
          }
          final sp = at == 'group' ? group : Space.channel(group, at);
          relay.inject(sp.chatRoom, p['from'] as String, seal(sp.key, p['text'] as String));
        }
        await settle();
        final about = c['about'];
        final x = chats[c['in']]!;
        final shown = {for (final m in x.messages) m.id};
        if (c['channels'] case final want?) {
          expect([for (final ch in x.channels) ch.toValue()], want, reason: 'channels: $about');
        }
        if (c['profile'] case final want?) expect(x.profile?.toValue(), want, reason: 'profile: $about');
        for (final id in (c['shown'] as List? ?? const [])) {
          expect(shown, contains(id), reason: '$id shown: $about');
        }
        for (final id in (c['hidden'] as List? ?? const [])) {
          expect(shown, isNot(contains(id)), reason: '$id not shown: $about');
        }
        for (final MapEntry(key: id, value: open) in ((c['open'] as Map<String, Object?>?) ?? const {}).entries) {
          expect(x.commentsOpen(id), open, reason: 'comments on $id: $about');
        }
      }
    });

    test("a group lists channels and a profile, and each channel goes by the group's roster", () async {
      final ownerKeys = Keys.generate();
      final group = Space.create('A club', ownerKeys);
      final owner = await Tester.connect(relay, ownerKeys);
      await owner.open(group);
      final member = await Tester.connect(relay);
      await member.open(Space.fromLink(group.link));
      await settle();
      expect(() => member.chat.setChannels([const Channel('x', 'X')]),
          _notAllowed("only the owner sets a group's channels"));
      expect(() => member.chat.setProfile(const GroupProfile(name: 'Mine')),
          _notAllowed("only the owner sets a group's profile"));
      expect(() => owner.chat.setChannels([const Channel('Not ok', 'X')]), throwsArgumentError);
      final told = member.chat.next((e) => e is ChannelsEvent ? e.channels : null);
      owner.chat.setChannels(const [
        Channel('general', 'General'),
        Channel('news', 'News', kind: 'posts', place: 1),
        Channel('qa', 'Q&A', kind: 'posts', place: 2, noComments: true),
      ]);
      owner.chat.setProfile(const GroupProfile(
        name: 'A club',
        description: 'For people who like things',
        topics: ['things', 'stuff'],
        links: [ProfileLink('web', 'https://club.example')],
      ));
      expect([for (final c in await told) c.id], ['general', 'news', 'qa']);
      final m = member.chat;
      await eventually(() => m.channels.length == 3 && m.profile != null);
      expect([for (final c in m.channels) c.id], ['general', 'news', 'qa']);
      final opened = openGroupProfile(owner.chat.profilePacket!, group.chatRoom, group.owner)!;
      expect(opened.profile.topics, ['things', 'stuff']);

      final oNews = await owner.chat.openChannel('news');
      final mNews = await m.openChannel('news');
      final oQa = await owner.chat.openChannel('qa');
      final mQa = await m.openChannel('qa');
      await expectLater(m.openChannel('nope'),
          throwsA(isA<ArgumentError>().having((e) => e.message, 'message', 'no such channel: nope')));
      expect(mNews.channel!.name, 'News');
      expect(mNews.group, same(m));
      expect(mNews.channels, isEmpty);
      expect(() => mNews.setChannels(const []), throwsStateError);
      // In a channel for posts, only those who lead the group post; everyone comments.
      await expectLater(mNews.send('my news'), _notAllowed('only those who lead the group post in this channel'));
      final post = await oNews.send('Big news');
      await settle();
      final c = await mNews.send('Nice', thread: post.id);
      await eventually(() => oNews.children(post.id).map((x) => x.id).join() == c.id);
      // In one with comments off, they wait for a switch.
      final q = await oQa.send('Ask me anything, once I turn comments on');
      await settle();
      expect(mQa.commentsOpen(q.id), isFalse);
      await expectLater(mQa.send('first!', thread: q.id), _notAllowed('comments are turned off'));
      oQa.setComments(q.id, open: true);
      await settle();
      await mQa.send('a question', thread: q.id);
      await eventually(() => oQa.children(q.id).length == 1);

      // A role given from a channel is given in the group, and every channel holds it.
      final mid = member.keys.id;
      oNews.setRole(mid, Role.moderator);
      await eventually(() => [m, mNews, mQa].every((x) => x.roster.roleOf(mid).id == Role.moderator));
      await mNews.send('my news, as a moderator');
      await eventually(() => oNews.messages.any((x) => x.text == 'my news, as a moderator'));

      // A newcomer is handed the channels and the profile with the group's history.
      final late = await Tester.connect(relay);
      await late.open(Space.fromLink(group.link));
      await eventually(() => late.chat.channels.length == 3 && late.chat.profile?.name == 'A club');
      // A channel opened as a plain space is refused.
      await expectLater(SpaceChat.open(late.hub, Space.channel(group, 'general', 'g'), 'x'), throwsArgumentError);
      // Closing the group closes its channels.
      final lateGeneral = await late.chat.openChannel('general');
      final closed = lateGeneral.events.drain<void>();
      await late.chat.close();
      await closed.timeout(const Duration(seconds: 2));
    });

    test('a members-only group: one list covers every channel, and a removal shuts the removed out of all', () async {
      final ownerKeys = Keys.generate();
      final group = Space.createMembersOnly('Members', ownerKeys);
      final host = await Tester.connect(relay, ownerKeys);
      await host.open(group);
      final alice = await Tester.connect(relay);
      host.chat.addMembers([alice.keys.publicHex]);
      host.chat.setChannels(const [Channel('general', 'General'), Channel('news', 'News')]);
      await alice.openInvite();
      final a = alice.chat;
      await eventually(() => a.channels.length == 2);
      final hostGeneral = await host.chat.openChannel('general');
      final aliceGeneral = await a.openChannel('general');
      final removed = <ChatEvent>[];
      aliceGeneral.events.listen(removed.add);
      await hostGeneral.send('welcome');
      await settle();
      await aliceGeneral.send('thanks');
      List<String> texts(SpaceChat c) => [for (final m in c.messages) m.text];
      await eventually(
          () => texts(hostGeneral).join('|') == 'welcome|thanks' && texts(aliceGeneral).join('|') == 'welcome|thanks');
      // What is said in a channel is sealed with the channel's own key of the epoch, not the group's.
      final room = Space.channel(group, 'general', 'g').chatRoom;
      final groupKeys = [
        for (final k in MembersState.fromJson(host.chat.membersState, group.owner, group.chatRoom).keys.values) k.key
      ];
      expect(groupKeys, isNotEmpty);
      final frames = [
        for (final (r, f) in relay.frames)
          if (r == room) f
      ];
      expect(frames, isNotEmpty);
      for (final f in frames) {
        expect(frameEpoch(f)!, greaterThan(0), reason: 'nothing is said under epoch 0 in a channel');
        for (final k in groupKeys) {
          expect(openFrame(k, f), isNull, reason: "a channel's frame opens with the group's key");
        }
      }
      // Removed: out of the group and every channel at once, and nothing said after opens with what they held.
      final held = [for (final k in groupKeys) channelEpochKey(k, 'general')];
      host.chat.removeMember(alice.keys.id);
      await eventually(() => alice.removed && removed.any((e) => e is RemovedEvent));
      final from = relay.frames.length;
      await hostGeneral.send('after');
      await settle();
      final after = [
        for (final (r, f) in relay.frames.sublist(from))
          if (r == room) f
      ];
      expect(after, isNotEmpty);
      for (final f in after) {
        for (final k in held) {
          expect(openFrame(k, f), isNull, reason: 'a frame after the removal opens with a key they held');
        }
      }
      expect(texts(aliceGeneral), isNot(contains('after')));
    });
  });
}
