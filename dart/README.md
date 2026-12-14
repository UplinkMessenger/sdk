# uplink_sdk

Uplink for Dart and Flutter: spaces, their chat and roles, sealed end to end. Pure Dart on
[pointycastle](https://pub.dev/packages/pointycastle) (the cryptography the app itself uses) and
[web_socket_channel](https://pub.dev/packages/web_socket_channel), so it runs in Flutter on every platform, the web
included, and in Dart on a server.

Held byte for byte to the Uplink app and the Rust core by the repository's shared test vectors
(`../vectors/core.json`): the same keys, names, links, rooms, sealed packets and signatures, so a space made here opens
in the app and the other way round.

```yaml
dependencies:
  uplink_sdk: ^0.1.0
```

```dart
import 'package:uplink_sdk/uplink_sdk.dart';

final keys = Keys.fromHex(platformKey);          // or Keys.generate(), then keep keys.scalarHex
final space = Space.fromLink(lobbyLink);         // or Space.create('Lobby', keys)
final hub = await Hub.connect('wss://satellite.im/hub', keys, 'bot');
final chat = await SpaceChat.open(hub, space, 'Lobby bot');

chat.events.listen((e) {
  switch (e) {
    case MessageEvent(:final message):
      print('${message.name}: ${message.text}');
    case RosterEvent(:final roster):
      print('roles changed, version ${roster.version}');
    default:
  }
});
await chat.send('Welcome!');

// Moderation, enforced by every device from the owner's signed roster:
chat.setRole(someoneId, Role.moderator);
chat.ban(spammerId);
```

To wait for something, start waiting before you cause it:

```dart
final heard = chat.next((e) => e is MessageEvent ? e.message : null);
await chat.send('anyone there?');
final reply = await heard; // the first message after next(), or a HubException after ten seconds
```

A space's messages, edits, deletions and kicks are signed by their writers (`Message.signed`), and its rosters name
their space: what a library believes is in [`../PROTOCOL.md`](../PROTOCOL.md). `Hub.connect` takes `ws://` only for this
machine and refuses a hub with only the old sign-in, unless told `allowInsecure: true` or `allowV1: true`.

## What is in it

| | |
| --- | --- |
| `Keys`, `seal`, `open`, `derive`, `conversationKey`, `verify` | P-256 keys and an install's name, AES-256-GCM sealing, HMAC-SHA256 key making, ECDSA (RFC 6979) |
| `Space` | A space from its seed: link, rooms, tokens and key; `readOnlyRoom()` for a room only the owner and named admins post in |
| `Hub` | Signing in to a relay's hub; rooms, packets to a room or a person, reactions, presence, the directory |
| `Roster`, `Role`, `Perm` | A space's signed roles: who may write (or only comment, under posts), moderate, remove and ban |
| `SpaceChat` | A space's chat: messages, replies, threads, edits, deletions, typing, catching up, moderation |
| `Embed`, `EmbedField`, `EmbedAction` | Cards in messages (`send(text, embeds: […])`): title, facts, buttons, a link and the app's own data |
| `signPacket`, `openSigned`, `readJson` | A signed packet written and read by hand, and JSON read strictly: `1.0` is no integer, in a browser too |
| `automodCheck`, `automodCheckName`, `AutomodRules`, `SpaceAutomod`, `AutomodApproval` | The automod (`../automod/README.md`): messages shown, held or blocked, names shown or stood in for; in a chat, `held`, `approve(id)`, `setAutomod(rules)`, `mayReview` |
| `PushKeys`, `openHintBase64`, `hintShows`, `unregisterAllPush` | Push notifications that carry no words (`../PROTOCOL.md`, "Push"): in a chat, `registerPush`, `unregisterPush`, `pushKeys`; a hint goes with a leader's post or a reply. `PushKeys.toJson` / `fromJson`: the keys a background isolate keeps, again on a `PushKeysEvent`. Flutter: `example/push.dart` |

Events are Dart 3 sealed classes (`HubEvent`, `ChatEvent`), so a `switch` over them is checked for every case.

## Tests

```sh
dart test                                                 # the shared vectors and the unit tests
UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub dart test         # and against a relay of your own
```

With a relay running, the live tests have two installs talk, a latecomer catch up, a ban hold, and Dart and the Rust
core hear each other (`cargo build --example chat` at the repository's root first).
