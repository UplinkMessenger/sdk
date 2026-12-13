// Push notifications in a Flutter app, shown as a program that runs anywhere: the parts that come from Flutter plugins
// (`firebase_messaging` for the token and the pushes, `flutter_local_notifications` to show them) are passed in, so it
// reads without them. In the app:
//
//   final messaging = FirebaseMessaging.instance;
//   final pushes = Pushes(
//     token: () async => Platform.isIOS ? await messaging.getAPNSToken() : await messaging.getToken(),
//     tokenChanges: messaging.onTokenRefresh,
//     show: (id, title, body) => notifications.show(id.hashCode, title, body, details),
//   );
//   await pushes.start(chat, platform: Platform.isIOS ? 'apns' : 'fcm');
//   FirebaseMessaging.onMessage.listen((m) => pushes.handle(m.data, held));
//   // A top-level function, run with the app in the background; `loadHeld` reads what [HeldForPushes] kept.
//   FirebaseMessaging.onBackgroundMessage((m) async => pushes.handle(m.data, await loadHeld()));
//
// A data-only push comes to `onBackgroundMessage` on Android always; on iOS a background push wakes the app only now and
// then, so for every one to be seen register with `ios: 'nse'` and open the hint in a notification service extension.
//
//   dart run example/push.dart <hub url> <space link> <name> <device token>
//
// registers the token for the space's leaders' posts and replies to this install, and takes it off again after a
// minute. What the relay pushes goes to APNs or FCM, and from there to the phone's [Pushes.handle].
import 'dart:async';
import 'dart:io';

import 'package:uplink_sdk/uplink_sdk.dart';

/// What this device wants to be woken for, as the app's settings say.
const wants = [PushKind.leaderPost, PushKind.replyToMe];

/// What a push needs to be judged when the chat isn't open, kept by the app (in secure storage): this install's id,
/// and each space's push key and roster, by scope.
class HeldForPushes {
  HeldForPushes(this.me);

  final String me;
  final spaces = <String, ({PushKeys keys, Roster roster})>{};

  /// Keeps [chat]'s space: call it when the chat opens and on each [RosterEvent].
  void keep(SpaceChat chat) => spaces[chat.pushKeys.scope] = (keys: chat.pushKeys, roster: chat.roster);
}

class Pushes {
  Pushes({required this.token, required this.tokenChanges, required this.show});

  /// The token APNs or FCM gave the app; null where there is none yet.
  final Future<String?> Function() token;
  final Stream<String> tokenChanges;

  /// Shows a notification: one for each message id, however often it is pushed.
  final Future<void> Function(String id, String title, String body) show;

  StreamSubscription<String>? _tokens;

  /// Registers for [chat]'s space, again whenever the token changes.
  Future<void> start(SpaceChat chat, {required String platform}) async {
    Future<void> register(String? t) async {
      if (t == null) return;
      try {
        await chat.registerPush(
            PushRegistration(platform: platform, token: t, wants: wants, ios: platform == 'apns' ? 'bg' : null));
      } on HubException catch (e) {
        // A relay that sends no pushes says so: the app goes on without them.
        stderr.writeln('pushes: ${e.message}');
      }
    }

    await register(await token());
    _tokens = tokenChanges.listen(register);
  }

  /// On signing out: off every space's pushes at the relay.
  Future<void> signOut(Hub hub) async {
    await _tokens?.cancel();
    await unregisterAllPush(hub);
  }

  /// A push's data (`{u: "1", s: <scope>, h: <sealed hint>}`): opened, and shown where it is for this device.
  Future<void> handle(Map<String, Object?> data, HeldForPushes held) async {
    final space = held.spaces[data['s']];
    final h = data['h'];
    if (space == null || h is! String) return;
    final hint = openHintBase64(space.keys, h);
    if (hint == null) return;
    final why = hintShows(hint, me: held.me, roster: space.roster, wants: wants);
    if (why == null) return;
    // The words aren't in the push: tapping opens the chat at the message, which shows them.
    await show(
        hint.id, why == PushKind.replyToMe ? '${hint.name} replied to you' : '${hint.name} posted', 'Tap to read');
  }
}

Future<void> main(List<String> args) async {
  if (args.length < 4) {
    stderr.writeln('push <hub url> <space link> <name> <device token>');
    exit(2);
  }
  final keys = Keys.generate();
  final hub = await Hub.connect(args[0], keys, 'push-example');
  final chat = await SpaceChat.open(hub, Space.fromLink(args[1]), args[2]);
  final held = HeldForPushes(hub.id)..keep(chat);
  chat.events.listen((e) {
    if (e is RosterEvent) held.keep(chat);
  });
  final pushes = Pushes(
    token: () async => args[3],
    tokenChanges: const Stream.empty(),
    show: (id, title, body) async => print('[$id] $title: $body'),
  );
  await pushes.start(chat, platform: 'fcm');
  print('registered in scope ${chat.pushKeys.scope} for ${held.spaces.length} space');
  await Future<void>.delayed(const Duration(minutes: 1));
  await pushes.signOut(hub);
  await chat.close();
  await hub.close();
}
