/// Moderation (`PROTOCOL.md`, "Moderation"): who may act on whom by the roster held, and what a reader keeps of the
/// signed packets that hide a message for review (`hide`), time a member out (`tmo`), ban without signing the roster
/// (`ban`) and say where reports go (`rkeys`). The chat ([SpaceChat]) says and hears them.
library;

import 'dart:convert';
import 'dart:typed_data';

import 'chat.dart';
import 'crypto.dart';
import 'groups.dart';
import 'hub.dart';
import 'json.dart';
import 'pins.dart' show isMessageId;
import 'roster.dart';
import 'text.dart';

bool _isKey(Object? s) => s is String && isHex(s, 66) && (s.startsWith('02') || s.startsWith('03'));

/// A timeout that lasts until it is lifted: 2^53 − 1.
const timeoutForever = 9007199254740991;

/// The most signers whose hide switches are kept on one message.
const hideSignersMost = 20;

/// The most messages whose hide switches are kept.
const hideMessagesMost = 5000;

/// The most `tmo` (or `ban`) packets kept for one member and scope.
const modPacketsMost = 64;

/// The most members (and scopes) whose `tmo` or `ban` packets are kept.
const modMembersMost = 10000;

/// The most messages kept aside because their writer was timed out when they wrote them.
const timedOutAsideMost = 1000;

/// The most keys reports go to.
const reportKeysMost = 8;

/// The most reports a library sends in a minute, in one space.
const reportsPerMinute = 10;

/// The most reports a receiver keeps (one for each reporter and target).
const reportsKeptMost = 5000;

/// The most characters of a reason given with a timeout or a ban.
const reasonMost = 200;

/// The most characters of a report's note.
const noteMost = 500;

/// What a report may say is wrong.
const reportReasons = ['spam', 'abuse', 'scam', 'impersonation', 'other'];

/// The category a message hidden by a moderator is held under ([AutomodVerdict.reasons]).
const moderatorCategory = 'moderator';

// --- who may -----------------------------------------------------------------------------------------------------------

/// Whether [by] may delete a message [writer] wrote: its writer, the owner, or one above the writer who manages messages.
bool mayDeleteBy(Roster r, String by, String writer) =>
    by == writer || r.isOwner(by) || (r.can(by, Perm.manageMessages) && r.outranks(by, writer));

/// Whether [by] may hide a message [writer] wrote for review: as deleting, never one's own.
bool mayHideBy(Roster r, String by, String writer) =>
    by != writer && (r.isOwner(by) || (r.can(by, Perm.manageMessages) && r.outranks(by, writer)));

/// Whether [by] may time [to] out: the owner, or one above them who may mute others.
bool mayTimeoutBy(Roster r, String by, String to) =>
    by != to && !r.isOwner(to) && (r.isOwner(by) || (r.can(by, Perm.muteOthers) && r.outranks(by, to)));

/// Whether [by] may ban [to]: the owner, or one above them who may ban. Judged by the roster's own bans alone (not by
/// `ban` packets), so that two `ban` packets never decide each other.
bool mayBanBy(Roster r, String by, String to) {
  if (by == to || r.isOwner(to)) return false;
  if (r.isOwner(by)) return true;
  return r.hasOwner && !r.banned.contains(by) && r.roleOf(by).perms.contains(Perm.ban) && r.outranks(by, to);
}

/// Whether [by] may put [to] out of a room open to anyone with its link: one above them who may remove members.
bool mayRemoveBy(Roster r, String by, String to) => r.can(by, Perm.removeMembers) && r.outranks(by, to);

/// Whether [by] may give [to] role [role]: the owner or an admin; admin only the owner gives; nobody changes the owner's.
bool maySetRoleBy(Roster r, String by, String to, String role) {
  if (!r.canManage(by) || r.isOwner(to)) return false;
  return role == Role.admin ? r.isOwner(by) : true;
}

/// Whether [by] may say where reports go: the owner, or an admin.
bool maySetReportKeysBy(Roster r, String by) => r.canManage(by);

// --- what a reader keeps -----------------------------------------------------------------------------------------------

/// Strings by their Unicode scalar values, as Rust and Go compare them (not by UTF-16 code units).
int _byScalars(String a, String b) {
  final x = a.runes.toList(), y = b.runes.toList();
  for (var i = 0; i < x.length && i < y.length; i++) {
    final d = x[i] - y[i];
    if (d != 0) return d;
  }
  return x.length - y.length;
}

/// A signed packet kept: who signed it, when, and its text.
abstract class _Stamped {
  String get by;
  int get at;
  String get packet;
}

/// Whether [a] comes after [b]: later, or as late and its packet's text sorts last.
bool _later(_Stamped a, _Stamped b) => a.at > b.at || (a.at == b.at && _byScalars(a.packet, b.packet) > 0);

/// A signed switch hiding message [id] for review ([on]), or showing it again.
class HideSwitch implements _Stamped {
  const HideSwitch(this.id, this.by, this.on, this.at, this.packet);
  final String id;
  @override
  final String by;
  final bool on;
  @override
  final int at;
  @override
  final String packet;
}

/// A signed timeout of member [to], in [channel] (or everywhere, null), until [until] (0: lifted).
class MemberTimeout implements _Stamped {
  const MemberTimeout(this.to, this.channel, this.until, this.at, this.by, this.reason, this.packet);
  final String to;
  final String? channel;
  final int until;
  @override
  final int at;
  @override
  final String by;
  final String? reason;
  @override
  final String packet;
}

/// A signed ban of member [to] ([on]), or its lifting, by one who may ban but may not sign the roster.
class BanSwitch implements _Stamped {
  const BanSwitch(this.to, this.on, this.at, this.by, this.reason, this.packet);
  final String to;
  final bool on;
  @override
  final int at;
  @override
  final String by;
  final String? reason;
  @override
  final String packet;
}

/// A signed list of the keys reports go to.
class ReportKeys implements _Stamped {
  const ReportKeys(this.keys, this.at, this.by, this.packet);
  final List<String> keys;
  @override
  final int at;
  @override
  final String by;
  @override
  final String packet;
}

/// The hide switches kept: for each message and signer, the newest.
class HideBook {
  /// By message, the one heard longest ago first; in each, by signer, the same.
  final _messages = <String, Map<String, HideSwitch>>{};

  /// Keeps [s] where it is the newest of its signer's on its message. Answers whether it was kept.
  bool take(HideSwitch s) {
    final of = _messages[s.id] ?? <String, HideSwitch>{};
    final had = of[s.by];
    if (had != null && !_later(s, had)) return false;
    of
      ..remove(s.by)
      ..[s.by] = s;
    while (of.length > hideSignersMost) {
      of.remove(of.keys.first);
    }
    _messages
      ..remove(s.id)
      ..[s.id] = of;
    while (_messages.length > hideMessagesMost) {
      _messages.remove(_messages.keys.first);
    }
    return true;
  }

  /// The switches kept on message [id].
  List<HideSwitch> of(String id) => [...?_messages[id]?.values];

  /// The messages with switches kept.
  List<String> get ids => [..._messages.keys];

  /// The newest switch on message [id] (by [writer]) that counts by [r]; null where none does.
  HideSwitch? current(Roster r, String id, String writer) {
    HideSwitch? best;
    for (final s in of(id)) {
      if (mayHideBy(r, s.by, writer) && (best == null || _later(s, best))) best = s;
    }
    return best;
  }
}

/// Signed packets about members kept in lots, one lot for each member and scope (`tmo`: member and channel; `ban`:
/// member), the oldest heard going first: what counts at a time is the latest that counts no later than it.
class _Lots<T extends _Stamped> {
  final _lots = <String, List<T>>{};

  bool take(String key, T x) {
    final lot = _lots[key] ?? <T>[];
    if (lot.any((y) => y.packet == x.packet)) return false;
    lot.add(x);
    while (lot.length > modPacketsMost) {
      lot.removeAt(0);
    }
    _lots
      ..remove(key)
      ..[key] = lot;
    while (_lots.length > modMembersMost) {
      _lots.remove(_lots.keys.first);
    }
    return true;
  }

  List<T> of(String key) => _lots[key] ?? <T>[];

  List<T> all() => [for (final lot in _lots.values) ...lot];

  /// The latest of [key]'s lot no later than [at] for which [counts] holds.
  T? latest(String key, int at, bool Function(T x) counts) {
    T? best;
    for (final x in of(key)) {
      if (x.at <= at && counts(x) && (best == null || _later(x, best))) best = x;
    }
    return best;
  }
}

String _scopeKey(String to, String? ch) => '$to|${ch ?? ''}';

/// The timeouts kept.
class TimeoutBook {
  final _lots = _Lots<MemberTimeout>();

  bool take(MemberTimeout t) => _lots.take(_scopeKey(t.to, t.channel), t);

  /// Every timeout kept, to hand on.
  List<MemberTimeout> all() => _lots.all();

  /// Every timeout kept of member [to] in scope [ch].
  List<MemberTimeout> of(String to, String? ch) => _lots.of(_scopeKey(to, ch));

  /// The timeout of scope [ch] that holds [to] at time [at] by [r], or null.
  MemberTimeout? _in(Roster r, String to, String? ch, int at) {
    final t = _lots.latest(_scopeKey(to, ch), at, (x) => mayTimeoutBy(r, x.by, to));
    return t != null && t.until > at ? t : null;
  }

  /// The timeout that holds [to] at time [at] in channel [ch] (null: the group's own room, or a space with no channels):
  /// one of the whole group, or one of that channel. Null where neither does.
  MemberTimeout? at(Roster r, String to, String? ch, int at) {
    final all = _in(r, to, null, at);
    final one = ch == null ? null : _in(r, to, ch, at);
    if (all == null) return one;
    if (one == null) return all;
    return one.until > all.until ? one : all;
  }

  /// The newest timeout of [to] in scope [ch] (lifted or not), for stamping the next.
  MemberTimeout? newest(String to, String? ch) {
    MemberTimeout? best;
    for (final x in of(to, ch)) {
      if (best == null || _later(x, best)) best = x;
    }
    return best;
  }

  /// The members with timeouts kept.
  List<String> members() => {for (final t in all()) t.to}.toList();
}

/// The `ban` packets kept.
class BanBook {
  final _lots = _Lots<BanSwitch>();

  bool take(BanSwitch b) => _lots.take(b.to, b);

  List<BanSwitch> all() => _lots.all();

  /// Whether [to] is banned by a `ban` packet that counts by [r]: the latest that counts says so.
  BanSwitch? current(Roster r, String to) {
    final b = _lots.latest(to, timeMost, (x) => mayBanBy(r, x.by, to));
    return b != null && b.on ? b : null;
  }

  BanSwitch? newest(String to) {
    BanSwitch? best;
    for (final x in _lots.of(to)) {
      if (best == null || _later(x, best)) best = x;
    }
    return best;
  }

  /// Everyone banned by a `ban` packet that counts by [r].
  Set<String> banned(Roster r) => {
        for (final to in {for (final b in all()) b.to})
          if (current(r, to) != null) to,
      };
}

/// The report key lists kept: each signer's newest.
class ReportKeysBook {
  final _lists = <String, ReportKeys>{};

  bool take(ReportKeys l) {
    final had = _lists[l.by];
    if (had != null && !_later(l, had)) return false;
    _lists
      ..remove(l.by)
      ..[l.by] = l;
    while (_lists.length > 64) {
      _lists.remove(_lists.keys.first);
    }
    return true;
  }

  /// The newest list from one who may say where reports go.
  ReportKeys? current(Roster r) {
    ReportKeys? best;
    for (final l in _lists.values) {
      if (maySetReportKeysBy(r, l.by) && (best == null || _later(l, best))) best = l;
    }
    return best;
  }
}

// --- reading the packets -----------------------------------------------------------------------------------------------

/// A reason as written: a string, trimmed and cut to [most]; null for anything else or empty.
String? reasonOf(Object? v, [int most = reasonMost]) {
  if (v is! String) return null;
  final s = cutText(v.trim(), most);
  return s.isEmpty ? null : s;
}

/// A list of report keys: 0 to [reportKeysMost] keys (66 lowercase hex), each once; null for anything else.
List<String>? reportKeysOf(Object? v) {
  if (v is! List || v.length > reportKeysMost) return null;
  if (!v.every(_isKey) || v.toSet().length != v.length) return null;
  return [for (final k in v) k as String];
}

// --- reports -----------------------------------------------------------------------------------------------------------

/// What a report is about: one message ([message]), or one member ([member]).
class ReportTarget {
  const ReportTarget.ofMessage(String id)
      : message = id,
        member = null;
  const ReportTarget.ofMember(String id)
      : message = null,
        member = id;
  final String? message;
  final String? member;

  @override
  bool operator ==(Object other) => other is ReportTarget && other.message == message && other.member == member;

  @override
  int get hashCode => Object.hash(message, member);

  @override
  String toString() => message != null ? 'ReportTarget(message $message)' : 'ReportTarget(member $member)';
}

/// A report as its receiver reads it.
class Report {
  const Report({
    required this.from,
    required this.fromKey,
    required this.room,
    required this.channel,
    required this.target,
    required this.reason,
    required this.note,
    required this.evidence,
    required this.at,
  });

  /// The reporter's id, and key (66 hex).
  final String from;
  final String fromKey;

  /// The space's chat room, and the channel, where it was said in one.
  final String room;
  final String? channel;
  final ReportTarget target;

  /// One of [reportReasons].
  final String reason;
  final String? note;

  /// What the message said, signed by its writer ([verifyEvidence]); null where none was sent.
  final String? evidence;
  final int at;

  @override
  String toString() => 'Report($from, $target, $reason)';
}

/// What evidence shows, checked: the message's writer, its id and its words as last edited.
class Evidence {
  const Evidence(this.from, this.id, this.text);
  final String from;
  final String id;
  final String text;

  @override
  bool operator ==(Object other) => other is Evidence && other.from == from && other.id == id && other.text == text;

  @override
  int get hashCode => Object.hash(from, id, text);

  @override
  String toString() => 'Evidence($from, $id, $text)';
}

Uint8List _reportKey(Keys mine, List<int> theirs) => derive(conversationKey(mine, theirs), 'uplink report');

/// A report: the reporter's key (33 bytes), then [json] sealed to [to] (66 hex). Sent to [to]'s name on the hub.
Uint8List sealReport(Keys from, String to, Map<String, Object?> json) =>
    concatBytes([from.public, seal(_reportKey(from, fromHex(to)), utf8Bytes(jsonEncode(json)))]);

/// The evidence for a message: its signed packet, and its latest signed edit where it has one, as a JSON list of their
/// texts. Null for a message that isn't signed.
String? evidenceOf(Message m) {
  final p = m.packet, e = m.editPacket;
  if (p == null) return null;
  return jsonEncode(e != null ? [p, e] : [p]);
}

/// Checks evidence ([evidenceOf]) for a message said in [room]: its packet signed by its writer, and its edit, where
/// there is one, by the same writer of the same message. Null where it doesn't check out.
Evidence? verifyEvidence(String text, String room) {
  final Object? v;
  try {
    v = readJson(text);
  } on FormatException {
    return null;
  }
  if (v is! List || v.isEmpty || v.length > 2 || v.any((x) => x is! String)) return null;
  final msg = openSigned(v[0] as String, 'msg', room);
  final id = msg?.fields['id'];
  if (msg == null || id is! String || !isMessageId(id)) return null;
  final x = msg.fields['x'];
  var words = x is String ? x : '';
  if (v.length == 2) {
    final ed = openSigned(v[1] as String, 'edit', room);
    final ex = ed?.fields['x'];
    if (ed == null || ed.writer != msg.writer || ed.fields['id'] != id || ex is! String) return null;
    words = ex;
  }
  return Evidence(msg.writer, id, words);
}

/// The report in a packet the hub handed [me] from [from] (a [PeerPacket]); null where it isn't one.
Report? openReport(Keys me, String from, List<int> payload) {
  if (payload.length < 33 + 28) return null;
  final by = payload.sublist(0, 33);
  final byHex = toHex(by);
  if (!_isKey(byHex) || idOf(by) != from) return null;
  final Uint8List? clear;
  try {
    clear = open(_reportKey(me, by), payload.sublist(33));
  } catch (_) {
    return null;
  }
  if (clear == null) return null;
  final Object? j;
  try {
    j = readJson(utf8.decode(clear));
  } on FormatException {
    return null;
  }
  return reportOf(j, from, byHex);
}

/// A report's JSON, read: null where it isn't one.
Report? reportOf(Object? j, String from, String fromKey) {
  if (j is! Map<String, Object?> || j['t'] != 'report') return null;
  final rm = j['rm'];
  if (rm is! String || !isHex(rm, 32)) return null;
  final at = timeOf(j['at']);
  if (at == null) return null;
  final tg = j['tg'];
  final ReportTarget target;
  if (tg is Map<String, Object?> && isMessageId(tg['m']) && !tg.containsKey('u')) {
    target = ReportTarget.ofMessage(tg['m'] as String);
  } else if (tg is Map<String, Object?> && tg['u'] is String && isId(tg['u'] as String) && !tg.containsKey('m')) {
    target = ReportTarget.ofMember(tg['u'] as String);
  } else {
    return null;
  }
  final ch = j['ch'];
  if (j.containsKey('ch') && !isChannelId(ch)) return null;
  final r = j['r'];
  final ev = j['ev'];
  return Report(
    from: from,
    fromKey: fromKey,
    room: rm,
    channel: ch as String?,
    target: target,
    reason: reportReasons.contains(r) ? r as String : 'other',
    note: reasonOf(j['nt'], noteMost),
    evidence: ev is String ? ev : null,
    at: at,
  );
}

/// The key a receiver keeps one report under: its reporter and its target.
String reportDedupeKey(Report r) {
  final m = r.target.message;
  return '${r.from}|${r.room}|${m != null ? 'm:$m' : 'u:${r.target.member}'}';
}

/// Every report [hub] hands over from now on, whichever room it is about: for a backend that takes the reports of many
/// spaces. One for each reporter, room and target. As [invitesFrom].
Stream<Report> reportsFrom(Hub hub) {
  final seen = <String>{};
  return hub.events.map((e) => e is PeerPacket ? openReport(hub.keys, e.from, e.payload) : null).where((r) {
    if (r == null) return false;
    final key = reportDedupeKey(r);
    if (!seen.add(key)) return false;
    if (seen.length > reportsKeptMost) seen.remove(seen.first);
    return true;
  }).cast<Report>();
}
