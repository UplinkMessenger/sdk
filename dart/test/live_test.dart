// Against a real relay: `UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub dart test`. Skipped without it.
// A relay of your own for it: `dart run bin/relay.dart --port 8787` in github.com/UplinkMessenger/relay.
// The Rust test needs `cargo build --example chat` at the repository's root too.
@TestOn('vm')
library;

import 'dart:convert';
import 'dart:io';

import 'package:test/test.dart';
import 'package:uplink_sdk/uplink_sdk.dart';

void main() {
  final url = Platform.environment['UPLINK_TEST_HUB'];
  final skip = url == null ? 'set UPLINK_TEST_HUB to a relay of your own' : false;
  bool? said(ChatEvent e, String text) => e is MessageEvent && e.message.text == text ? true : null;
  Future<void> sleep(int ms) => Future<void>.delayed(Duration(milliseconds: ms));

  test('two installs talk in a space; a latecomer catches up; a ban holds', () async {
    final owner = Keys.generate();
    final space = Space.create('Global chat', owner);

    final a = await Hub.connect(url!, owner, 'sdk-test');
    final chatA = await SpaceChat.open(a, space, 'Platform');
    final b = await Hub.connect(url, Keys.generate(), 'sdk-test');
    final chatB = await SpaceChat.open(b, Space.fromLink(space.link), 'Guest');

    final heardA = chatB.next((e) => said(e, 'hello from the platform'));
    await chatA.send('hello from the platform');
    expect(await heardA, isTrue);
    final heardB = chatA.next((e) => said(e, 'hello back'));
    await chatB.send('hello back');
    expect(await heardB, isTrue);

    // b takes a name: a is told, and b's messages carry it.
    final told =
        chatA.next((e) => e is HelloEvent && e.person.id == b.id && e.person.name == 'Guest Two' ? true : null);
    chatB.rename(' Guest Two ');
    expect(chatB.name, 'Guest Two');
    expect(await told, isTrue);
    final named = chatA.next((e) => e is MessageEvent && e.message.text == 'named now' ? e.message.name : null);
    await chatB.send('named now');
    expect(await named, 'Guest Two');

    // Someone who comes later is handed what the hub kept.
    final c = await Hub.connect(url, Keys.generate(), 'sdk-test');
    final chatC = await SpaceChat.open(c, space, 'Late');
    await sleep(1500);
    final texts = chatC.messages.map((m) => m.text);
    expect(texts, containsAll(['hello from the platform', 'hello back']));

    // The owner bans b: everyone stops hearing b.
    chatA.ban(b.id);
    await sleep(800);
    expect(chatC.roster.banned, contains(b.id));
    final heardBanned = chatC
        .next((e) => said(e, 'am I still here?'), timeout: const Duration(seconds: 2))
        .then((_) => true, onError: (_) => false);
    try {
      await chatB.send('am I still here?');
    } catch (_) {}
    expect(await heardBanned, isFalse, reason: 'nobody hears a banned install');

    for (final h in [a, b, c]) {
      await h.close();
    }
  }, skip: skip);

  final rust = File('../target/debug/examples/chat');
  test('Dart and Rust hear each other, and Rust catches up on what was said before', () async {
    final owner = Keys.generate();
    final space = Space.create('Interop', owner);
    final hub = await Hub.connect(url!, owner, 'dart');
    final chat = await SpaceChat.open(hub, space, 'Dart');
    await chat.send('said in Dart before Rust came');

    final fromRust = chat.next(
      (e) => e is MessageEvent && e.message.name == 'Rust' ? e.message.text : null,
      timeout: const Duration(seconds: 20),
    );
    final child = await Process.start(rust.path, [url, space.link, 'Rust', 'said in Rust', '--for', '4']);
    final out = child.stdout.transform(utf8.decoder).join();
    expect(await fromRust, 'said in Rust');
    await chat.send('said in Dart while Rust listens');
    await child.exitCode;
    final heard = (await out).trim().split('\n').where((l) => l.isNotEmpty).map((l) => (jsonDecode(l) as Map)['text']);
    expect(heard, containsAll(['said in Dart before Rust came', 'said in Dart while Rust listens']));
    await hub.close();
  }, skip: url == null ? skip : (rust.existsSync() ? false : 'cargo build --example chat first'));

  test('a roster held from before is believed where the owner signed it; a close says its code', () async {
    final owner = Keys.generate();
    final space = Space.create('Held roster', owner);
    final guest = Keys.generate();
    // Signed by the owner and kept from before, but no longer among the room's newest packets (here: never said).
    final next = Roster.first(space.owner, space.kind).next();
    next.banned.add(guest.id);
    final held = next.signedBy(owner);
    final hubs = <Hub>[];
    Future<Hub> hub(Keys keys, [String device = 'sdk-test']) async {
      final h = await Hub.connect(url!, keys, device);
      hubs.add(h);
      return h;
    }

    try {
      final chatB = await SpaceChat.open(await hub(Keys.generate()), space, 'Guest', roster: held);
      expect(chatB.roster.version, held.version);
      expect(chatB.roster.banned, contains(guest.id));
      // One the owner didn't sign is not believed.
      final forged = held.clone()..sig = null;
      final chatC = await SpaceChat.open(await hub(Keys.generate()), space, 'Guest', roster: forged);
      expect(chatC.roster.version, 0);

      // The same name and device again takes the first one's place: it is told 4409. Closing one's own says no code.
      final d1 = await hub(guest, 'same device');
      final replaced = d1.events.firstWhere((e) => e is HubClosed).timeout(const Duration(seconds: 10));
      final d2 = await hub(guest, 'same device');
      expect((await replaced as HubClosed).code, 4409);
      final mine = d2.events.firstWhere((e) => e is HubClosed).timeout(const Duration(seconds: 10));
      await d2.close();
      expect((await mine as HubClosed).code, isNull);
    } finally {
      for (final h in hubs) {
        await h.close();
      }
    }
  }, skip: skip);

  test('a history is held to the roster as live messages are', () async {
    final owner = Keys.generate();
    final space = Space.create('Held to the roster', owner);
    final a = await Hub.connect(url!, owner, 'sdk-test');
    final chatA = await SpaceChat.open(a, space, 'Owner');
    final bannedId = Keys.generate().id;
    chatA.ban(bannedId);

    // The owner, answering a newcomer's catching up, names a banned writer and a member beside themselves: unsigned
    // words are believed only as the answerer's own.
    final b = await Hub.connect(url, Keys.generate(), 'sdk-test');
    final chatB = await SpaceChat.open(b, space, 'Newcomer');
    await sleep(1000);
    expect(chatB.roster.banned, contains(bannedId));
    final own = chatB.next((e) => said(e, 'from the owner'));
    a.sendRoomTo(space.chatRoom, b.id, seal(space.key, jsonEncode({'t': 'hist', 'to': b.id, 'm': [
      {'id': 'aaaaaaaaaaaaaaaa', 'x': 'from the banned', 'at': 1, 'n': 'Banned', 'f': bannedId},
      {'id': 'bbbbbbbbbbbbbbbb', 'x': 'from a member', 'at': 2, 'n': 'Member', 'f': '0123456789abcdef0123456789abcdef'},
      {'id': 'cccccccccccccccc', 'x': 'from the owner', 'at': 3, 'n': 'Owner', 'f': a.id},
    ]})));
    expect(await own, isTrue);
    expect(chatB.messages.map((m) => m.text), ['from the owner'],
        reason: "another's unsigned words taken from a history");
    for (final h in [a, b]) {
      await h.close();
    }
  }, skip: skip);

  test('the automod: blocked unsent, held until the owner lets it through, the approval handed to a latecomer, rules '
      'signed', () async {
    const rude = 'you are a stupid bitch';
    final owner = Keys.generate();
    final space = Space.create('Automod', owner);
    final a = await Hub.connect(url!, owner, 'sdk-test');
    final chatA = await SpaceChat.open(a, space, 'Owner');
    final memberKeys = Keys.generate();
    final b = await Hub.connect(url, memberKeys, 'sdk-test');
    final chatB = await SpaceChat.open(b, space, 'Member');
    final c = await Hub.connect(url, Keys.generate(), 'sdk-test');
    final chatC = await SpaceChat.open(c, space, 'Other member');
    final hubs = [a, b, c];
    try {
      await sleep(500);

      // What it blocks never goes out.
      await expectLater(
        chatB.send('n1gg3r'),
        throwsA(isA<AutomodBlocked>().having((e) => '$e', 'text', 'blocked by the automod: slur')),
      );

      // What it holds goes out held: its writer sees it, the owner is told, another member isn't shown it.
      final held = chatA.next((e) => e is HeldEvent && e.message.text == rude ? e : null);
      final sent = await chatB.send(rude);
      expect(sent.automod?.action, AutomodAction.hold);
      expect(chatB.messages.map((m) => m.text), contains(rude), reason: 'its writer sees it, marked held');
      final h = await held;
      expect(h.verdict.reasons.first.category, 'harassment');
      expect(chatA.mayReview, isTrue);
      expect(chatC.mayReview, isFalse);
      await sleep(300);
      expect(chatC.messages.map((m) => m.text), isNot(contains(rude)), reason: 'a member is not shown what is held');
      expect(chatC.held, hasLength(1));
      expect(() => chatC.approve(h.message.id), throwsA(isA<NotAllowed>()), reason: "a member can't let it through");

      // The owner lets it through: everyone is shown it.
      final shown = chatC.next((e) => said(e, rude));
      chatA.approve(h.message.id);
      expect(await shown, isTrue, reason: 'c was shown it once let through');
      expect(chatA.held, isEmpty);
      expect(chatC.held, isEmpty);

      // Someone who comes later is handed the approval with the history, signed by the owner.
      final d = await Hub.connect(url, Keys.generate(), 'sdk-test');
      hubs.add(d);
      final chatD = await SpaceChat.open(d, space, 'Late');
      await sleep(1500);
      expect(chatD.messages.map((m) => m.text), contains(rude), reason: 'the latecomer was shown it');
      expect(chatD.held, isEmpty);

      // An edit is looked at again: held and edited into what is fine, it is shown; shown and edited into what the
      // automod holds, it is taken out of sight; held and taken away by its writer, it is gone.
      const rude2 = 'ok you dumb bitch';
      final heldAgain = chatC.next((e) => e is HeldEvent && e.message.text == rude2 ? e.message.id : null);
      final second = await chatB.send(rude2);
      expect(await heldAgain, second.id);
      final released = chatC.next((e) => e is ReleasedEvent && e.id == second.id ? e.by : null);
      chatB.edit(second.id, 'you are kind');
      expect(await released, b.id);
      expect(chatC.messages.map((m) => m.text), contains('you are kind'));
      final reheld = chatC.next((e) => e is HeldEvent && e.message.id == second.id ? e.message.text : null);
      chatB.edit(second.id, rude2);
      expect(await reheld, rude2);
      expect(chatC.messages.map((m) => m.id), isNot(contains(second.id)));
      final gone = chatC.next((e) => e is DeletedEvent && e.id == second.id ? true : null);
      chatB.delete(second.id);
      expect(await gone, isTrue);
      expect(chatC.held, isEmpty);

      // Only the owner and admins set the rules: a member can't, and rules a member signs anyway aren't taken.
      expect(
        () => chatB.setAutomod(chatB.automod.copyWith(level: AutomodLevel.off)),
        throwsA(isA<NotAllowed>().having((e) => '$e', 'text', contains('only the owner and admins'))),
      );
      final forged = SpaceAutomod.sign(space.chatRoom, const AutomodRules(level: AutomodLevel.off), 99, memberKeys);
      b.sendRoom(space.chatRoom, seal(space.key, jsonEncode({'t': 'automod', 'a': forged.toJson()})));
      await sleep(500);
      expect(chatC.automod.level, AutomodLevel.standard, reason: "a member's rules are not taken");

      // The owner turns it off: what it would have held is shown.
      final off = chatC.next((e) => e is AutomodEvent && e.rules.level == AutomodLevel.off ? true : null);
      chatA.setAutomod(chatA.automod.copyWith(level: AutomodLevel.off));
      expect(await off, isTrue, reason: "c took the owner's rules");
      final plain = chatC.next((e) => said(e, 'kys'));
      await chatB.send('kys');
      expect(await plain, isTrue, reason: 'nothing held with the automod off');

      // A bad name is shown as a stand-in, once it is back on.
      chatA.setAutomod(chatA.automod.copyWith(level: AutomodLevel.standard));
      await sleep(300);
      expect(chatC.automod.level, AutomodLevel.standard);
      final named = chatC.next((e) => e is HelloEvent && e.person.id == b.id ? e.person.name : null);
      chatB.rename('xX_n1gger_Xx');
      expect(await named, 'Member ${b.id.substring(0, 4)}');
      expect(chatB.name, 'xX_n1gger_Xx', reason: 'its owner still sees their own');
    } finally {
      for (final h in hubs) {
        await h.close();
      }
    }
  }, skip: skip, timeout: const Timeout(Duration(seconds: 60)));

  test("the automod: one's own edits are looked at; a member's approval with a far edit time keeps nothing held from "
      "the owner's", () async {
    const rude = 'you are a stupid bitch';
    final owner = Keys.generate();
    final space = Space.create('Automod approvals', owner);
    final a = await Hub.connect(url!, owner, 'sdk-test');
    final chatA = await SpaceChat.open(a, space, 'Owner');
    final memberKeys = Keys.generate();
    final b = await Hub.connect(url, memberKeys, 'sdk-test');
    final chatB = await SpaceChat.open(b, space, 'Member');
    final c = await Hub.connect(url, Keys.generate(), 'sdk-test');
    final chatC = await SpaceChat.open(c, space, 'Other member');
    final hubs = [a, b, c];
    try {
      await sleep(500);

      // An edit is held to what a message is: what the automod would block isn't said, what it would hold is marked.
      final fine = chatC.next((e) => said(e, 'hello'));
      final hello = await chatB.send('hello');
      expect(await fine, isTrue);
      expect(() => chatB.edit(hello.id, 'n1gg3r'),
          throwsA(isA<AutomodBlocked>().having((e) => '$e', 'text', 'blocked by the automod: slur')));
      expect(hello.text, 'hello', reason: 'a blocked edit changes nothing');
      final reheld = chatC.next((e) => e is HeldEvent && e.message.id == hello.id ? true : null);
      chatB.edit(hello.id, rude);
      expect(hello.automod?.action, AutomodAction.hold);
      expect(await reheld, isTrue);
      final back = chatC.next((e) => e is ReleasedEvent && e.id == hello.id ? true : null);
      chatB.edit(hello.id, 'hello again');
      expect(hello.automod, isNull);
      expect(await back, isTrue);
      // The owner is exempt: nothing of theirs is looked at.
      final mine = await chatA.send('hello');
      chatA.edit(mine.id, rude);
      expect(mine.automod, isNull);

      // The member signs an approval of a message of their own before saying it, its edit time as far ahead as can
      // be, and says both: it doesn't count, and it doesn't keep the owner's from counting.
      const id = '00112233aabbccdd';
      final forged = AutomodApproval.sign(space.chatRoom, id, 9007199254740991, rude, memberKeys);
      b.sendRoom(space.chatRoom, seal(space.key, jsonEncode({'t': 'amok', 'a': forged.toJson()})), keep: true);
      await sleep(300);
      final heldA = chatA.next((e) => e is HeldEvent && e.message.id == id ? true : null);
      final heldC = chatC.next((e) => e is HeldEvent && e.message.id == id ? true : null);
      final at = DateTime.now().millisecondsSinceEpoch;
      b.sendRoom(space.chatRoom, seal(space.key, jsonEncode({'t': 'msg', 'id': id, 'x': rude, 'at': at, 'n': 'Member'})),
          keep: true);
      expect(await heldA, isTrue);
      expect(await heldC, isTrue, reason: "the member's own approval doesn't let it through");
      final shown = chatC.next((e) => said(e, rude));
      chatA.approve(id);
      expect(await shown, isTrue, reason: "the owner's approval counts beside the member's");
      expect(chatC.held, isEmpty);

      // A latecomer, handed the member's approval before the message, is shown it too.
      final d = await Hub.connect(url, Keys.generate(), 'sdk-test');
      hubs.add(d);
      final chatD = await SpaceChat.open(d, space, 'Late');
      await sleep(1500);
      expect(chatD.messages.map((m) => m.id), contains(id));
      expect(chatD.held, isEmpty);
    } finally {
      for (final h in hubs) {
        await h.close();
      }
    }
  }, skip: skip, timeout: const Timeout(Duration(seconds: 60)));

  test('the automod: rules an admin signs before the roster naming them admin are taken once it comes, whatever a '
      'member signs', () async {
    const rude = 'you are a stupid bitch';
    final owner = Keys.generate();
    final space = Space.create('Automod waiting', owner);
    final a = await Hub.connect(url!, owner, 'sdk-test');
    final chatA = await SpaceChat.open(a, space, 'Owner');
    final memberKeys = Keys.generate();
    final b = await Hub.connect(url, memberKeys, 'sdk-test');
    final chatB = await SpaceChat.open(b, space, 'Member');
    final c = await Hub.connect(url, Keys.generate(), 'sdk-test');
    final chatC = await SpaceChat.open(c, space, 'Other member');
    final adminKeys = Keys.generate();
    final e = await Hub.connect(url, adminKeys, 'sdk-test');
    await SpaceChat.open(e, space, 'Admin to be');
    final hubs = [a, b, c, e];
    try {
      await sleep(500);
      final held = chatC.next((x) => x is HeldEvent && x.message.text == rude ? true : null);
      await chatB.send(rude);
      expect(await held, isTrue);

      // A member signs rules of their own at a version as high as can be: never taken, and they push out nobody's.
      final mine = SpaceAutomod.sign(space.chatRoom, const AutomodRules(level: AutomodLevel.relaxed), 9007199254740991, memberKeys);
      b.sendRoom(space.chatRoom, seal(space.key, jsonEncode({'t': 'automod', 'a': mine.toJson()})));
      await sleep(300);

      // Signed by one who is a member yet: kept waiting, not taken.
      final rules = SpaceAutomod.sign(space.chatRoom, const AutomodRules(level: AutomodLevel.off), 1, adminKeys);
      e.sendRoom(space.chatRoom, seal(space.key, jsonEncode({'t': 'automod', 'a': rules.toJson()})));
      await sleep(500);
      expect(chatC.automod.level, AutomodLevel.standard);
      expect(chatC.held, hasLength(1));

      // The owner names them admin: the rules waiting are taken, and what they let through is shown.
      final taken = chatC.next((x) => x is AutomodEvent && x.rules.level == AutomodLevel.off ? true : null);
      final shown = chatC.next((x) => said(x, rude));
      chatA.grantAdmin(adminKeys.id);
      expect(await taken, isTrue);
      expect(await shown, isTrue);
      expect(chatC.held, isEmpty);
      expect(chatC.automod.level, AutomodLevel.off);
    } finally {
      for (final h in hubs) {
        await h.close();
      }
    }
  }, skip: skip, timeout: const Timeout(Duration(seconds: 60)));
}
