/// Push notifications that say nothing (`PROTOCOL.md`, "Push"; `core/src/push.rs`): a device registers its APNs or FCM
/// token with the relay for a space, and whoever writes there hands the relay a **hint** with the message: what kind it
/// is (a leader's post, a reply) and, sealed so only the space's members can open it, the message's id and who wrote
/// it. Never its words.
///
/// The relay learns who registered and that something was said; of a reply, only a **bucket** (one byte of a keyed
/// hash) of whoever is answered, and wakes every device in it that wants replies. Each opens the hint ([openHint]) and
/// shows it only where [hintShows] says so.
///
/// Every name here comes from one key ([PushKeys.of]): the space's key today. A space whose members' key turns when
/// someone is put out (members-only spaces) moves its pushes with it, and the removed device is left registered where
/// nobody hints any more.
library;

import 'dart:convert';
import 'dart:typed_data';

import 'chat.dart';
import 'crypto.dart';
import 'hub.dart';
import 'roster.dart';
import 'text.dart';

/// The packet kind a hint is signed as.
const hintKind = 'push';

/// The most people a reply hint names, and buckets it carries.
const hintToMost = 8;

/// A sealed hint's text is padded with spaces to a multiple of this many bytes, so its size says little.
const hintPad = 256;

/// The longest device token taken.
const tokenMost = 4096;

/// What a device wants to be woken for.
enum PushKind {
  /// A post by a leader ([isLeader]): `lp` on the wire.
  leaderPost('lp'),

  /// An answer to something this install wrote: `rm` on the wire.
  replyToMe('rm');

  const PushKind(this.wire);

  /// Its word on the wire.
  final String wire;

  /// The kind a wire word is; null for one not known.
  static PushKind? ofWire(String w) => switch (w) { 'lp' => leaderPost, 'rm' => replyToMe, _ => null };
}

List<T> _once<T>(Iterable<T> xs) => xs.toSet().toList();

/// Everything a space's pushes are named and sealed with, made from one key.
class PushKeys {
  PushKeys._(Uint8List key)
      : scope = toHex(derive(key, 'push scope').sublist(0, 16)),
        token = toHex(derive(key, 'push token')),
        hintKey = derive(key, 'push hint'),
        replyKey = derive(key, 'push reply');

  PushKeys._kept(this.scope, this.token, this.hintKey, this.replyKey);

  /// The names made from [key] (a space's key, or the members' key where a space has one).
  factory PushKeys.of(Uint8List key) => PushKeys._(key);

  /// The keys as an app keeps them, to open hints where the chat isn't open (a background push handler, in its own
  /// isolate): `{"v":1,"s":scope,"t":token,"h":hint key,"r":reply key}`, all lowercase hex, in that order. Read back
  /// with [PushKeys.fromJson].
  ///
  /// It holds no message key: the hint key opens only hints, and the token only registers. Keep it in place of the
  /// space's key, which opens every message; it is still a secret, so keep it in the device's secure store
  /// (`flutter_secure_storage`: the Keychain, the Keystore). In a members-only space it changes when the members' key
  /// turns ([PushKeysEvent]): keep the newest.
  Map<String, Object?> toJson() => {'v': 1, 's': scope, 't': token, 'h': toHex(hintKey), 'r': toHex(replyKey)};

  /// The keys [toJson] kept; null where [j] isn't exactly that: `v` 1, `s` 32 lowercase hex digits, `t`, `h` and `r`
  /// 64 each, and nothing else.
  static PushKeys? fromJson(Object? j) {
    if (j is! Map || j.length != 5 || j['v'] is! int || j['v'] != 1) return null;
    String? hex(String k, int n) {
      final v = j[k];
      return v is String && isHex(v, n) ? v : null;
    }

    final (s, t, h, r) = (hex('s', 32), hex('t', 64), hex('h', 64), hex('r', 64));
    if (s == null || t == null || h == null || r == null) return null;
    return PushKeys._kept(s, t, fromHex(h), fromHex(r));
  }

  /// What the relay knows the registrations and hints of this key by (16 bytes as hex).
  final String scope;

  /// What lets one register or hint in the scope (32 bytes as hex): the relay keeps its hash, as a room's token.
  final String token;

  /// What a hint is sealed with.
  final Uint8List hintKey;

  /// What a reply's bucket is a keyed hash under.
  final Uint8List replyKey;

  /// The bucket [id]'s replies are pushed to: the first byte of HMAC-SHA256 of the id under the reply key.
  int bucket(String id) => hmac(replyKey, utf8.encode(id))[0];

  /// The buckets of [ids]: sorted, each once, [hintToMost] at most.
  List<int> buckets(Iterable<String> ids) => (_once(ids.map(bucket))..sort()).take(hintToMost).toList();
}

/// What a hint says, sealed: the message it is of, and why a device might be woken for it. No words.
class Hint {
  const Hint({
    required this.id,
    this.from = '',
    required this.name,
    required this.at,
    required this.kinds,
    this.to = const [],
    this.replyTo,
    this.thread,
  });

  /// The message's id.
  final String id;

  /// Who signed it (the message's writer). Ignored when sealing: the signer's.
  final String from;

  /// The name its writer wrote under.
  final String name;

  /// When the message was written.
  final int at;

  /// Why it may wake someone, in the order said, each once.
  final List<PushKind> kinds;

  /// Whoever it answers ([PushKind.replyToMe]): sorted, each once, [hintToMost] at most.
  final List<String> to;

  /// The message it replies to.
  final String? replyTo;

  /// The post whose thread it is in.
  final String? thread;

  /// Its fields as signed, in this order: `id`, `at`, `n`, `w`, `to`, then `rp` and `th` where there are.
  Map<String, Object?> get fields => {
        'id': id,
        'at': at,
        'n': cutText(name, nameMost),
        'w': [for (final k in _once(kinds)) k.wire],
        'to': (_once(to)..sort()).take(hintToMost).toList(),
        if (replyTo != null) 'rp': replyTo,
        if (thread != null) 'th': thread,
      };
}

/// An id of a message as a hint names it: 1 to 64 characters.
String? _messageId(Object? v) => v is String && v.isNotEmpty && v.runes.length <= 64 ? v : null;

Hint? _hintOf(Map<String, Object?> f, String from) {
  final id = _messageId(f['id']);
  final at = timeOf(f['at']);
  final n = f['n'], w = f['w'], to = f['to'];
  if (id == null || at == null || n is! String || w is! List || to is! List) return null;
  final kinds = _once(w.whereType<String>().map(PushKind.ofWire).whereType<PushKind>());
  if (kinds.isEmpty || to.length > hintToMost || !to.every((t) => t is String && isId(t))) return null;
  return Hint(
    id: id,
    from: from,
    name: cutText(n, nameMost),
    at: at,
    kinds: kinds,
    to: to.cast<String>(),
    replyTo: _messageId(f['rp']),
    thread: _messageId(f['th']),
  );
}

/// The text a hint is sealed as: its signed packet, then spaces to a multiple of [hintPad] bytes.
String hintText(PushKeys push, Keys signer, Hint hint) {
  final t = signPacket(signer, push.scope, hintKind, hint.fields);
  return t + ' ' * ((hintPad - utf8.encode(t).length % hintPad) % hintPad);
}

/// [hint] signed by [signer] and sealed for the space's members: what goes to the relay as the frame's `h`.
Uint8List sealHint(PushKeys push, Keys signer, Hint hint) => seal(push.hintKey, hintText(push, signer, hint));

/// [sealHint] with a nonce of the caller's: for test vectors only.
Uint8List sealHintWithNonce(PushKeys push, Keys signer, Hint hint, List<int> nonce) =>
    sealWithNonce(push.hintKey, nonce, hintText(push, signer, hint));

final _base64 = RegExp(r'^[A-Za-z0-9+/]*={0,2}$');

/// What a sealed hint says, where it was sealed with these keys and signed by its writer; null otherwise.
Hint? openHint(PushKeys push, List<int> sealed) {
  final clear = open(push.hintKey, sealed);
  if (clear == null) return null;
  final String text;
  try {
    text = const Utf8Decoder(allowMalformed: false).convert(clear);
  } on FormatException {
    return null;
  }
  var end = text.length;
  while (end > 0 && text.codeUnitAt(end - 1) == 0x20) {
    end--;
  }
  final s = openSigned(text.substring(0, end), hintKind, push.scope);
  return s == null ? null : _hintOf(s.fields, s.writer);
}

/// [openHint] of a push's `h`, as the relay hands it on (standard base64).
Hint? openHintBase64(PushKeys push, String h) {
  if (h.length % 4 != 0 || !_base64.hasMatch(h)) return null;
  try {
    return openHint(push, base64.decode(h));
  } on FormatException {
    return null;
  }
}

/// Whether [id] leads the space: its owner, or someone who may post and whose role outranks the one newcomers get. In a
/// feed that is whoever posts; in an open chat, its moderators and admins.
bool isLeader(Roster roster, String id) {
  if (roster.isOwner(id)) return true;
  // Nobody is ever named "": its role is the one newcomers get.
  return roster.can(id, Perm.chat) && roster.roleOf(id).rank > roster.roleOf('').rank;
}

/// The message a message answers, whose writer a reply wakes: the one it replies to, else the comment or reply it is
/// under ([Message.parent]), else the post whose thread it is in.
String? parentOf(Message m) => m.replyTo ?? m.parent ?? m.thread;

/// Whether a device that is [me], holds [roster] and wants [wants] shows [hint], and as what: a reply to it first, then
/// a leader's post; null where it doesn't. Never its own, a banned writer's, or one dated more than 5 minutes after
/// [now] (milliseconds; the clock's where null).
PushKind? hintShows(Hint hint,
    {required String me, required Roster roster, required Iterable<PushKind> wants, int? now}) {
  final at = now ?? DateTime.now().millisecondsSinceEpoch;
  if (hint.from == me || roster.banned.contains(hint.from) || hint.at > at + aheadMostMs) return null;
  if (wants.contains(PushKind.replyToMe) && hint.kinds.contains(PushKind.replyToMe) && hint.to.contains(me)) {
    return PushKind.replyToMe;
  }
  if (wants.contains(PushKind.leaderPost) &&
      hint.kinds.contains(PushKind.leaderPost) &&
      hint.thread == null &&
      isLeader(roster, hint.from)) {
    return PushKind.leaderPost;
  }
  return null;
}

/// A device's registration for a space's pushes.
class PushRegistration {
  const PushRegistration(
      {required this.platform, required this.token, required this.wants, this.env, this.app, this.ios});

  /// `apns` or `fcm`.
  final String platform;

  /// The token APNs or FCM gave the app.
  final String token;

  /// What it wants to be woken for.
  final List<PushKind> wants;

  /// APNs only: `sandbox` or `production` (the relay's default where none).
  final String? env;

  /// APNs only: the app's bundle id, the push's topic.
  final String? app;

  /// APNs only: `bg` (a background push, the default) or `nse` (an alert a notification service extension opens).
  final String? ios;
}

/// Whether a device token can be one: 1 to [tokenMost] printable ASCII characters, no spaces.
bool tokenOk(String t) => t.isNotEmpty && t.length <= tokenMost && t.codeUnits.every((c) => c >= 0x21 && c <= 0x7e);

/// The frame that registers this device, of the install [me], for [push]'s scope: with [me]'s reply bucket where it
/// wants replies. Throws [ArgumentError] where the registration can't be one.
Map<String, Object?> regFrame(PushKeys push, PushRegistration reg, String me) {
  if (!tokenOk(reg.token)) throw ArgumentError('a device token is 1 to $tokenMost printable characters');
  if (reg.platform != 'apns' && reg.platform != 'fcm') throw ArgumentError('a platform is apns or fcm');
  final wants = PushKind.values.where(reg.wants.contains).toList();
  if (wants.isEmpty) throw ArgumentError('nothing to be woken for');
  return {
    'push': 'reg',
    's': push.scope,
    'st': push.token,
    'p': reg.platform,
    'tok': reg.token,
    'w': [for (final k in wants) k.wire],
    if (wants.contains(PushKind.replyToMe)) 'rb': push.bucket(me),
    if (reg.env != null) 'env': reg.env,
    if (reg.app != null) 'app': reg.app,
    if (reg.ios != null) 'ios': reg.ios,
  };
}

/// The frame that unregisters this device: from one scope, or from every one where [scope] is null (signing out).
Map<String, Object?> unregFrame(String? scope) => {'push': 'unreg', if (scope != null) 's': scope};

/// The frame that hands the relay a hint: its kinds and buckets in the clear, the rest sealed.
Map<String, Object?> hintFrame(PushKeys push, Hint hint, List<int> sealed) => {
      'push': 'hint',
      's': push.scope,
      'st': push.token,
      'w': [for (final k in _once(hint.kinds)) k.wire],
      if (hint.kinds.contains(PushKind.replyToMe)) 'rb': push.buckets(hint.to),
      'h': base64.encode(sealed),
    };

/// The hint for a message [me] just sent, where it may wake anyone: a leader's post, or a reply to [parentWriter] (the
/// writer of [parentOf], where that message is held here and isn't [me]'s). Null where it wakes nobody.
Hint? hintFor(Message m, String me, Roster roster, String? parentWriter) {
  final kinds = <PushKind>[
    if (m.thread == null && isLeader(roster, me)) PushKind.leaderPost,
  ];
  final to = parentWriter != null && parentWriter != me && isId(parentWriter) ? [parentWriter] : <String>[];
  if (to.isNotEmpty) kinds.add(PushKind.replyToMe);
  if (kinds.isEmpty) return null;
  return Hint(id: m.id, from: me, name: m.name, at: m.at, kinds: kinds, to: to, replyTo: m.replyTo, thread: m.thread);
}

/// Says [frame] (a `reg` or `unreg`) and waits for the relay's answer: `{"push":"ok"}` or `{"push":"err"}` about it.
/// Throws [HubException] where the relay doesn't send pushes (its hello didn't say `push`), refuses, or doesn't answer.
Future<void> askRelay(Hub hub, Map<String, Object?> frame) async {
  if (!hub.info.push) throw const HubException('the relay refused: this relay sends no pushes');
  final about = frame['push'], scope = frame['s'];
  final answer = hub.next<bool>((e) {
    if (e is HubClosed) throw const HubException('the connection closed');
    if (e is! TextFrame || e.json['about'] != about || e.json['s'] != scope) return null;
    if (e.json['push'] == 'ok') return true;
    if (e.json['push'] == 'err') {
      final why = e.json['err'];
      throw HubException('the relay refused: ${why is String ? why : 'push'}');
    }
    return null;
  });
  hub.sendJson(frame);
  await answer;
}

/// Takes this device off every space's pushes: for signing out, before the hub is closed.
Future<void> unregisterAllPush(Hub hub) => askRelay(hub, unregFrame(null));
