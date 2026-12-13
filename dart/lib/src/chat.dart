/// A space's chat (`lib/voice/hangout.dart`, `HangoutRoom`; `core/src/chat.rs`): its room on the hub, sealed with the
/// space's key, where messages, edits, deletions, the roster and moderation are said. Each packet is JSON with its
/// kind in `t`.
///
/// Who wrote what: a message, an edit, a deletion and a kick are signed by whoever says them (`PROTOCOL.md`, and
/// [signPacket] here), so neither the relay nor another member can say one in someone's name. What an app that doesn't
/// sign yet writes is read as before: its writer is the one the hub says sent it.
///
/// History: the hub keeps the newest kept packets of a room (a message, an edit, a deletion, the roster) for whoever
/// joins later; coming in, a device also asks (`sync?`) for what it missed, and the one there with the lowest name
/// answers (`hist`), so one copy comes back, not one from each. A signed message in an answer is read by its own
/// signature; an unsigned one only as the answerer's own.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'automod.dart';
import 'automod_signed.dart';
import 'crypto.dart';
import 'embed.dart';
import 'hub.dart';
import 'json.dart';
import 'members.dart';
import 'refused.dart';
import 'roster.dart';
import 'space.dart';
import 'text.dart';

part 'chat_members.dart';

/// The most messages kept here and handed to someone catching up.
const keepMessages = 5000;

/// The most bytes in a message as said, to go in one of the hub's packets (64 KB, sealed) and one lot of a history.
const messageMost = 48000;
const _answerMost = 1000;

/// A history's entry for a signed message carries the message's own fields too, for readers that don't know signed
/// packets, where it stays under this many bytes.
const _bothMost = 24000;

/// The most approvals kept for one message, one for each moderator; the one heard first goes when another comes.
const _approvalsEach = 8;

/// Approvals handed on in lots of this many.
const _approvalsLot = 100;

/// The most signers whose rules are kept waiting; the one heard first goes when another comes.
const _rulesWaitingMost = 8;

/// The most bytes in one entry of a history: with more it fits no packet, and the hub closes whoever sends it. A signed
/// message full of quotes can grow past it, its packet being written as a string in the entry.
const _entryMost = 64000;

/// The most messages waiting for the post their thread hangs from.
const _waitingMost = 1000;

/// The most people held as here.
const presentMost = 1000;

/// How often one asker's catching up is answered: this many times in this long (a device coming back after a dropped
/// connection asks again).
const _answersMost = 3;
const _answersIn = Duration(seconds: 30);

int _now() => DateTime.now().millisecondsSinceEpoch;

int _bytesOf(Object? j) => utf8.encode(jsonEncode(j)).length;

/// What a signed packet signs: `ghost-hangout signed v1|<chat room>|<kind>|` and [fields], the packet's fields as a
/// compact JSON object with the signer's public key in `k` (and no `t` or `sg`).
Uint8List signedMessage(String room, String kind, String fields) =>
    utf8Bytes('ghost-hangout signed v1|$room|$kind|$fields');

/// A packet of [kind] (`msg`, `edit`, `del`, `kick`) signed by [keys] for the chat room [room]: the text said in the
/// room, `{"t":"<kind>","sg":"<signature>",` and then [fields] (with `k` added) without its first brace.
String signPacket(Keys keys, String room, String kind, Map<String, Object?> fields) {
  final body = jsonEncode({...fields, 'k': keys.publicHex}
    ..remove('t')
    ..remove('sg'));
  final sig = toHex(keys.sign(signedMessage(room, kind, body)));
  return '{"t":"$kind","sg":"$sig",${body.substring(1)}';
}

/// Reads a signed packet's text ([clear]) of [kind] said in [room]: its fields and the name of whoever signed it, or
/// null where it is not exactly what [signPacket] writes or its signature doesn't check out.
({Map<String, Object?> fields, String writer})? openSigned(String clear, String kind, String room) {
  final head = '{"t":"$kind","sg":"';
  final sigEnd = head.length + 128;
  // Where the text ends before the signature does, `startsWith` at an index past its end throws.
  if (clear.length < sigEnd || !clear.startsWith(head) || !clear.startsWith('",', sigEnd)) return null;
  final sig = clear.substring(head.length, sigEnd);
  if (!isHex(sig, 128)) return null;
  final body = '{${clear.substring(sigEnd + 2)}';
  final Object? fields;
  try {
    fields = readJson(body);
  } on FormatException {
    return null;
  }
  if (fields is! Map<String, Object?> || fields.containsKey('t') || fields.containsKey('sg')) return null;
  final k = fields['k'];
  if (k is! String || !isHex(k, 66)) return null;
  final key = fromHex(k);
  return verify(key, signedMessage(room, kind, body), fromHex(sig)) ? (fields: fields, writer: idOf(key)) : null;
}

/// A message in a space's chat.
class Message {
  Message({
    required this.id,
    required this.from,
    required this.name,
    required this.text,
    required this.at,
    this.edited,
    this.replyTo,
    this.thread,
    this.embeds = const [],
    Map<String, Object?>? raw,
    this.signed = false,
    this.packet,
    this.editPacket,
  }) : raw = raw ?? {};

  /// Whether its words can be edited: words only, never a poll, a sticker, a plugin's note or a voice message. Only its
  /// writer edits it.
  bool get editable => !const ['pl', 'st', 'pn'].any(raw.containsKey) && intIn(raw['vo'], 1, 1) == null;

  /// 16 hex digits, made by its writer.
  final String id;

  /// Its writer's name on the hub, as the hub said it.
  final String from;

  /// The name its writer wrote under; where the automod finds it unfit, a stand-in ([automodStandIn]).
  String name;

  /// The words.
  String text;

  /// When it was written, in milliseconds since 1970.
  final int at;

  /// When it was last edited.
  int? edited;

  /// The message it replies to.
  final String? replyTo;

  /// The thread it is in: the id of the message the thread hangs from.
  final String? thread;

  /// Its cards ([Embed]): what an app built on Uplink put in it.
  final List<Embed> embeds;

  /// Everything it said, for what this library doesn't read yet (files, stickers, polls…).
  Map<String, Object?> raw;

  /// Whether its writer signed it: [from] is then the name of the key that signed, whatever the relay said. Where false,
  /// [from] is only who the relay (or, in a history, a manager of the space) says wrote it.
  bool signed;

  /// The signed packet it came in, to hand on in a history.
  String? packet;

  /// Its latest signed edit's packet, handed on after it.
  String? editPacket;

  /// Where the automod held or blocked it ([SpaceChat.held]): why. On this install's own message, held: the others see
  /// it only once a moderator lets it through.
  AutomodVerdict? automod;

  /// The message as said in the room: who wrote it is not in it, since the hub says who sent it.
  Map<String, Object?> toJson() => {
        'id': id,
        'x': embeds.isEmpty ? text : Embed.fallback(text, embeds),
        'at': at,
        'n': name,
        if (embeds.isNotEmpty) 'w': text,
        if (embeds.isNotEmpty) 'em': [for (final e in embeds) e.toJson()],
        if (edited != null) 'ed': edited,
        if (replyTo != null) 'rp': {'id': replyTo},
        if (thread != null) 'th': thread,
      };

  /// A message from what [from] said; null where it is not one.
  static Message? fromJson(Map<String, Object?> j, String from) {
    if (depthOf(j) > messageDepthMost) return null;
    final id = j['id'], x = j['x'], at = timeOf(j['at']);
    if (id is! String || x is! String || at == null) return null;
    final embeds = Embed.listFromJson(j['em']);
    final extras = j.containsKey('a') || j.containsKey('st') || j.containsKey('pl') || embeds.isNotEmpty;
    final w = j['w'];
    final text = cutText(extras ? (w is String ? w : '') : x, wordsMost);
    if (text.isEmpty && !extras) return null;
    final th = j['th'];
    final rp = j['rp'];
    final n = j['n'];
    return Message(
      id: id,
      from: from,
      name: n is String ? cutText(n, nameMost) : '',
      text: text,
      at: at,
      edited: timeOf(j['ed']),
      replyTo: rp is Map && rp['id'] is String ? rp['id'] as String : null,
      thread: th is String && th.isNotEmpty && th.runes.length <= 64 && th != id ? th : null,
      embeds: embeds,
      raw: plainJson(j) as Map<String, Object?>,
    );
  }

  /// What a history says of it: a signed message by its packet (and its latest signed edit after it), with its own
  /// fields (the words as last edited) beside the packet where that stays small, for readers that don't know signed
  /// packets.
  /// What fits none of the hub's packets is left out.
  List<Map<String, Object?>> stored() {
    final now = toJson();
    final both = {
      ...(raw.isNotEmpty ? raw : now),
      if (edited != null) ...{
        // The words as they stand now: what a reader that knows no packets shows.
        'x': now['x'],
        // A message with files, a sticker, a poll or cards has its words in `w` ([fromJson]).
        if (const ['a', 'st', 'pl', 'em'].any(raw.containsKey) || embeds.isNotEmpty) 'w': text,
        'ed': edited,
      },
      'f': from,
    };
    final p = packet;
    if (p == null) return [if (_bytesOf(both) <= _entryMost) both];
    both
      ..remove('k')
      ..remove('t')
      ..remove('sg')
      ..['p'] = p;
    return [
      _bytesOf(both) > _bothMost ? {'f': from, 'p': p} : both,
      if (editPacket != null) {'f': from, 'p': editPacket},
    ].where((j) => _bytesOf(j) <= _entryMost).toList();
  }

  @override
  String toString() => 'Message($name: $text)';
}

/// What the automod reads of a message: its words, its poll's answers, its files' names, and of each card the title (else
/// its kind, as that is shown then), the words, the footer, the facts and the buttons' labels. What is empty is left out, one
/// to a line. An approval is of exactly this (`automod/README.md`), so every library and the app build it alike.
String automodText(Message m) {
  // The first ten of a list: a poll's answers, the files.
  Iterable<Object?> ten(Object? list) => list is List ? list.take(10) : const [];
  final poll = m.raw['pl'];
  return [
    m.text,
    for (final o in ten(poll is Map ? poll['o'] : null))
      if (o is String) trimText(o),
    for (final f in ten(m.raw['a']))
      if (f case {'n': final String n}) trimText(n),
    for (final e in m.embeds) ...[
      e.title.isEmpty ? e.kind : e.title,
      e.description,
      e.footer,
      for (final f in e.fields) f.name.isEmpty ? f.value : '${f.name} ${f.value}',
      for (final a in e.actions) a.label,
    ],
  ].where((x) => x.isNotEmpty).join('\n');
}

/// A message the automod held or blocked, and why: for a moderator to let through ([SpaceChat.approve]) or take away.
class HeldMessage {
  HeldMessage._(this.message, this._verdict);
  final Message message;
  AutomodVerdict _verdict;

  /// Why, under the rules held now.
  AutomodVerdict get verdict => _verdict;
}

/// Someone in the space's chat.
class Person {
  const Person({required this.id, required this.name, this.username});
  final String id;
  final String name;
  final String? username;
}

/// What happens in a space's chat.
sealed class ChatEvent {
  const ChatEvent();
}

/// A message, new or caught up on.
final class MessageEvent extends ChatEvent {
  const MessageEvent(this.message);
  final Message message;
}

/// A message was edited.
final class EditedEvent extends ChatEvent {
  const EditedEvent(this.id, this.from, this.text);
  final String id;

  /// Its writer. Whoever keeps messages of their own changes theirs only where the writer is the same: an id says
  /// nothing of who it belongs to.
  final String from;
  final String text;
}

/// A message was taken away.
final class DeletedEvent extends ChatEvent {
  const DeletedEvent(this.id, this.from);
  final String id;

  /// Its writer, as [EditedEvent.from].
  final String from;
}

/// Someone said who they are.
final class HelloEvent extends ChatEvent {
  const HelloEvent(this.person);
  final Person person;
}

/// Someone left.
final class LeftEvent extends ChatEvent {
  const LeftEvent(this.id);
  final String id;
}

/// Someone started or stopped typing.
final class TypingEvent extends ChatEvent {
  const TypingEvent(this.id, this.on);
  final String id;
  final bool on;
}

/// A newer roster was taken.
final class RosterEvent extends ChatEvent {
  const RosterEvent(this.roster);
  final Roster roster;
}

/// The automod held or blocked a message ([SpaceChat.held]); a moderator may let it through.
final class HeldEvent extends ChatEvent {
  const HeldEvent(this.message, this.verdict);
  final Message message;
  final AutomodVerdict verdict;
}

/// A held message was let through: a [MessageEvent] follows. [by] is the moderator who let it through, the signer of
/// rules that let it through, or its writer, who edited it into one that is fine. For one's own, held as it went, the
/// mark is gone ([Message.automod]) and nothing follows: it was shown here all along.
final class ReleasedEvent extends ChatEvent {
  const ReleasedEvent(this.id, this.by);
  final String id;
  final String by;
}

/// The space's automod rules changed.
final class AutomodEvent extends ChatEvent {
  const AutomodEvent(this.rules);
  final AutomodRules rules;
}

/// This install was put out of the space.
final class RemovedEvent extends ChatEvent {
  const RemovedEvent({required this.banned});
  final bool banned;
}

/// The relay connection closed.
final class ChatClosed extends ChatEvent {
  const ChatClosed([this.code]);

  /// As [HubClosed.code] said it.
  final int? code;
}

/// What the automod would block, not sent: `blocked by the automod: <category>`.
class AutomodBlocked implements Exception {
  const AutomodBlocked(this.verdict);
  final AutomodVerdict verdict;

  /// What the worst found is: `slur`, `hate`…
  String get category => verdict.reasons.first.category;
  @override
  String toString() => 'blocked by the automod: $category';
}

int _order(Message a, Message b) {
  final d = a.at - b.at;
  return d != 0 ? d : a.id.compareTo(b.id);
}

/// A space's chat, open: joined on the hub, hearing and saying.
class SpaceChat {
  SpaceChat._(this.hub, this.space, this._name)
      : room = space.chatRoom,
        _roster = space.owner.isEmpty
            ? Roster.first('', space.kind)
            : Roster.firstIn(space.owner, space.kind, space.chatRoom) {
    // Listen before joining: the room's kept packets come right after the join's answer.
    _sub = hub.events.listen(_hubSaid);
  }

  final Hub hub;
  final Space space;
  final String room;
  String _name;
  Roster _roster;

  /// Oldest first, by when written and then id.
  final _messages = <Message>[];
  final _byId = <String, Message>{};
  final _present = <String, Person>{};

  /// Messages in a thread whose post isn't held yet, by that post's id.
  final _waiting = <String, List<Message>>{};
  var _waitingCount = 0;

  /// When each asker's catching up was last answered, by [_clock].
  final _answered = <String, List<Duration>>{};
  final _clock = Stopwatch()..start();

  /// The space's automod rules as signed; null: none yet, so the default's.
  SpaceAutomod? _automod;

  /// The rules let go when a roster no longer let their signer set them: what an admin sets next goes on from them.
  SpaceAutomod? _automodGone;

  final _refused = Refused();

  /// Rules heard that are signed rightly by someone the roster held doesn't let set them yet, by signer, each signer's
  /// newest (the one heard last at the back): taken when a newer roster lets their signer set them, since an admin's
  /// rules can come before the roster that names them admin. One per signer, so rules a member signs for themselves
  /// can't push out an admin's.
  final _rulesWaiting = <String, SpaceAutomod>{};

  /// Messages the automod held or blocked, by id, until a moderator lets them through or takes them away.
  final _held = <String, HeldMessage>{};

  /// Approvals heard, by message id and then by signer, each signer's newest edit: a message may come after its
  /// approval, and newcomers are handed them. One per signer, so one who may not let a message through can't push out
  /// the approval of one who may.
  final _approvals = <String, Map<String, AutomodApproval>>{};
  final _events = StreamController<ChatEvent>.broadcast(sync: true);
  late final StreamSubscription<HubEvent> _sub;

  /// A members-only space's list and keys (`chat_members.dart`); null in any other space.
  _MembersChat? _mo;

  /// Joins [space]'s chat on [hub], as [name], and asks for what was missed.
  ///
  /// [roster] is one held from before (kept from a [RosterEvent], say), believed where it is signed for the space's
  /// owner: the hub keeps only a room's newest packets, so a roster said long ago may no longer be among them.
  ///
  /// [members] is what was kept of a members-only space ([SpaceChatMembers.membersState], or an [Invite]'s).
  static Future<SpaceChat> open(Hub hub, Space space, String name, {Roster? roster, MembersState? members}) async {
    final chat = SpaceChat._(hub, space, name);
    if (roster != null && roster.replaces(chat._roster) && roster.trustedIn(space.owner, chat.room)) {
      chat._roster = roster.clone();
    }
    if (space.membersOnly) {
      final st = members != null && members.room == chat.room && members.owner == space.owner
          ? members
          : MembersState(space.owner, chat.room);
      chat._mo = _MembersChat(st);
    }
    try {
      final mo = space.membersJoin;
      if (mo != null) {
        final a = await hub.joinWith(chat.room, space.chatToken, {'mo': mo});
        chat._mo!.relayChecks = a['mo'] == true;
      } else {
        await hub.join(chat.room, space.chatToken);
      }
    } catch (_) {
      await chat._sub.cancel();
      rethrow;
    }
    chat._greet(null, ask: true);
    chat._askSync();
    chat._askMembers();
    return chat;
  }

  /// Everything that happens from now on.
  Stream<ChatEvent> get events => _events.stream;

  /// The first thing that happens from now on that [pick] answers something for (not null).
  Future<R> next<R extends Object>(R? Function(ChatEvent e) pick, {Duration timeout = const Duration(seconds: 10)}) =>
      firstPicked(events, pick, timeout);

  /// The messages held, oldest first.
  List<Message> get messages => List.unmodifiable(_messages);

  /// Who has said they are here.
  List<Person> get people => List.unmodifiable(_present.values);

  /// The roster believed now.
  Roster get roster => _roster.clone();

  // --- the automod (automod/README.md) ----------------------------------------------------------------------------

  /// The space's automod rules: as its owner or an admin set them, else the default (on, standard).
  AutomodRules get automod => _automod?.rules ?? AutomodRules.defaults;

  /// The messages the automod held or blocked, oldest first, with why: for a moderator to let through or take away.
  List<HeldMessage> get held =>
      List.unmodifiable(_held.values.toList()..sort((a, b) => _order(a.message, b.message)));

  /// Whether this install may review what the automod holds: the owner, and whoever may manage messages.
  bool get mayReview => _exempt(_me);

  /// Sets the space's automod rules for everyone in it, signed. Only the owner and admins can.
  void setAutomod(AutomodRules rules) {
    if (!_roster.canManage(_me)) throw const NotAllowed('only the owner and admins set the automod');
    final next = SpaceAutomod.next(
      room,
      rules,
      _automod ?? _automodGone,
      owner: _roster.isOwner(_me),
      keys: hub.keys,
      now: DateTime.now().millisecondsSinceEpoch,
    );
    if (next == null) {
      throw const NotAllowed("the automod rules' version is at its ceiling; only the owner can set them");
    }
    _say({'t': 'automod', 'a': next.toJson()}, keep: true);
    _takeAutomod(next);
  }

  /// Lets a held or blocked message through, for everyone: the owner, or one who manages messages above its writer.
  void approve(String id) {
    final h = _held[id];
    if (h == null) throw ArgumentError('no such held message');
    final a = AutomodApproval.sign(room, id, h.message.edited ?? 0, automodText(h.message), hub.keys);
    if (!a.countsFor(h.message.from, _roster)) throw const NotAllowed("you can't let their messages through");
    _say({'t': 'amok', 'a': a.toJson()}, keep: true);
    _takeApproval(a);
  }

  /// Whose messages the automod doesn't look at: the owner's, and those of whoever may manage messages.
  bool _exempt(String id) => _roster.isOwner(id) || _roster.can(id, Perm.manageMessages);

  /// [name] as others are shown it: a stand-in where the automod finds it unfit.
  String _shownName(String id, String name) =>
      id == _me || _exempt(id) || automodCheckName(name, automod).ok ? name : automodStandIn(id);

  /// Shows [msg], or holds it for review where the automod says so.
  void _consider(Message msg) {
    msg.name = _shownName(msg.from, msg.name);
    final verdict = _verdict(msg);
    if (verdict != null) {
      _hold(msg, verdict);
    } else {
      _show(msg);
    }
  }

  void _hold(Message msg, AutomodVerdict verdict) {
    msg.automod = verdict;
    _held[msg.id] = HeldMessage._(msg, verdict);
    // The newest kept, as many as the chat keeps.
    while (_held.length > keepMessages) {
      _held.remove(_held.keys.first);
    }
    _emit(HeldEvent(msg, verdict));
  }

  /// Puts [m] in the timeline, and the comments that were waiting for it, each looked at in turn.
  void _show(Message m) {
    if (!_add(m)) return;
    _emit(MessageEvent(m));
    if (m.thread != null) return;
    final lot = _waiting.remove(m.id) ?? const <Message>[];
    _waitingCount -= lot.length;
    for (final c in lot) {
      // Another's may have come under its id while it waited.
      if (_byId.containsKey(c.id) || _held.containsKey(c.id)) continue;
      if (_roster.can(c.from, Perm.comment)) _consider(c);
    }
  }

  /// Why [msg] is held or blocked; null where it is shown (its writer's own, a moderator's, let through, or fine).
  AutomodVerdict? _verdict(Message msg) {
    if (msg.from == _me || _exempt(msg.from)) return null;
    if (_letThrough(msg)) return null;
    final v = automodCheck(automodText(msg), automod);
    return v.action == AutomodAction.allow ? null : v;
  }

  void _release(String id, String by) {
    final h = _held.remove(id);
    if (h == null) return;
    h.message.automod = null;
    _emit(ReleasedEvent(id, by));
    _show(h.message);
  }

  /// Whether a moderator let [msg] through as it stands, words and all: an approval of it, by one who may
  /// let its writer's messages through under the roster held now.
  bool _letThrough(Message msg) {
    final each = _approvals[msg.id];
    if (each == null) return false;
    final edited = msg.edited ?? 0, text = automodText(msg);
    return each.values.any((a) => a.covers(edited, text) && a.countsFor(msg.from, _roster));
  }

  void _takeApproval(AutomodApproval a) {
    // Of a message known here, from one who may not let its writer's messages through: passed over.
    final known = _byId[a.id] ?? _held[a.id]?.message;
    if (known != null && !a.countsFor(known.from, _roster)) return;
    // Nor one of other words under the same id and time.
    if (known != null && a.edited == (known.edited ?? 0) && !a.covers(a.edited, automodText(known))) return;
    final each = _approvals.putIfAbsent(a.id, () => {});
    final had = each[a.by];
    if (had != null && (had.edited > a.edited || (had.edited == a.edited && had.words == a.words))) return;
    // A signer's newer one takes the place of theirs, at the back.
    each
      ..remove(a.by)
      ..[a.by] = a;
    while (each.length > _approvalsEach) {
      each.remove(each.keys.first);
    }
    while (_approvals.length > keepMessages) {
      _approvals.remove(_approvals.keys.first);
    }
    final h = _held[a.id];
    if (h != null && _verdict(h.message) == null) _release(a.id, a.by);
    // This install's own, held as it went and now let through: no longer marked.
    final own = _byId[a.id];
    if (own != null && own.from == _me && own.automod != null && _letThrough(own)) {
      own.automod = null;
      // Told so: it was shown here all along, so no MessageEvent follows.
      _emit(ReleasedEvent(a.id, a.by));
    }
  }

  /// What is held, looked at again (new rules, or a new roster that may make its writer, or whoever let it through, a
  /// moderator): what is now fine is shown, the rest keeps why under what is held now.
  void _lookAgain(String by) {
    for (final MapEntry(key: id, value: h) in _held.entries.toList()) {
      final v = _verdict(h.message);
      if (v == null) {
        _release(id, by);
      } else {
        h._verdict = v;
        h.message.automod = v;
      }
    }
  }

  void _takeAutomod(SpaceAutomod a) {
    _automod = a;
    _automodGone = null;
    _rulesWaiting.removeWhere((_, w) => !w.newerThan(a));
    _emit(AutomodEvent(a.rules));
    // What the new rules let through is shown now.
    _lookAgain(a.by);
  }

  String get _me => hub.id;

  void _emit(ChatEvent e) {
    if (!_events.isClosed) _events.add(e);
  }

  void _hubSaid(HubEvent e) {
    switch (e) {
      case RoomPacket(room: final r, :final from, :final payload) when r == room:
        _heard(from, payload);
      case RoomWent(room: final r, :final id) when r == room:
        _present.remove(id);
        _emit(LeftEvent(id));
      // A newcomer is told who is here: once, to them alone.
      case RoomCame(room: final r, :final id) when r == room:
        _greet(id);
      // The hub put this install out of a members-only room: it is no longer on the list.
      case TextFrame(:final json) when _mo != null && json['room'] == room && json['out'] == 'members':
        _removedFromList();
      case HubClosed(:final code):
        _emit(ChatClosed(code));
        _sub.cancel();
        _events.close();
      default:
    }
  }

  bool _add(Message m) {
    if (_byId.containsKey(m.id)) return false;
    _byId[m.id] = m;
    // Mostly at the end: find the place from the back.
    var i = _messages.length;
    while (i > 0 && _order(_messages[i - 1], m) > 0) {
      i--;
    }
    _messages.insert(i, m);
    while (_messages.length > keepMessages) {
      _byId.remove(_messages.removeAt(0).id);
    }
    return true;
  }

  /// Takes [m], heard or handed on, where the roster lets its writer write it and its thread's post is held (kept for
  /// later where the post isn't shown yet): shown, or held for review.
  void _take(Message m) {
    if (_byId.containsKey(m.id) || _held.containsKey(m.id) || m.at > _now() + aheadMostMs) return;
    final thread = m.thread;
    if (thread == null) {
      if (_roster.can(m.from, Perm.chat)) _consider(m);
      return;
    }
    final post = _byId[thread];
    // A thread hangs from a post, not from a comment.
    if ((post ?? _held[thread]?.message)?.thread != null) return;
    if (post != null) {
      if (_roster.can(m.from, Perm.comment)) _consider(m);
      return;
    }
    // Its post isn't here yet, or the automod holds it: the comment waits for it. Where they are full, nothing is kept
    // of it, its post's id either.
    if (_waitingCount < _waitingMost) {
      final lot = _waiting[thread] ??= [];
      if (lot.every((w) => w.id != m.id)) {
        lot.add(m);
        _waitingCount++;
      }
    }
  }

  void _say(Map<String, Object?> what, {bool keep = false, String? to}) =>
      _sayText(jsonEncode(what), keep: keep, to: to, about: _memberKinds.contains(what['t']));

  /// Signs [fields] as a packet of [kind] and says it. Answers the packet's text, to hand on in a history.
  String _saySigned(String kind, Map<String, Object?> fields, {bool keep = false}) {
    final packet = signPacket(hub.keys, room, kind, fields);
    _sayText(packet, keep: keep);
    return packet;
  }

  /// Says [text] sealed for the room: in a members-only space under the newest epoch's key, or, where [about] (the
  /// list, its pages and keys), the seed's.
  void _sayText(String text, {bool keep = false, String? to, bool about = false}) {
    final mo = _mo;
    final sealed = mo != null ? _sealMembers(mo, utf8Bytes(text), about) : seal(space.key, utf8Bytes(text));
    if (to != null && !keep) {
      hub.sendRoomTo(room, to, sealed);
    } else {
      hub.sendRoom(room, sealed, keep: keep);
    }
  }

  void _greet(String? to, {bool ask = false}) {
    try {
      _say({'t': 'hi', 'n': _name, 'a': false, if (ask) 'q': true}, to: to);
    } on HubException {
      // closed: nothing to greet
    } on NotAllowed {
      // a members-only space whose key hasn't come: greeted once it does
    }
  }

  void _askSync() {
    try {
      _say({
        't': 'sync?',
        'since': _messages.isEmpty ? 0 : _messages.last.at,
        'v': _roster.version,
        'e': _roster.epoch,
        'av': 0,
        'pv': 0,
        'amv': _automod?.version ?? 0,
        'ame': _automod?.epoch ?? 0,
      });
    } on HubException {
      // closed
    } on NotAllowed {
      // a members-only space whose key hasn't come: asked once it does
    }
  }

  /// Writes [text] in the chat. Answers the message as sent.
  ///
  /// [embeds] are cards under the words ([Embed]); with them [text] may be empty. A card a reader would leave off is
  /// refused, as is a message too big for one of the hub's packets.
  Future<Message> send(String text, {String? replyTo, String? thread, List<Embed> embeds = const []}) async {
    final t = cutText(text, wordsMost);
    if (t.isEmpty && embeds.isEmpty) throw ArgumentError('nothing to send');
    if (embeds.length > Embed.most) throw ArgumentError('a message has ${Embed.most} embeds at most');
    for (final e in embeds) {
      e.check();
      // In a message, its card is in a list in an object.
      if (depthOf(e.toJson()) + 2 > messageDepthMost) {
        throw ArgumentError('too deep: a message nests $messageDepthMost objects and lists at most');
      }
    }
    // As every reader will read them: trimmed and cut.
    final read = [for (final e in embeds) Embed.fromJson(readJson(jsonEncode(e.toJson())))].whereType<Embed>().toList();
    if (thread != null && _byId[thread]?.thread != null) {
      throw ArgumentError('a thread hangs from a post, not from a comment');
    }
    if (!_roster.can(_me, Perm.toWrite(inThread: thread != null))) {
      throw NotAllowed(_roster.can(_me, Perm.comment) ? "this space's roles let you comment, not post" : "this space's roles don't let you write");
    }
    // What the automod would block isn't sent at all; what it would hold goes, and waits for a moderator.
    final draft = Message(id: '', from: _me, name: _name, text: t, at: 0, embeds: read);
    final verdict = _exempt(_me) ? null : automodCheck(automodText(draft), automod);
    if (verdict != null && verdict.action == AutomodAction.block) throw AutomodBlocked(verdict);
    final m = Message(
      id: toHex(randomBytes(8)),
      from: _me,
      name: cutText(_name, nameMost),
      text: t,
      at: _now(),
      replyTo: replyTo,
      thread: thread,
      embeds: read,
      signed: true,
    );
    if (verdict != null && verdict.action == AutomodAction.hold) m.automod = verdict;
    final fields = m.toJson();
    if (_bytesOf(fields) > messageMost) throw ArgumentError('too big: a message is $messageMost bytes at most');
    m
      ..packet = _saySigned('msg', fields, keep: true)
      ..raw = {...fields, 'k': hub.keys.publicHex};
    _take(m);
    return m;
  }

  /// Edits one of this install's own messages.
  void edit(String id, String text) {
    final m = _byId[id];
    if (m == null) throw ArgumentError('no such message');
    if (m.from != _me) throw const NotAllowed('only its writer edits a message');
    if (!m.editable) throw const NotAllowed("only a message's words can be edited");
    final words = cutText(text, wordsMost);
    // As a message is sent: what the automod would block isn't, what it would hold is marked held.
    final draft = Message(id: id, from: _me, name: _name, text: words, at: m.at, embeds: m.embeds);
    final verdict = _exempt(_me) ? null : automodCheck(automodText(draft), automod);
    if (verdict != null && verdict.action == AutomodAction.block) throw AutomodBlocked(verdict);
    // Later than the last edit, or no reader would take it.
    final now = _now(), after = (m.edited ?? -1) + 1;
    final at = now > after ? now : after;
    final packet = _saySigned('edit', {'id': id, 'x': words, 'ed': at}, keep: true);
    m
      ..text = words
      ..edited = at
      ..editPacket = packet
      ..automod = verdict != null && verdict.action == AutomodAction.hold ? verdict : null;
  }

  /// Takes a message away: one's own, or anyone's below one with the right to manage messages.
  void delete(String id) {
    final m = _byId[id] ?? _held[id]?.message;
    final r = _roster;
    if (m != null &&
        !(m.from == _me || r.isOwner(_me) || (r.can(_me, Perm.manageMessages) && r.outranks(_me, m.from)))) {
      throw const NotAllowed("you can't delete that message");
    }
    _saySigned('del', {'id': id}, keep: true);
    _drop(id);
  }

  /// Says this install is typing, or stopped.
  void typing(bool on) => _say({'t': 'typing', 'on': on});

  /// Signs and says a new roster, made by [change] from the one held. Only the owner and admins can; the owner's always
  /// replaces whatever an admin signed before it (it starts a new epoch: [Roster.nextBy]).
  Roster updateRoster(void Function(Roster r) change) {
    if (!_roster.canManage(_me)) throw const NotAllowed('only the owner and admins change the roles');
    final n = _roster.nextBy(_me);
    final epoch = n.epoch, version = n.version;
    change(n);
    n
      ..epoch = epoch
      ..version = version;
    final signed = n.signedBy(hub.keys);
    if (!signed.trustedIn(space.owner, room) || !signed.replaces(_roster)) throw const NotAllowed('that roster would not be believed');
    _say({'t': 'roster', 'r': signed.toJson()}, keep: true);
    _takeRoster(signed);
    return signed;
  }

  /// Bans [id] for good and puts them out now. An admin is one no longer, also once the ban is lifted.
  void ban(String id) {
    if (!_roster.can(_me, Perm.ban) || !_roster.outranks(_me, id)) throw const NotAllowed("you can't ban them");
    updateRoster((r) {
      r.banned.add(id);
      r.dropAdmin(id);
    });
    _saySigned('kick', {'to': id});
    // In a members-only space a ban takes their keys away too, where this install may change the list.
    final mo = _mo;
    if (mo != null && (mo.st.members?.containsKey(id) ?? false) && mo.st.mayManage(_me)) removeMember(id);
  }

  /// Lets [id] back in, as an admin only where the owner lifts a ban that left them one.
  void unban(String id) => updateRoster((r) {
        r.banned.remove(id);
        if (!r.isOwner(_me)) r.dropAdmin(id);
      });

  /// Mutes [id] in the space's calls, for everyone (`on: false` lifts it). Written in the roster, so only the owner
  /// and admins can.
  void mute(String id, {bool on = true}) {
    if (!_roster.can(_me, Perm.muteOthers) || !_roster.outranks(_me, id)) throw const NotAllowed("you can't mute them");
    updateRoster((r) => on ? r.muted.add(id) : r.muted.remove(id));
  }

  /// The name this install writes under.
  String get name => _name;

  /// Writes under [name] from now on, and tells everyone here.
  void rename(String name) {
    _name = cutText(name, nameMost);
    _greet(null);
  }

  /// Says the roster held again, kept, so the hub keeps it among the room's newest packets for whoever joins later.
  /// The hub keeps only so many (300 by default); in a busy space a keeper says it again now and then. It is the same
  /// signed roster, so nobody holding it changes anything. Does nothing where no one has signed one yet.
  void announceRoster() {
    if (_roster.sig == null) return;
    _say({'t': 'roster', 'r': _roster.toJson()}, keep: true);
  }

  /// Gives [id] a role (`moderator`, `member`, or one of the space's own). Admin is [grantAdmin].
  void setRole(String id, String role) {
    if (role == Role.admin) return grantAdmin(id);
    updateRoster((r) {
      r.assigned[id] = role;
      r.adminGrants.remove(id);
    });
  }

  /// Names [id] an admin: only the owner can.
  void grantAdmin(String id) {
    if (!_roster.isOwner(hub.keys.id)) throw const NotAllowed('only the owner names admins');
    updateRoster((r) => r.grantAdmin(hub.keys, id));
  }

  /// Puts [id] out now; they can come back.
  void remove(String id) {
    if (!_roster.can(_me, Perm.removeMembers) || !_roster.outranks(_me, id)) {
      throw const NotAllowed("you can't remove them");
    }
    _saySigned('kick', {'to': id});
  }

  /// Leaves the chat's room.
  Future<void> close() async {
    await _sub.cancel();
    if (!hub.closed) hub.leave(room);
    if (!_events.isClosed) await _events.close();
  }

  void _drop(String id) {
    final held = _held.remove(id);
    if (held != null) {
      _emit(DeletedEvent(id, held.message.from));
      return;
    }
    final m = _byId.remove(id);
    if (m == null) return;
    _messages.remove(m);
    _emit(DeletedEvent(id, m.from));
  }

  void _takeRoster(Roster r) {
    _roster = r;
    _emit(RosterEvent(r.clone()));
    // Deletions heard before it from who it lets delete, before anything held is let through.
    _refused.judge((by, id, signed) {
      final m = _byId[id] ?? _held[id]?.message;
      if (m == null) return true;
      if (!_above(r, by, m.from) || !_mayDelete(r, by, signed, m)) return false;
      _drop(id);
      return true;
    });
    // Rules whose signer this roster no longer lets set them are let go, as a newcomer wouldn't take them.
    final held = _automod, gone = held != null && !r.canManage(held.by);
    if (gone) {
      _automodGone = held;
      _automod = null;
    }
    // The newest of the rules waiting that this roster lets their signer set (each signature checked as it came).
    SpaceAutomod? best;
    for (final w in [..._rulesWaiting.values, _automodGone]) {
      if (w != null && r.canManage(w.by) && w.newerThan(best)) best = w;
    }
    if (best != null && best.newerThan(_automod)) {
      _takeAutomod(best);
      return;
    }
    if (gone) _emit(AutomodEvent(automod));
    if (_held.isNotEmpty) _lookAgain(r.by ?? '');
  }

  /// Whether this install answers [asker]'s catching up: the lowest name of those here besides them.
  bool _answers(String asker) {
    String? lowest;
    for (final id in _present.keys) {
      if (id != asker && (lowest == null || id.compareTo(lowest) < 0)) lowest = id;
    }
    return lowest == null || _me.compareTo(lowest) <= 0;
  }

  /// Whether [asker]'s catching up may be answered now: [_answersMost] times in [_answersIn].
  bool _mayAnswer(String asker) {
    final now = _clock.elapsed;
    if (!_answered.containsKey(asker) && _answered.length >= presentMost) {
      _answered.removeWhere((_, times) => times.every((t) => now - t >= _answersIn));
      if (_answered.length >= presentMost) return false;
    }
    final times = (_answered[asker] ??= [])..removeWhere((t) => now - t >= _answersIn);
    if (times.length >= _answersMost) return false;
    times.add(now);
    return true;
  }

  void _heard(String from, Uint8List payload) {
    final mo = _mo;
    var epoch = -1;
    final Uint8List? bytes;
    if (mo != null) {
      (epoch, bytes) = _openMembers(mo, from, payload);
    } else {
      bytes = _openSealed(space.key, payload);
    }
    if (bytes == null) return;
    // Dart's UTF-8 reader takes a byte order mark off without a word; it is not JSON.
    if (bytes.length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF) return;
    final String clear;
    final Object? m;
    try {
      clear = utf8.decode(bytes);
      m = readJson(clear);
    } on FormatException {
      return;
    }
    if (m is! Map<String, Object?>) return;
    if (m['to'] is String && m['to'] != _me) return;
    if (mo != null) {
      // Under the seed's key, only what is about the list; under an epoch's, nothing about it, and nothing from anyone
      // off it.
      final about = _memberKinds.contains(m['t']);
      if (epoch == 0) {
        if (about) {
          try {
            _readMembers(mo, m, from);
          } catch (_) {
            // one that can't be read is passed over
          }
        }
        return;
      }
      if (about || mo.st.admits(from) == false) return;
    }
    if (_roster.banned.contains(from)) return;
    try {
      _readPacket(m, clear, from);
    } catch (_) {
      // Anyone with the link writes these: one that can't be read is passed over, never the end of the program.
    }
  }

  /// Reads one packet ([packet], whose text is [clear]) that [sender] sent: where it is signed, its writer is who signed
  /// it and its fields are the signed ones; where not, its writer is [sender] (or, in a history, who it names).
  void _readPacket(Map<String, Object?> packet, String clear, String sender) {
    final t = packet['t'];
    final kind = t is String ? t : '';
    final signed = packet.containsKey('sg');
    var m = packet;
    var writer = sender;
    if (signed) {
      final s = openSigned(clear, kind, room);
      if (s == null) return;
      (fields: m, :writer) = s;
    }
    final me = _me;
    final roster = _roster;
    // Banned, whoever hands on what they signed.
    if (signed && roster.banned.contains(writer)) return;
    switch (kind) {
      case 'typing':
        if (writer != me) _emit(TypingEvent(writer, m['on'] == true));
      case 'hi':
        if (writer == me) break;
        if (_present.length >= presentMost && !_present.containsKey(writer)) break;
        final n = m['n'], u = m['u'];
        final p = Person(
          id: writer,
          name: _shownName(writer, n is String ? cutText(n, nameMost) : ''),
          username: u is String ? cutText(u, nameMost) : null,
        );
        _present[writer] = p;
        _emit(HelloEvent(p));
        if (m['q'] == true) _greet(writer);
      case 'msg':
        final msg = Message.fromJson(m, writer);
        if (msg == null) break;
        if (signed) {
          msg
            ..signed = true
            ..packet = clear;
        }
        _take(msg);
      case 'hist':
        final list = m['m'];
        for (final j in list is List ? list : const []) {
          if (j is! Map<String, Object?>) continue;
          final p = j['p'];
          if (p is String) {
            // Signed: read as it would be said live, by its own signature.
            final Object? inner;
            try {
              inner = readJson(p);
            } on FormatException {
              continue;
            }
            if (inner is Map<String, Object?> &&
                inner.containsKey('sg') &&
                (inner['t'] == 'msg' || inner['t'] == 'edit')) {
              _readPacket(inner, p, sender);
            }
            continue;
          }
          // Unsigned: only the answerer's own, as if they said it now. Whoever else it names (the owner) would be theirs
          // to make up, an admin's too.
          if (j['f'] != sender) continue;
          final msg = Message.fromJson(j, sender);
          if (msg != null) _take(msg);
        }
      case 'edit':
        final id = m['id'], x = m['x'], at = timeOf(m['ed']);
        if (id is! String || x is! String || at == null || at > _now() + aheadMostMs) break;
        final held = _held[id];
        final msg = held?.message ?? _byId[id];
        // Only a later edit by its writer, of words, and only a signed one of a signed message.
        if (msg == null || msg.from != writer || !msg.editable || (msg.signed && !signed) || at <= (msg.edited ?? 0)) break;
        msg
          ..text = cutText(x, wordsMost)
          ..edited = at
          ..editPacket = signed ? clear : null;
        final v = _verdict(msg);
        if (held != null) {
          // Held, and changed: let through where it is fine now.
          if (v == null) {
            _release(id, writer);
          } else {
            held._verdict = v;
            msg.automod = v;
          }
        } else if (v != null) {
          // Changed into what the automod holds: taken out of sight until a moderator lets it through.
          _drop(id);
          _hold(msg, v);
        } else {
          _emit(EditedEvent(id, msg.from, msg.text));
        }
      case 'del':
        final id = m['id'];
        if (id is! String) break;
        final msg = _byId[id] ?? _held[id]?.message;
        if (msg == null) break;
        if (_mayDelete(roster, writer, signed, msg)) {
          _drop(id);
        } else if (writer != msg.from && !_above(roster, writer, msg.from)) {
          // Perhaps a moderator's, heard before the roster that says so.
          _refused.add(sender, writer, id, signed);
        }
      case 'roster':
        final r = Roster.fromJson(m['r']);
        if (r != null && r.replaces(roster) && r.trustedIn(space.owner, room)) _takeRoster(r);
      case 'kick':
        // Only from whoever signed it, as the hub says: nobody hands a kick on, so one that comes from anyone else is an
        // old one said again.
        if (m['to'] == me && writer == sender && roster.can(writer, Perm.removeMembers) && roster.outranks(writer, me)) {
          _emit(RemovedEvent(banned: roster.banned.contains(me)));
          close();
        }
      case 'sync?':
        if (writer != me && _mayAnswer(writer)) _answerSync(writer, m, roster);
      case 'automod':
        final a = SpaceAutomod.fromJson(m['a']);
        // Two admins writing the same version at once: the one whose signature sorts last, on every device alike.
        if (a == null || !a.newerThan(_automod) || !a.signedIn(room, roster)) break;
        if (roster.canManage(a.by)) {
          _takeAutomod(a);
        } else if (a.newerThan(_rulesWaiting[a.by])) {
          // Signed rightly, by one the roster held doesn't let set them yet: kept until a newer roster does.
          _rulesWaiting
            ..remove(a.by)
            ..[a.by] = a;
          while (_rulesWaiting.length > _rulesWaitingMost) {
            _rulesWaiting.remove(_rulesWaiting.keys.first);
          }
        }
      case 'amok':
        final a = AutomodApproval.fromJson(m['a']);
        if (a != null && a.by == writer && a.signedIn(room)) _takeApproval(a);
      case 'amoks':
        // Approvals handed on with a history: each signed by its moderator, whoever passes it.
        final list = m['a'];
        for (final j in list is List ? list.take(_answerMost) : const []) {
          final a = AutomodApproval.fromJson(j);
          if (a != null && a.signedIn(room)) _takeApproval(a);
        }
    }
  }

  void _answerSync(String from, Map<String, Object?> m, Roster roster) {
    if (_answers(from)) {
      final since = timeOf(m['since']) ?? 0;
      final haveList = m['have'];
      final have = haveList is List ? haveList.whereType<String>().toSet() : null;
      final fromAt = timeOf(m['from']) ?? 0;
      // In a members-only space, only what was said in the epochs the asker is owed.
      final cutoff = _historyFrom(from);
      // What the automod held is handed on with the rest: the asker's own automod decides.
      final known = [..._messages, for (final h in _held.values) h.message]..sort(_order);
      final all = known
          .where((x) => cutoff != null && x.at >= cutoff)
          .where((x) => have == null
              ? x.at > since
              : (x.at >= fromAt || x.at > since) &&
                  !have.contains(String.fromCharCodes(x.id.runes.take(12))))
          .toList();
      final handed = all.skip(all.length > _answerMost ? all.length - _answerMost : 0).toList();
      final missed = handed.expand((x) => x.stored());
      // In lots that fit one packet of the relay's 64 KB.
      var lot = <Map<String, Object?>>[];
      var size = 0;
      for (final x in missed) {
        final n = _bytesOf(x);
        if (size + n > 48000 && lot.isNotEmpty) {
          _say({'t': 'hist', 'to': from, 'm': lot}, to: from);
          lot = [];
          size = 0;
        }
        size += n;
        lot.add(x);
      }
      if (lot.isNotEmpty) _say({'t': 'hist', 'to': from, 'm': lot}, to: from);
      // The approvals of what was handed on, after it: an older build has no case for `amoks` and passes over it.
      final ids = {for (final x in handed) x.id};
      final approvals = [
        for (final MapEntry(key: id, value: each) in _approvals.entries)
          if (ids.contains(id)) ...[for (final a in each.values) a.toJson()],
      ];
      for (var i = 0; i < approvals.length; i += _approvalsLot) {
        final end = i + _approvalsLot < approvals.length ? i + _approvalsLot : approvals.length;
        _say({'t': 'amoks', 'to': from, 'a': approvals.sublist(i, end)}, to: from);
      }
    }
    final am = _automod;
    final ame = timeOf(m['ame']) ?? 0, amv = timeOf(m['amv']) ?? 0;
    if (am != null && (am.epoch != ame ? am.epoch > ame : am.version > amv)) {
      _say({'t': 'automod', 'to': from, 'a': am.toJson()}, to: from);
    }
    final e = intIn(m['e'], 0, versionMost) ?? 0, v = intIn(m['v'], 0, versionMost) ?? -1;
    if (roster.sig != null && (roster.epoch != e ? roster.epoch > e : roster.version > v)) {
      _say({'t': 'roster', 'to': from, 'r': roster.toJson()}, to: from);
    }
  }
}

/// Crypto's [open]: inside [SpaceChat] the word is its own.
Uint8List? _openSealed(List<int> key, List<int> sealed) => open(key, sealed);

/// Whether [by] may take [m] away: its writer, the owner, or one above them with the right to manage messages. The app
/// signs no deletion yet, so an unsigned one, whose sender is only the relay's word, counts of a signed message too, but
/// never from its writer, and never of one by whoever runs the chat ([_runsChat]).
bool _mayDelete(Roster r, String by, bool signed, Message m) {
  if (by == m.from) return signed || !m.signed;
  return _above(r, by, m.from) && (signed || !m.signed || !_runsChat(r, m.from));
}

/// Whether [by] may take away what [writer] wrote: the owner, or one above them with the right to manage messages.
bool _above(Roster r, String by, String writer) =>
    r.isOwner(by) || (r.can(by, Perm.manageMessages) && r.outranks(by, writer));

/// The owner, and who isn't banned and may manage messages, changes the roster or ranks with a moderator or above.
bool _runsChat(Roster r, String id) =>
    r.isOwner(id) || (!r.banned.contains(id) && (r.can(id, Perm.manageMessages) || r.canManage(id) || r.roleOf(id).rank >= 20));
