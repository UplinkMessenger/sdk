// A relay in this process, for the tests that run against one (`members_test.dart`, `groups_test.dart`): it signs in
// anyone, keeps what is kept, and records every room packet. As `js/test/relay.ts` and `core/tests/common/mod.rs`.
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:test/test.dart';
import 'package:uplink_sdk/uplink_sdk.dart';

Future<void> settle() => Future.delayed(const Duration(milliseconds: 150));

Future<void> eventually(bool Function() ok) async {
  for (var i = 0; i < 300; i++) {
    if (ok()) return;
    await Future.delayed(const Duration(milliseconds: 10));
  }
  fail('not in time');
}

class Tester {
  Tester(this.keys, this.hub) {
    invitesFrom(hub).listen(invites.add);
  }

  static Future<Tester> connect(Relay r, [Keys? keys]) async {
    final k = keys ?? Keys.generate();
    return Tester(k, await Hub.connect(r.url, k, 't'));
  }

  final Keys keys;
  final Hub hub;
  final invites = <Invite>[];
  final events = <ChatEvent>[];
  late SpaceChat chat;

  Future<void> open(Space space, [MembersState? st]) async {
    chat = await SpaceChat.open(hub, space, 'x', members: st);
    chat.events.listen(events.add);
  }

  Future<void> openInvite() async {
    await eventually(() => invites.isNotEmpty);
    final i = invites.last;
    await open(i.space, i.members);
  }

  List<String> get texts => [for (final m in chat.messages) m.text];
  bool get removed => events.any((e) => e is RemovedEvent);
}

/// A relay in this process: it signs in anyone, keeps what is kept, and records every room packet.
class Relay {
  Relay._(this._server) : url = 'ws://127.0.0.1:${_server.port}/hub';

  static Future<Relay> start() async {
    final r = Relay._(await HttpServer.bind(InternetAddress.loopbackIPv4, 0));
    r._server.listen((req) async {
      final ws = await WebSocketTransformer.upgrade(req);
      r._serve(ws);
    });
    return r;
  }

  final HttpServer _server;
  final String url;
  final _conns = <WebSocket, String>{};
  final _rooms = <String, Set<WebSocket>>{};
  final _kept = <String, List<Uint8List>>{};
  final _held = <String, List<Uint8List>>{};
  final frames = <(String, Uint8List)>[];
  final joins = <Map<String, Object?>>[];

  /// Push registrations by scope, and every hint handed in: its scope, its sealed `h`, and who it would wake.
  final regs = <String, Set<String>>{};
  final hints = <(String, String, List<String>)>[];

  void _serve(WebSocket ws) {
    ws.add(jsonEncode({'hello': 'ab' * 16, 'v2': true, 'one': true, 'push': true}));
    String? id;
    ws.listen((data) {
      if (id == null) {
        id = (jsonDecode(data as String) as Map)['id'] as String;
        _conns[ws] = id!;
        ws.add(jsonEncode({'ok': true}));
        for (final p in _held.remove(id) ?? const <Uint8List>[]) {
          ws.add(p);
        }
        return;
      }
      if (data is String) {
        final j = jsonDecode(data) as Map<String, Object?>;
        final join = j['join'];
        final about = j['push'];
        if (about is String) {
          final scope = j['s'] as String? ?? '';
          switch (about) {
            case 'reg':
              (regs[scope] ??= {}).add(id!);
            case 'unreg':
              regs[scope]?.remove(id);
            case 'hint':
              hints.add((scope, j['h'] as String, [...?regs[scope]?.where((x) => x != id)]));
          }
          ws.add(jsonEncode({'push': 'ok', 'about': about, 's': j['s']}));
        } else if (join is String) {
          joins.add(j);
          (_rooms[join] ??= {}).add(ws);
          ws.add(jsonEncode({'room': join, 'ok': true, 'members': []}));
          for (final k in _kept[join] ?? const <Uint8List>[]) {
            ws.add(k);
          }
        } else if (j['leave'] is String) {
          _rooms[j['leave']]?.remove(ws);
        }
        return;
      }
      final b = Uint8List.fromList(data as List<int>);
      switch (b[0]) {
        case 0x02 || 0x03 || 0x09:
          final room = toHex(b.sublist(1, 17));
          final to = b[0] == 0x09 ? toHex(b.sublist(17, 33)) : null;
          final payload = b.sublist(b[0] == 0x09 ? 33 : 17);
          if (!(_rooms[room]?.contains(ws) ?? false)) return;
          final f = Uint8List.fromList([0x02, ...b.sublist(1, 17), ...fromHex(id!), ...payload]);
          frames.add((room, payload));
          if (b[0] == 0x03) (_kept[room] ??= []).add(f);
          for (final o in _rooms[room]!) {
            if (o != ws && (to == null || _conns[o] == to)) o.add(f);
          }
        case 0x01:
          final to = toHex(b.sublist(5, 21));
          final f = Uint8List.fromList([0x01, ...fromHex(id!), ...b.sublist(21)]);
          final there = [
            for (final e in _conns.entries)
              if (e.value == to) e.key
          ];
          if (there.isEmpty) {
            (_held[to] ??= []).add(f);
          }
          for (final o in there) {
            o.add(f);
          }
      }
    }, onDone: () {
      _conns.remove(ws);
      for (final s in _rooms.values) {
        s.remove(ws);
      }
    });
  }

  /// Hands every connection in [room] [payload] as if [from] (an id) said it there.
  void inject(String room, String from, List<int> payload) {
    final f = Uint8List.fromList([0x02, ...fromHex(room), ...fromHex(from), ...payload]);
    for (final o in _rooms[room] ?? const <WebSocket>{}) {
      o.add(f);
    }
  }

  Future<void> close() => _server.close(force: true);
}
