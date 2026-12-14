/// # uplink_sdk
///
/// The Uplink protocol in Dart, for Flutter and for servers, held byte for byte to the app and to the Rust core by the
/// same test vectors: an install's keys and name, signing in to a relay's hub, rooms, a space's room, token and key
/// made from its seed, and the space's chat with its roles, all sealed end to end. The relay carries bytes it cannot
/// read. What a space's chat believes is in the repository's `PROTOCOL.md`: messages, edits and deletions are signed by
/// their writers, rosters by the space's owner or an admin, each bound to its space.
///
/// ```dart
/// final keys = Keys.generate();
/// final space = Space.create('Lobby', keys);
/// final hub = await Hub.connect('wss://satellite.im/hub', keys, 'bot');
/// final chat = await SpaceChat.open(hub, space, 'Lobby bot');
/// chat.events.listen((e) {
///   if (e is MessageEvent) print('${e.message.name}: ${e.message.text}');
/// });
/// await chat.send('Hello from Dart');
/// ```
library;

export 'src/automod.dart';
export 'src/automod_signed.dart';
export 'src/chat.dart';
export 'src/crypto.dart';
export 'src/embed.dart';
export 'src/groups.dart';
export 'src/hub.dart';
export 'src/json.dart';
export 'src/members.dart';
export 'src/moderation.dart';
export 'src/pins.dart';
export 'src/push.dart';
export 'src/roster.dart';
export 'src/space.dart';
export 'src/text.dart';
