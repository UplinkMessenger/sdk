/// Pinned messages and comments turned off (`PROTOCOL.md`, "Pinned messages" and "Comments turned off"): what a reader
/// keeps of each signed packet, and what counts by the roster held. The chat ([SpaceChat]) says and hears them.
library;

import 'roster.dart';

/// The most messages pinned at once.
const pinsMost = 20;

/// The most signers whose pin lists are kept.
const pinSignersMost = 64;

/// The most signers whose comment switches are kept on one post.
const switchSignersMost = 20;

/// The most posts whose comment switches are kept.
const switchPostsMost = 5000;

/// A signed pin list: the whole ordered list its signer pinned.
class PinList {
  const PinList(this.by, this.ids, this.at, this.packet);
  final String by;
  final List<String> ids;
  final int at;

  /// The signed packet, to hand on.
  final String packet;
}

/// A signed switch turning comments on post [id] on or off.
class CommentSwitch {
  const CommentSwitch(this.id, this.by, this.on, this.at, this.packet);
  final String id;
  final String by;
  final bool on;
  final int at;
  final String packet;
}

/// Whether [v] is a message id as a pin list or a switch names one: 1 to 64 characters.
bool isMessageId(Object? v) => v is String && v.isNotEmpty && v.runes.length <= 64;

/// A pin list's `ids`: 0 to [pinsMost] message ids, each once; null for anything else.
List<String>? pinIdsOf(Object? v) {
  if (v is! List || v.length > pinsMost) return null;
  final out = <String>[];
  for (final x in v) {
    if (!isMessageId(x) || out.contains(x)) return null;
    out.add(x as String);
  }
  return out;
}

/// Strings by their Unicode scalar values, as Rust and Go compare them (not by UTF-16 code units).
int _byScalars(String a, String b) {
  final x = a.runes.toList(), y = b.runes.toList();
  for (var i = 0; i < x.length && i < y.length; i++) {
    final d = x[i] - y[i];
    if (d != 0) return d;
  }
  return x.length - y.length;
}

/// Whether ([at], [packet]) comes after ([bAt], [bPacket]): later, or as late and its packet's text sorts last.
bool _later(int at, String packet, int bAt, String bPacket) =>
    at > bAt || (at == bAt && _byScalars(packet, bPacket) > 0);

/// Whether [id] may pin: the owner, or someone not banned who may manage messages.
bool mayPin(Roster r, String id) => r.isOwner(id) || r.can(id, Perm.manageMessages);

/// Whether [by] may turn comments on a post by [writer] on or off: its writer (not banned), the owner, or someone above
/// the writer who may manage messages.
bool mayTurnComments(Roster r, String by, String writer) {
  if (by == writer) return !r.banned.contains(by);
  return r.isOwner(by) || (r.can(by, Perm.manageMessages) && r.outranks(by, writer));
}

/// The pin lists kept: each signer's newest.
class PinBook {
  /// By signer, the one heard longest ago first.
  final _lists = <String, PinList>{};

  /// Keeps [l] where it is the newest of its signer's. Answers whether it was kept.
  bool take(PinList l, Roster roster) {
    final had = _lists[l.by];
    if (had != null && !_later(l.at, l.packet, had.at, had.packet)) return false;
    _lists
      ..remove(l.by)
      ..[l.by] = l;
    while (_lists.length > pinSignersMost) {
      // One the roster doesn't let pin goes first; only where there is none, the one heard longest ago.
      final out = _lists.keys.firstWhere((by) => !mayPin(roster, by), orElse: () => _lists.keys.first);
      _lists.remove(out);
    }
    return true;
  }

  /// The list that counts by [roster]: the newest from a signer who may pin.
  PinList? current(Roster roster) {
    PinList? best;
    for (final l in _lists.values) {
      if (mayPin(roster, l.by) && (best == null || _later(l.at, l.packet, best.at, best.packet))) best = l;
    }
    return best;
  }
}

/// The comment switches kept: for each post and signer, the newest.
class SwitchBook {
  /// By post, the one heard longest ago first; in each, by signer, the same.
  final _posts = <String, Map<String, CommentSwitch>>{};

  /// Keeps [s] where it is the newest of its signer's on its post. Answers whether it was kept.
  bool take(CommentSwitch s) {
    final of = _posts[s.id] ?? <String, CommentSwitch>{};
    final had = of[s.by];
    if (had != null && !_later(s.at, s.packet, had.at, had.packet)) return false;
    of
      ..remove(s.by)
      ..[s.by] = s;
    while (of.length > switchSignersMost) {
      of.remove(of.keys.first);
    }
    _posts
      ..remove(s.id)
      ..[s.id] = of;
    while (_posts.length > switchPostsMost) {
      _posts.remove(_posts.keys.first);
    }
    return true;
  }

  /// The switches kept on post [id].
  List<CommentSwitch> of(String id) => [...?_posts[id]?.values];

  /// The posts with switches kept.
  List<String> get posts => [..._posts.keys];
}

/// Whether comments on a post by [writer], written at [postAt] ([nc]: sent with comments off), are open at time [at]:
/// the switch that counts with the greatest `at` no later than this one is on, or there is none. [nc] counts as its
/// writer's off switch at the post's own time, and sorts before any packet as late. In a channel with comments off
/// ([channelOff]), they are off until a switch turns them on.
bool commentsOpenAt(String writer, int postAt, bool nc, List<CommentSwitch> switches, Roster roster, int at,
    {bool channelOff = false}) {
  // A channel with comments off: an off switch before any other (no time is below 0).
  ({bool on, int at, String? packet})? best = channelOff ? (on: false, at: -1, packet: null) : null;
  if (nc && postAt <= at && mayTurnComments(roster, writer, writer)) best = (on: false, at: postAt, packet: null);
  for (final s in switches) {
    if (s.at > at || !mayTurnComments(roster, s.by, writer)) continue;
    final b = best;
    if (b == null || s.at > b.at || (s.at == b.at && (b.packet == null || _byScalars(s.packet, b.packet!) > 0))) {
      best = (on: s.on, at: s.at, packet: s.packet);
    }
  }
  return best?.on ?? true;
}
