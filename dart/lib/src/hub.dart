/// A connection to a relay's hub (`wss://<host>/hub`): signing in with an install's key, rooms, packets to one person
/// and to a room, presence, and the directory. The protocol is the docs' "The hub" (satellite.im/docs/developer/hub/);
/// the relay's side is `relay/lib/hub.dart`, the Rust core's `core/src/hub.rs`.
///
/// Runs wherever `package:web_socket_channel` does: Flutter on every platform (the web too), and Dart on a server.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:web_socket_channel/web_socket_channel.dart';

import 'crypto.dart';

/// Binary frames' first byte.
abstract final class FrameKind {
  /// A packet to one person.
  static const toPeer = 0x01;

  /// A packet to a room.
  static const toRoom = 0x02;

  /// A packet to a room that the hub keeps for whoever joins later. Handed on as [toRoom].
  static const toRoomKept = 0x03;

  /// A reaction in a room, 512 bytes at most.
  static const toRoomReaction = 0x04;

  /// A packet a name sent itself, with the device that sent it.
  static const fromDevice = 0x07;

  /// A packet to one in a room alone. Arrives as [toRoom].
  static const toRoomOne = 0x09;
}

/// What the hub says, as it says it.
sealed class HubEvent {
  const HubEvent();
}

/// A sealed packet from one person.
final class PeerPacket extends HubEvent {
  const PeerPacket(this.from, this.payload);
  final String from;
  final Uint8List payload;
}

/// A sealed packet said in a room.
final class RoomPacket extends HubEvent {
  const RoomPacket(this.room, this.from, this.payload);
  final String room;
  final String from;
  final Uint8List payload;
}

/// A reaction said in a room.
final class RoomReaction extends HubEvent {
  const RoomReaction(this.room, this.from, this.payload);
  final String room;
  final String from;
  final Uint8List payload;
}

/// A name's first device came into a room.
final class RoomCame extends HubEvent {
  const RoomCame(this.room, this.id);
  final String room;
  final String id;
}

/// A name's last device left a room.
final class RoomWent extends HubEvent {
  const RoomWent(this.room, this.id);
  final String room;
  final String id;
}

/// A watched name came, went, was put away or became busy.
final class Presence extends HubEvent {
  const Presence(this.id, this.here, this.at);
  final String id;
  final bool here;
  final int? at;
}

/// An answer from the directory (`{"dir": …}`).
final class DirAnswer extends HubEvent {
  const DirAnswer(this.json);
  final Map<String, Object?> json;
}

/// Any other text frame.
final class TextFrame extends HubEvent {
  const TextFrame(this.json);
  final Map<String, Object?> json;
}

/// The connection closed.
final class HubClosed extends HubEvent {
  const HubClosed([this.code]);

  /// The close code the hub gave (4409: a newer connection took its place, from the same name and device, or any where
  /// the name has too many); null where this side closed it or none was given.
  final int? code;
}

/// What the hub said of itself in its hello.
class HubInfo {
  const HubInfo({
    required this.react,
    required this.roomOne,
    this.push = false,
    required this.v2,
    required this.now,
    required this.since,
    required this.held,
  });

  /// It takes reactions ([FrameKind.toRoomReaction]).
  final bool react;

  /// It takes a packet to one in a room ([FrameKind.toRoomOne]).
  final bool roomOne;

  /// It sends push notifications: it takes registrations and hints (`PROTOCOL.md`, "Push").
  final bool push;

  /// The sign-in bound to a host.
  final bool v2;

  /// Its clock and when it started, in milliseconds.
  final int now;
  final int since;

  /// How many packets it held for this name, handed over right after signing in.
  final int held;
}

/// An error the relay answered with, or a connection that failed.
class HubException implements Exception {
  const HubException(this.message);
  final String message;
  @override
  String toString() => 'HubException: $message';
}

/// The fewest bytes a hub's number may have: with fewer, a signature over it could be used twice.
const _nonceLeast = 16;

/// The host a v2 sign-in names: lower case, with its port where it is not the scheme's own (`ws` 80, `wss` 443). Throws
/// [HubException] where it is longer than 255 bytes.
String hostOf(String url) {
  final u = Uri.parse(url);
  final own = switch (u.scheme) { 'wss' || 'https' => 443, 'ws' || 'http' => 80, _ => null };
  var host = u.host.toLowerCase();
  if (host.contains(':')) host = '[$host]';
  if (u.hasPort && u.port != own) host = '$host:${u.port}';
  if (utf8.encode(host).length > 255) throw const HubException("a hub's host is 255 bytes at most");
  return host;
}

/// Whether [host] (as [Uri.host] gives it) is this machine: where `ws://` is taken without asking.
bool _isLocal(String host) {
  final h = host.toLowerCase().replaceFirst(RegExp(r'\.+$'), '');
  if (h == 'localhost' || h.endsWith('.localhost')) return true;
  try {
    if (host.contains(':')) {
      final b = Uri.parseIPv6Address(host);
      return b.last == 1 && b.take(15).every((x) => x == 0);
    }
    return Uri.parseIPv4Address(host).first == 127;
  } on FormatException {
    return false;
  }
}

/// What an install signs to sign in: `ghost-hub v1 ` and the hub's number, or with a host (v2) the host bound in.
Uint8List signInMessage(List<int> nonce, [String? host]) {
  if (host == null) return concatBytes([utf8.encode('ghost-hub v1 '), nonce]);
  final h = utf8.encode(host.toLowerCase());
  return concatBytes([
    utf8.encode('ghost-hub v2 '),
    [h.length],
    h,
    nonce,
  ]);
}

HubEvent? _readBinary(Uint8List b) {
  if (b.isEmpty) return null;
  String hex(int from, int to) => toHex(b.sublist(from, to));
  switch (b[0]) {
    case FrameKind.toPeer:
      return b.length > 17 ? PeerPacket(hex(1, 17), b.sublist(17)) : null;
    case FrameKind.fromDevice:
      if (b.length <= 18) return null;
      final start = 18 + b[17];
      return b.length > start ? PeerPacket(hex(1, 17), b.sublist(start)) : null;
    case FrameKind.toRoom:
      return b.length > 33 ? RoomPacket(hex(1, 17), hex(17, 33), b.sublist(33)) : null;
    case FrameKind.toRoomReaction:
      return b.length > 33 ? RoomReaction(hex(1, 17), hex(17, 33), b.sublist(33)) : null;
  }
  return null;
}

Uint8List _hexOrThrow(String h, String what) {
  try {
    return fromHex(h);
  } on FormatException {
    throw ArgumentError('bad $what');
  }
}

Map<String, Object?>? _json(String s) {
  try {
    final v = jsonDecode(s);
    return v is Map<String, Object?> ? v : null;
  } on FormatException {
    return null;
  }
}

/// A signed-in connection to a hub.
class Hub {
  Hub._(this._ws, this.keys, this.device, this.info) : id = keys.id;

  final WebSocketChannel _ws;
  final Keys keys;

  /// This install's name on the hub.
  final String id;

  /// Which device this connection is.
  final String device;

  /// What the hub said of itself.
  final HubInfo info;

  final _events = StreamController<HubEvent>.broadcast(sync: true);
  final _joins = <String, Completer<Map<String, Object?>>>{};
  StreamSubscription<Object?>? _sub;
  var _seq = 1;
  var _closed = false;

  /// Opens [url] (`wss://satellite.im/hub`, or `ws://127.0.0.1:8787/hub` for a relay of your own) and signs in as
  /// [keys], as the device [device] (64 characters at most; one name may be signed in from 8 devices at once).
  ///
  /// [allowV1] signs in to a hub that offers only the v1 sign-in, which names no hub: a hub answering it could sign in
  /// with the answer, as this install, at any other v1 hub. [allowInsecure] takes `ws://` (no TLS) for a host that isn't
  /// this machine. Both are refused unless asked for.
  static Future<Hub> connect(
    String url,
    Keys keys,
    String device, {
    Duration timeout = const Duration(seconds: 10),
    bool allowV1 = false,
    bool allowInsecure = false,
  }) async {
    final address = Uri.parse(url);
    // Only these two: some platforms would take http:// for ws://.
    if (address.scheme != 'wss' && address.scheme != 'ws') {
      throw const HubException("a hub's address is wss://, or ws:// on this machine");
    }
    if (address.scheme == 'ws' && !allowInsecure && !_isLocal(address.host)) {
      throw const HubException('ws:// (no TLS) is taken only for this machine: use wss://, or allowInsecure');
    }
    final host = hostOf(url);
    final ws = WebSocketChannel.connect(address);
    // Until signed in, text frames are read in turn; anything else waits.
    final texts = <Map<String, Object?>>[];
    final early = <Object?>[];
    Object? failed;
    Completer<void>? wake;
    final sub = ws.stream.listen(
      (data) {
        if (data is String) {
          final j = _json(data);
          if (j == null) return;
          texts.add(j);
        } else {
          early.add(data);
        }
        wake?.complete();
        wake = null;
      },
      onError: (Object e) {
        failed ??= HubException('could not reach the hub: $e');
        wake?.complete();
        wake = null;
      },
      onDone: () {
        failed ??= const HubException('the connection closed');
        wake?.complete();
        wake = null;
      },
    );
    Future<Map<String, Object?>> nextText() async {
      final until = DateTime.now().add(timeout);
      while (true) {
        if (texts.isNotEmpty) return texts.removeAt(0);
        if (failed != null) throw failed!;
        final left = until.difference(DateTime.now());
        if (left <= Duration.zero) throw const HubException('no answer in time');
        final w = wake = Completer<void>();
        await w.future.timeout(left, onTimeout: () {});
      }
    }

    try {
      await ws.ready.timeout(timeout);
      // The hub speaks first, with a number made for this connection.
      final hello = await nextText();
      final nonceHex = hello['hello'];
      if (nonceHex is! String) throw const HubException('no hello');
      final Uint8List nonce;
      try {
        nonce = fromHex(nonceHex);
      } on FormatException {
        throw const HubException('no hello');
      }
      if (nonce.length < _nonceLeast) throw const HubException("the hub's number is too short to sign");
      final v2 = hello['v2'] == true;
      if (!v2 && !allowV1) {
        throw const HubException('the relay refused: this hub offers only the v1 sign-in, which another hub could answer '
            'as this install (allowV1 takes it)');
      }
      final sig = keys.sign(signInMessage(nonce, v2 ? host : null));
      ws.sink.add(
        jsonEncode({
          'id': keys.id,
          'key': base64.encode(keys.public),
          'sig': base64.encode(sig),
          'device': device,
          if (v2) 'v': 2,
          if (v2) 'host': host,
        }),
      );
      final answer = await nextText();
      if (answer['ok'] != true) {
        final err = answer['err'];
        throw HubException('the relay refused: ${err is String ? err : 'signing in'}');
      }
      int n(Object? v) => v is num ? v.toInt() : 0;
      final hub = Hub._(
        ws,
        keys,
        device,
        HubInfo(
          react: hello['react'] == true,
          roomOne: answer['one'] == true || hello['one'] == true,
          push: hello['push'] == true || answer['push'] == true,
          v2: v2,
          now: n(answer['now']),
          since: n(answer['since']),
          held: n(answer['held']),
        ),
      );
      // Whatever came after the answer and before the reader, in order, then everything else.
      hub._sub = sub;
      sub.onData(hub._read);
      sub.onError((Object _) {});
      sub.onDone(() => hub._gone(ws.closeCode));
      for (final t in texts) {
        hub._readText(t);
      }
      for (final e in early) {
        hub._read(e);
      }
      return hub;
    } catch (e) {
      await sub.cancel();
      unawaited(ws.sink.close().catchError((_) {}));
      if (e is TimeoutException) throw const HubException('no answer in time');
      rethrow;
    }
  }

  /// Everything the hub says from now on.
  Stream<HubEvent> get events => _events.stream;

  /// The first thing the hub says from now on that [pick] answers something for (not null).
  Future<R> next<R extends Object>(R? Function(HubEvent e) pick, {Duration timeout = const Duration(seconds: 10)}) =>
      firstPicked(events, pick, timeout);

  /// Whether the connection is closed.
  bool get closed => _closed;

  void _say(Object data) {
    if (_closed) throw const HubException('the connection closed');
    _ws.sink.add(data);
  }

  /// Sends any JSON frame as it is: for the parts of the protocol this library has no method for yet.
  void sendJson(Map<String, Object?> v) => _say(jsonEncode(v));

  /// Joins [room] (32 hex digits) with [token] (64 hex digits): the first to join sets the token. [readOnly] is a
  /// read-only room's `ro` (`ReadOnlyRoom.joinJson`). Answers the names of the others in it.
  Future<List<String>> join(
    String room,
    String token, {
    Map<String, Object?>? readOnly,
    Duration timeout = const Duration(seconds: 15),
  }) async {
    final a = await joinWith(room, token, {if (readOnly != null) 'ro': readOnly}, timeout: timeout);
    final members = a['members'];
    return members is List ? members.whereType<String>().toList() : [];
  }

  /// Joins [room] with [token] and [fields] besides (`mo` for a members-only room, say), and answers the hub's whole
  /// answer: `members`, and `mo: true` where the hub checks a members-only room's list.
  Future<Map<String, Object?>> joinWith(
    String room,
    String token,
    Map<String, Object?> fields, {
    Duration timeout = const Duration(seconds: 15),
  }) async {
    final done = _joins[room] = Completer<Map<String, Object?>>();
    sendJson({'join': room, 'token': token, ...fields});
    final Map<String, Object?> a;
    try {
      a = await done.future.timeout(timeout);
    } on TimeoutException {
      _joins.remove(room);
      throw const HubException('no answer in time');
    }
    if (a['ok'] != true) {
      final err = a['err'];
      throw HubException('the relay refused: ${err is String ? err : 'join'}');
    }
    return a;
  }

  /// Leaves [room].
  void leave(String room) => sendJson({'leave': room});

  /// Says [payload] (already sealed) to everyone else in [room]; with [keep] the hub also keeps it for whoever joins
  /// later (300 frames, 7 days or more as the relay is set).
  void sendRoom(String room, List<int> payload, {bool keep = false}) => _say(
        concatBytes([
          [keep ? FrameKind.toRoomKept : FrameKind.toRoom],
          _hexOrThrow(room, 'room'),
          payload,
        ]),
      );

  /// Says [payload] in [room] to the devices of [to] alone, where the hub takes that; to everyone otherwise.
  void sendRoomTo(String room, String to, List<int> payload) {
    if (!info.roomOne) return sendRoom(room, payload);
    _say(
      concatBytes([
        [FrameKind.toRoomOne],
        _hexOrThrow(room, 'room'),
        _hexOrThrow(to, 'name'),
        payload,
      ]),
    );
  }

  /// A reaction in [room]: 512 bytes at most, kept, and the one thing a reader in a read-only room may say to all.
  void sendReaction(String room, List<int> payload) => _say(
        concatBytes([
          [info.react ? FrameKind.toRoomReaction : FrameKind.toRoomKept],
          _hexOrThrow(room, 'room'),
          payload,
        ]),
      );

  /// A packet (already sealed) to every device of the name [to]; held for them while they are away. Answers its
  /// number.
  int sendTo(String to, List<int> payload) {
    final seq = _seq;
    _seq = (_seq + 1) & 0xffffffff;
    final n = ByteData(4)..setUint32(0, seq);
    _say(
      concatBytes([
        [FrameKind.toPeer],
        n.buffer.asUint8List(),
        _hexOrThrow(to, 'name'),
        payload,
      ]),
    );
    return seq;
  }

  /// Asks to be told when these names come and go (500 at most for a connection).
  void watch(List<String> ids) => sendJson({'watch': ids});

  /// Who holds a username: their name and public key (base64), or null.
  Future<({String id, String key})?> whois(String username) async {
    final name = username.trim().replaceFirst(RegExp(r'^@+'), '').toLowerCase();
    final answer = next<Map<String, Object?>>((e) {
      if (e is HubClosed) throw const HubException('the connection closed');
      if (e is! DirAnswer) return null;
      final j = e.json;
      if (j['dir'] == 'whois' && j['name'] == name) return j;
      if (j['dir'] == 'err' && j['about'] == 'whois') {
        throw HubException('the relay refused: ${j['err'] is String ? j['err'] : 'whois'}');
      }
      return null;
    });
    sendJson({'dir': 'whois', 'name': name});
    final a = await answer;
    if (a['none'] == true) return null;
    return (id: '${a['id'] ?? ''}', key: '${a['key'] ?? ''}');
  }

  /// Closes the connection.
  Future<void> close() async {
    if (_closed) return;
    _gone();
    await _sub?.cancel();
    await _ws.sink.close().catchError((_) {});
  }

  void _gone([int? code]) {
    if (_closed) return;
    _closed = true;
    for (final e in _joins.entries) {
      e.value.complete({'room': e.key, 'ok': false, 'err': 'the connection closed'});
    }
    _joins.clear();
    _events.add(HubClosed(code));
    _events.close();
  }

  void _read(Object? data) {
    if (_closed) return;
    if (data is String) {
      final j = _json(data);
      if (j != null) _readText(j);
      return;
    }
    if (data is! List<int>) return;
    final e = _readBinary(data is Uint8List ? data : Uint8List.fromList(data));
    if (e != null) _events.add(e);
  }

  void _readText(Map<String, Object?> v) {
    if (_closed) return;
    final room = v['room'];
    if (room is String) {
      if (v.containsKey('ok')) {
        _joins.remove(room)?.complete(v);
        return;
      }
      if (v['came'] case final String id) return _events.add(RoomCame(room, id));
      if (v['went'] case final String id) return _events.add(RoomWent(room, id));
    }
    if (v.containsKey('dir')) return _events.add(DirAnswer(v));
    if (v['came'] case final String id) return _events.add(Presence(id, true, null));
    if (v['went'] case final String id) {
      final at = v['at'];
      return _events.add(Presence(id, false, at is num ? at.toInt() : null));
    }
    _events.add(TextFrame(v));
  }
}

/// The first event of [stream] that [pick] answers something for; fails after [timeout], or with what [pick] threw.
Future<R> firstPicked<E, R extends Object>(Stream<E> stream, R? Function(E e) pick, Duration timeout) {
  final done = Completer<R>();
  late final StreamSubscription<E> sub;
  final timer = Timer(timeout, () {
    sub.cancel();
    if (!done.isCompleted) done.completeError(const HubException('no answer in time'));
  });
  sub = stream.listen(
    (e) {
      if (done.isCompleted) return;
      try {
        final r = pick(e);
        if (r == null) return;
        done.complete(r);
      } catch (err, st) {
        done.completeError(err, st);
      }
      timer.cancel();
      sub.cancel();
    },
    onDone: () {
      timer.cancel();
      if (!done.isCompleted) done.completeError(const HubException('the connection closed'));
    },
  );
  return done.future;
}
