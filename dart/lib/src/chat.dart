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
import 'groups.dart';
import 'hub.dart';
import 'json.dart';
import 'members.dart';
import 'moderation.dart' hide verifyEvidence;
import 'moderation.dart' as moderation show verifyEvidence;
import 'pins.dart' hide mayPin, mayTurnComments;
import 'pins.dart' as rules show mayPin, mayTurnComments;
import 'push.dart';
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

/// The most messages waiting for the post, comment or reply they answer.
const _waitingMost = 1000;

/// The most comments kept aside while comments on their post are off; pin lists, comment switches, and a group's
/// channels and profile handed on in one `marks`.
const _asideMost = 1000;
const _marksLot = 100;

/// What `marks` hands on: pin lists, comment switches, a group's channels and its profile, and the moderation packets.
const _markKinds = {'pins', 'cmts', 'group', 'gprof', 'hide', 'tmo', 'ban', 'rkeys'};

/// Why a message a moderator hid is held.
const _hiddenVerdict = AutomodVerdict(AutomodAction.hold, 0, [AutomodReason(moderatorCategory, 0, '')]);

/// The signer of the last of [l], or nobody.
String _lastBy(List<HideSwitch> l) => l.isEmpty ? '' : l.last.by;

/// How deep comments nest: a post is 0, a comment on it 1, a reply to the comment 2, a reply to that 3. A message one
/// deeper is refused at the writer and dropped by readers.
const threadDepthMost = 3;

/// The most deleted messages kept as a placeholder for the replies under them.
const _goneMost = keepMessages;

/// The most characters (Unicode scalar values) in a reaction's emoji.
const emojiMost = 16;

/// The most emoji one person has on one message.
const reactionsPerPerson = 20;

/// The most reactions kept, the oldest heard going first.
const _reactionsMost = 50000;

/// Reactions handed on in lots of this many.
const _reactionsLot = 100;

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
    this.parent,
    this.depth = 0,
    this.embeds = const [],
    this.noComments = false,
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

  /// The thread it is in: the id of the post the thread hangs from, at every depth.
  final String? thread;

  /// What it answers in its thread: the post for a comment, the comment or reply for a reply (`pa` on the wire, where
  /// that isn't the post). Null for a post.
  final String? parent;

  /// How deep it is: 0 a post, 1 a comment, 2 a reply, 3 a reply to a reply ([threadDepthMost]). Set by the chat that
  /// takes it; read alone, a reply is taken to be 2.
  int depth;

  /// Its cards ([Embed]): what an app built on Uplink put in it.
  final List<Embed> embeds;

  /// A post sent with comments off (`nc`): comments under it aren't taken until its writer or a moderator turns them on.
  final bool noComments;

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

  /// On this install's own message, where a moderator hid it for review ([SpaceChat.hide]): who, and when. The others
  /// see it only once it is shown again.
  ({String by, int at})? hidden;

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
        if (thread != null && parent != null && parent != thread) 'pa': parent,
        if (thread == null && noComments) 'nc': true,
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
    final thread = _threadIdOf(j['th'], id);
    // `pa` is read as `th` is, and only beside one: anything else is no `pa`, and a comment answers its post.
    final pa = thread == null ? null : _threadIdOf(j['pa'], id);
    final parent = thread == null ? null : (pa ?? thread);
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
      thread: thread,
      parent: parent,
      depth: thread == null
          ? 0
          : parent == thread
              ? 1
              : 2,
      embeds: embeds,
      noComments: thread == null && j['nc'] == true,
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

/// A thread's id (`th`, `pa`): 1 to 64 characters, not the message's own; else null.
String? _threadIdOf(Object? v, String id) => v is String && v.isNotEmpty && v.runes.length <= 64 && v != id ? v : null;

/// A post or a comment and the replies under it ([SpaceChat.tree]), oldest first.
class ThreadNode {
  const ThreadNode({required this.id, required this.depth, required this.message, required this.children});
  final String id;

  /// 0 a post, to [threadDepthMost].
  final int depth;

  /// Null where it was deleted and replies stay under it: shown as a placeholder.
  final Message? message;
  final List<ThreadNode> children;

  @override
  String toString() => 'ThreadNode($id, $depth${message == null ? ', deleted' : ''}, $children)';
}

/// The reactions with one emoji on a message ([SpaceChat.reactions]).
class ReactionCount {
  const ReactionCount({required this.emoji, required this.count, required this.by, required this.mine});
  final String emoji;
  final int count;

  /// Who reacted, first first.
  final List<String> by;

  /// Whether this install is among them.
  final bool mine;

  @override
  String toString() => 'ReactionCount($emoji, $count, $by${mine ? ', mine' : ''})';
}

/// One person's latest reaction with one emoji on one message, as signed: [on] false where they took it back.
class _Reaction {
  const _Reaction(this.id, this.by, this.emoji, this.on, this.at, this.packet);
  final String id;
  final String by;
  final String emoji;
  final bool on;
  final int at;
  final String packet;
}

/// A deleted message kept as a placeholder, for the replies under it.
class _Gone {
  const _Gone(this.id, this.thread, this.parent, this.depth, this.at);
  final String id;
  final String? thread;
  final String? parent;
  final int depth;
  final int at;
}

/// Where a message (or a placeholder) is in its thread.
typedef _Place = ({String id, String? thread, int depth});

_Place _placeOf(Message m) => (id: m.id, thread: m.thread, depth: m.depth);

/// Whether [e] is a reaction's emoji: 1 to [emojiMost] characters, trimmed, with no white space, control or format
/// characters but those emoji are made of (U+200D, and the tags U+E0020–U+E007F of a flag).
bool isEmoji(Object? e) {
  if (e is! String || e.isEmpty) return false;
  final cs = e.runes.toList();
  if (cs.length > emojiMost) return false;
  return cs.every((n) {
    if (n == 0x200D || (n >= 0xE0020 && n <= 0xE007F)) return true;
    return n >= 0x20 && !(n >= 0x7F && n < 0xA0) && !isFormat(n) && !isWhiteSpace(n);
  });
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

/// Strings by their UTF-16 code units, as JavaScript's `<` compares them.
int _byUnits(String a, String b) => a.compareTo(b);

/// A reaction's place: one for each message, writer and emoji.
String _reactionKey(String id, String by, String emoji) => '$id\n$by\n$emoji';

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

/// Someone reacted to message [id] with [emoji] ([on]), or took their reaction back.
final class ReactionEvent extends ChatEvent {
  const ReactionEvent(this.id, this.from, this.emoji, this.on);
  final String id;
  final String from;
  final String emoji;
  final bool on;
}

/// The pinned messages changed: their ids, pinned message #1 first ([SpaceChat.pins]).
final class PinsEvent extends ChatEvent {
  const PinsEvent(this.ids);
  final List<String> ids;
}

/// Comments on post [id] were turned on or off ([SpaceChat.commentsOpen]).
final class CommentsEvent extends ChatEvent {
  const CommentsEvent(this.id, {required this.open});
  final String id;
  final bool open;
}

/// A group's channels changed ([SpaceChat.channels]).
final class ChannelsEvent extends ChatEvent {
  const ChannelsEvent(this.channels);
  final List<Channel> channels;
}

/// A group's profile changed ([SpaceChat.profile]).
final class ProfileEvent extends ChatEvent {
  const ProfileEvent(this.profile);
  final GroupProfile profile;
}

/// A moderator hid message [id] (by [from]) for review, or showed it again ([on] false). For everyone but its writer a
/// [HeldEvent] or [ReleasedEvent] comes with it.
final class HiddenEvent extends ChatEvent {
  const HiddenEvent(this.id, this.from, {required this.on, required this.by});
  final String id;
  final String from;
  final bool on;
  final String by;
}

/// [member]'s timeout changed: until when they are timed out now (null: they aren't), everywhere or in [channel].
final class TimeoutEvent extends ChatEvent {
  const TimeoutEvent(this.member, this.until, this.channel);
  final String member;
  final int? until;
  final String? channel;
}

/// [member] was banned by a `ban` packet, or the ban was lifted ([on] false). A roster's bans come in [RosterEvent].
final class BannedEvent extends ChatEvent {
  const BannedEvent(this.member, {required this.on});
  final String member;
  final bool on;
}

/// A report reached this install, one of the keys reports go to ([SpaceChat.reportKeys]).
final class ReportEvent extends ChatEvent {
  const ReportEvent(this.report);
  final Report report;
}

/// What [SpaceChat.ban] did: whether they are off the member list now (null in a space that has none).
class BanResult {
  const BanResult(this.removedFromList);
  final bool? removedFromList;

  @override
  bool operator ==(Object other) => other is BanResult && other.removedFromList == removedFromList;

  @override
  int get hashCode => removedFromList.hashCode;

  @override
  String toString() => 'BanResult(removedFromList: $removedFromList)';
}

/// What [SpaceChat.kick] did: whether they are off the member list now (false in a space that has none).
class KickResult {
  const KickResult(this.removedFromList);
  final bool removedFromList;

  @override
  bool operator ==(Object other) => other is KickResult && other.removedFromList == removedFromList;

  @override
  int get hashCode => removedFromList.hashCode;

  @override
  String toString() => 'KickResult(removedFromList: $removedFromList)';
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
            : Roster.firstIn(space.owner, space.kind, space.rosterRoom) {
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

  /// Messages in a thread whose parent (post, comment or reply) isn't shown yet, by that parent's id.
  final _waiting = <String, List<Message>>{};
  var _waitingCount = 0;

  /// Deleted messages with replies under them, kept as placeholders, by id.
  final _gone = <String, _Gone>{};

  /// Reactions by message, writer and emoji ([_reactionKey]), the one heard longest ago first.
  final _reactions = <String, _Reaction>{};

  /// The keys of [_reactions] by message.
  final _reactionsOf = <String, Set<String>>{};

  /// Pin lists heard, each signer's newest ([PinBook]); the pins last told of, to tell only of a change.
  final _pinBook = PinBook();
  var _pinsSaid = const <String>[];

  /// Comment switches heard, each post's and signer's newest.
  final _switches = SwitchBook();

  /// Comments not taken while comments on their post are off, by id, the one set aside longest ago first.
  final _aside = <String, Message>{};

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

  /// A members-only space's list and keys (`chat_members.dart`); null in any other space. In a channel, its group's list
  /// and keys, shared.
  _MembersChat? _mo;

  /// In a channel, its group's chat, which holds the roster, the list of channels and the members (shared).
  SpaceChat? _group;

  /// In a group, the chats of its channels open from it, to hand the roster and keys to.
  final _channelChats = <SpaceChat>{};

  /// In a group, the list of channels held, and its profile.
  GroupList? _groupList;
  HeldProfile? _profile;

  /// Hide switches on this room's messages; and, in the group (or a space with no channels), timeouts, bans and where
  /// reports go.
  final _hides = HideBook();
  final _timeouts = TimeoutBook();
  final _bans = BanBook();
  final _reportKeysBook = ReportKeysBook();

  /// Messages kept aside because their writer was timed out when they wrote them, the one set aside longest ago first.
  final _timedAside = <String, Message>{};

  /// When this install sent its latest reports; and the reports that reached it, one for each reporter and target.
  var _reportsSent = <int>[];
  final _reportsHeard = <String, Report>{};

  /// Joins [space]'s chat on [hub], as [name], and asks for what was missed.
  ///
  /// [roster] is one held from before (kept from a [RosterEvent], say), believed where it is signed for the space's
  /// owner: the hub keeps only a room's newest packets, so a roster said long ago may no longer be among them.
  ///
  /// [members] is what was kept of a members-only space ([SpaceChatMembers.membersState], or an [Invite]'s).
  ///
  /// A channel of a group is opened from the group's chat ([openChannel]); one given here is refused
  /// ([ArgumentError]).
  static Future<SpaceChat> open(Hub hub, Space space, String name, {Roster? roster, MembersState? members}) async {
    if (space.channelOf != null) {
      throw ArgumentError("a channel is opened from its group's chat: group.openChannel(id)");
    }
    return _start(SpaceChat._(hub, space, name), roster: roster, members: members);
  }

  static Future<SpaceChat> _start(SpaceChat chat, {Roster? roster, MembersState? members, SpaceChat? group}) async {
    final (hub, space) = (chat.hub, chat.space);
    final held = group != null ? group._roster : roster;
    if (held != null && held.replaces(chat._roster) && held.trustedIn(space.owner, space.rosterRoom)) {
      chat._roster = held.clone();
    }
    if (group != null) {
      // The group's members and keys, shared: one list and one update cover every channel.
      chat._group = group;
      final gmo = group._mo;
      if (gmo != null) chat._mo = _MembersChat(gmo.st, space.channelOf!.id);
      group._channelChats.add(chat);
    } else if (space.membersOnly) {
      final st = members != null && members.room == chat.room && members.owner == space.owner
          ? members
          : MembersState(space.owner, chat.room);
      chat._mo = _MembersChat(st);
    }
    // Members-only: the push keys told of from here on are those that differ from these.
    if (chat._mo != null) chat._pushScope = chat.pushKeys.scope;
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
      group?._channelChats.remove(chat);
      rethrow;
    }
    chat._greet(null, ask: true);
    chat._askSync();
    if (group == null) chat._askMembers();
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
    if (!mayApprove(id)) throw const NotAllowed("you can't let their messages through");
    // Hidden by a moderator: shown again first, so the approval lets it through.
    if (_hiddenBy(h.message) != null) _sayHide(h.message, false);
    if (!_held.containsKey(id)) return;
    final a = AutomodApproval.sign(room, id, h.message.edited ?? 0, automodText(h.message), hub.keys);
    _say({'t': 'amok', 'a': a.toJson()}, keep: true);
    _takeApproval(a);
  }

  /// Whether this install may let held message [id] through: the owner, or one who manages messages above its writer.
  bool mayApprove(String id) {
    final h = _held[id];
    return h != null &&
        (_roster.isOwner(_me) || (_roster.can(_me, Perm.manageMessages) && _roster.outranks(_me, h.message.from)));
  }

  /// Takes held message [id] away, for everyone: [delete] of a held message.
  void reject(String id) {
    if (!_held.containsKey(id)) throw ArgumentError('no such held message');
    delete(id);
  }

  /// How many messages are held for review here: for a badge.
  int get heldCount => _held.length;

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
    _unwait(m.id);
  }

  /// Takes again what waited for [id], now shown: each is looked at as if it came now.
  void _unwait(String id) {
    final lot = _waiting.remove(id) ?? const <Message>[];
    _waitingCount -= lot.length;
    // Another's may have come under its id while it waited: [_take] passes over it.
    for (final c in lot) {
      _take(c);
    }
  }

  /// Why [msg] is held or blocked; null where it is shown (its writer's own, a moderator's, let through, or fine).
  AutomodVerdict? _verdict(Message msg) {
    if (msg.from == _me) return null;
    // Hidden by a moderator: held, whoever wrote it, until it is shown again.
    if (_hiddenBy(msg) != null) return _hiddenVerdict;
    if (_exempt(msg.from)) return null;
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

  // --- pushes (push.dart, PROTOCOL.md "Push") ---------------------------------------------------------------------

  /// The key this space's pushes are named and sealed with ([PushKeys.of]): the space's key. A space whose members' key
  /// turns when someone is put out (members-only spaces) names that one here, so the removed are left registered where
  /// nobody hints any more.
  ///
  /// In a members-only space, the newest epoch's key held: a removed member is never given the next, so the hints said
  /// after are named and sealed where they are not.
  Uint8List _pushKey() {
    final mo = _mo;
    return mo?.keyOf(mo.st.newestKey)?.key ?? space.key;
  }

  /// This device's push registration and the scope it was made in, to make again when a members-only key turns.
  (PushRegistration, String)? _pushReg;

  /// In a members-only space, the scope of the push keys last told of ([PushKeysEvent]), whether or not this device
  /// registered; null in any other space, which never tells of them.
  String? _pushScope;

  /// Where a members-only space's key turned: tells of the new push keys ([PushKeysEvent]) and, where this device
  /// registered for the space's pushes, registers it in the new scope and takes it out of the old, where nobody hints
  /// any more.
  void _followPushKey() {
    final keys = pushKeys;
    final told = _pushScope;
    if (told != null && told != keys.scope) {
      _pushScope = keys.scope;
      _emit(PushKeysEvent(keys));
    }
    final was = _pushReg;
    if (was == null || !hub.info.push) return;
    if (keys.scope == was.$2) return;
    try {
      hub.sendJson(unregFrame(was.$2));
      hub.sendJson(regFrame(keys, was.$1, _me));
      _pushReg = (was.$1, keys.scope);
    } catch (_) {
      // closed: registered again on the next turn
    }
  }

  /// What this space's pushes are named and sealed with: for opening a pushed hint ([openHint]).
  PushKeys get pushKeys => PushKeys.of(_pushKey());

  /// Registers this device for the space's pushes, and waits for the relay to take it. Throws [HubException] where the
  /// relay sends no pushes or refuses. Register again whenever the token changes.
  Future<void> registerPush(PushRegistration reg) async {
    final keys = pushKeys;
    await askRelay(hub, regFrame(keys, reg, _me));
    _pushReg = (reg, keys.scope);
  }

  /// Takes this device off the space's pushes. [unregisterAllPush] takes it off every space's, for signing out.
  Future<void> unregisterPush() {
    _pushReg = null;
    return askRelay(hub, unregFrame(pushKeys.scope));
  }

  /// Hands the relay the hint for [m], just sent, where the relay takes hints and [m] may wake anyone. Never throws: a
  /// hint that doesn't go never fails the send.
  void _hint(Message m) {
    if (!hub.info.push) return;
    try {
      final parent = parentOf(m);
      final writer = parent == null ? null : (_byId[parent] ?? _held[parent]?.message)?.from;
      final hint = hintFor(m, _me, _roster, writer);
      if (hint == null) return;
      final keys = pushKeys;
      hub.sendJson(hintFrame(keys, hint, sealHint(keys, hub.keys, hint)));
    } catch (_) {
      // closed
    }
  }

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
      // A report sealed to this install, about this room.
      case PeerPacket(:final from, :final payload):
        final r = openReport(hub.keys, from, payload);
        if (r != null && r.room == room) _takeReport(r);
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
    // Shown again (let through after an edit held it, or said again after its deletion): no longer a placeholder.
    _gone.remove(m.id);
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

  /// Where [id] is shown here, as a message or a placeholder.
  _Place? _shownPlace(String id) {
    final m = _byId[id];
    if (m != null) return _placeOf(m);
    final g = _gone[id];
    return g == null ? null : (id: g.id, thread: g.thread, depth: g.depth);
  }

  /// Takes [m], heard or handed on, where the roster lets its writer write it and what it answers is shown (kept for
  /// later where that isn't shown yet): shown, or held for review.
  void _take(Message m) {
    if (_byId.containsKey(m.id) || _held.containsKey(m.id) || m.at > _now() + aheadMostMs) return;
    // Written while its writer was timed out: kept aside, looked at again when their timeouts change.
    if (_timedOutAt(m.from, m.at) != null) return _asideTimedOut(m);
    final thread = m.thread;
    if (thread == null) {
      m.depth = 0;
      if (_mayPost(m.from)) _consider(m);
      return;
    }
    final parentId = m.parent ?? thread;
    final shown = _shownPlace(parentId);
    final heldParent = _held[parentId]?.message;
    final parent = shown ?? (heldParent == null ? null : _placeOf(heldParent));
    // Under a message of the same post, at most threadDepthMost deep: a comment under its post, a reply under a comment
    // or reply of the post `th` names.
    if (parent != null && ((parent.thread ?? parent.id) != thread || parent.depth >= threadDepthMost)) return;
    if (shown != null) {
      m.depth = shown.depth + 1;
      if (!_roster.can(m.from, Perm.comment)) return;
      // Written while comments on its post were off: kept aside, and taken if they are turned on.
      final post = _byId[thread];
      if (post != null && !_openAt(post, m.at)) return _setAside(m);
      _consider(m);
      return;
    }
    // What it answers isn't here yet, or the automod holds it: it waits.
    _wait(parentId, m);
  }

  /// Keeps [m] until [parentId] is shown. Where they are full, nothing is kept of it, its parent's id either.
  void _wait(String parentId, Message m) {
    if (_waitingCount < _waitingMost) {
      final lot = _waiting[parentId] ??= [];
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
  /// [thread] is what it answers: a post (a comment), a comment or a reply (a reply under it), down to
  /// [threadDepthMost]. [embeds] are cards under the words ([Embed]); with them [text] may be empty. A card a reader would leave off is
  /// refused, as is a message too big for one of the hub's packets. [comments] false sends a post with comments off; a
  /// comment under a post whose comments are off is refused.
  Future<Message> send(String text, {String? replyTo, String? thread, List<Embed> embeds = const [], bool comments = true}) async {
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
    String? post;
    var deep = 0;
    if (thread != null) {
      final heldUnder = _held[thread]?.message;
      final under = _byId[thread] != null
          ? _placeOf(_byId[thread]!)
          : heldUnder != null
              ? _placeOf(heldUnder)
              : _shownPlace(thread);
      if (under != null && under.depth >= threadDepthMost) {
        throw ArgumentError('too deep: replies nest $threadDepthMost levels at most');
      }
      // Not here: a comment on it, as ever.
      post = under?.thread ?? thread;
      deep = under != null ? under.depth + 1 : 1;
    }
    if (!_roster.can(_me, Perm.toWrite(inThread: thread != null))) {
      throw NotAllowed(_roster.can(_me, Perm.comment) ? "this space's roles let you comment, not post" : "this space's roles don't let you write");
    }
    if (thread == null && !_mayPost(_me)) throw const NotAllowed('only hosts of the group post in this channel');
    if (post != null && !commentsOpen(post)) throw const NotAllowed('comments are turned off on this post');
    _mustNotBeTimedOut();
    // What the automod would block isn't sent at all; what it would hold goes, and waits for a moderator.
    final draft = Message(id: '', from: _me, name: _name, text: t, at: 0, embeds: read);
    final verdict = _exempt(_me) ? null : automodCheck(automodText(draft), automod);
    if (verdict != null && verdict.action == AutomodAction.block) throw AutomodBlocked(verdict);
    final m = Message(
      id: toHex(randomBytes(8)),
      from: _me,
      name: cutText(_name, nameMost),
      text: t,
      // A comment is never stamped before a switch it has seen: readers judge it by the switches no later than its
      // time, and a switch may be stamped ahead of this clock (a post's time + 1, or a faster clock).
      at: [if (post != null) ..._switches.of(post).map((s) => s.at)].fold(_now(), (a, b) => a > b ? a : b),
      replyTo: replyTo,
      thread: post,
      parent: thread,
      depth: deep,
      embeds: read,
      noComments: post == null && !comments,
      signed: true,
    );
    if (verdict != null && verdict.action == AutomodAction.hold) m.automod = verdict;
    final fields = m.toJson();
    if (_bytesOf(fields) > messageMost) throw ArgumentError('too big: a message is $messageMost bytes at most');
    m
      ..packet = _saySigned('msg', fields, keep: true)
      ..raw = {...fields, 'k': hub.keys.publicHex};
    // Pushes: not of what the automod holds, which nobody sees yet.
    if (m.automod == null) _hint(m);
    _take(m);
    return m;
  }

  // --- groups and channels (groups.dart) ------------------------------------------------------------------------

  /// A group's channels, by place and then id: as its owner listed them. Empty in a space that lists none, and in a
  /// channel.
  List<Channel> get channels =>
      _group != null ? const [] : List.unmodifiable(_groupList?.channels ?? const <Channel>[]);

  /// In a channel, its group's chat; null in any other.
  SpaceChat? get group => _group;

  /// In a channel, the channel as its group's list says it now (null where the list no longer names it); null in any
  /// other.
  Channel? get channel {
    final ch = space.channelOf;
    final list = _group?._groupList;
    if (ch == null || list == null) return null;
    for (final c in list.channels) {
      if (c.id == ch.id) return c;
    }
    return null;
  }

  /// Whether [id] may post here: one who may chat, and in a channel for posts (any kind but `chat`), one who leads the
  /// group ([isLeader]).
  bool _mayPost(String id) {
    if (!_roster.can(id, Perm.chat)) return false;
    final c = channel;
    return c == null || c.kind == 'chat' || isLeader(_roster, id);
  }

  /// Sets the group's whole list of channels, signed: only its owner can. A channel's room is made from its id, so an id
  /// names the same channel for good; its name, kind, place and the rest can change. Throws [ArgumentError] for a list
  /// a reader would read otherwise ([checkChannels]).
  List<Channel> setChannels(List<Channel> channels) {
    if (_group != null) throw StateError('a channel has no channels: set them on its group');
    if (!_roster.isOwner(_me)) throw const NotAllowed("only the owner sets a group's channels");
    checkChannels(channels);
    final held = _groupList;
    final v = (held?.v ?? 0) + 1;
    final now = _now(), after = (held?.at ?? 0) + 1;
    final at = now > after ? now : after;
    final ch = [for (final c in channels) channelJson(c)];
    final packet = _saySigned('group', {'v': v, 'ch': ch, 'at': at}, keep: true);
    final read = readJson(packet) as Map<String, Object?>;
    _takeGroupList(GroupList(v, at, channelsOf(read['ch']) ?? const [], packet));
    return this.channels;
  }

  /// Opens channel [id] of this group, as this install (and under its name): it shares the group's roster and, in a
  /// members-only group, its member list and keys. Closed with the group, or on its own. Throws [ArgumentError] where
  /// the group's list names no such channel.
  Future<SpaceChat> openChannel(String id) async {
    if (_group != null) throw StateError('a channel has no channels: open them from its group');
    Channel? c;
    for (final x in _groupList?.channels ?? const <Channel>[]) {
      if (x.id == id) c = x;
    }
    if (c == null) throw ArgumentError('no such channel: $id');
    return _start(SpaceChat._(hub, Space.channel(space, id, c.name), _name), group: this);
  }

  /// A group's profile: what is shown of it to anyone. Null where its owner has set none.
  GroupProfile? get profile => _profile?.profile;

  /// The signed packet of the group's profile, to hand to anyone who isn't a member (a directory, a page to join from):
  /// [openGroupProfile] checks it with the group's chat room and its owner's key.
  String? get profilePacket => _profile?.packet;

  /// Sets the group's profile, signed, in place of the last: only its owner can. Fields left out are none. Throws
  /// [ArgumentError] for a field a reader would pass over ([profileJson]).
  GroupProfile setProfile(GroupProfile p) {
    if (_group != null) throw StateError("a channel's profile is its group's");
    if (!_roster.isOwner(_me)) throw const NotAllowed("only the owner sets a group's profile");
    final held = _profile;
    final v = (held?.v ?? 0) + 1;
    final now = _now(), after = (held?.at ?? 0) + 1;
    final at = now > after ? now : after;
    final fields = {'v': v, ...profileJson(p), 'at': at};
    final packet = _saySigned('gprof', fields, keep: true);
    _takeProfile(HeldProfile(v, at, profileOf(fields), packet));
    return profile!;
  }

  void _takeGroupList(GroupList l) {
    if (!newerSigned(l, _groupList)) return;
    final was = {for (final c in _channelChats) c: c.channel};
    _groupList = l;
    _emit(ChannelsEvent(channels));
    // A channel whose comments were turned off or on: every post in it looked at again.
    for (final MapEntry(key: c, value: before) in was.entries) {
      final off = before?.noComments == true;
      if ((c.channel?.noComments == true) == off) continue;
      for (final post in [
        for (final x in c._messages)
          if (x.thread == null) x
      ]) {
        final open = commentsOpenAt(post.from, post.at, post.noComments, c._switches.of(post.id), c._roster, timeMost,
            channelOff: off);
        c._lookAgainUnder(post.id, open);
      }
    }
  }

  void _takeProfile(HeldProfile p) {
    if (!newerSigned(p, _profile)) return;
    _profile = p;
    _emit(ProfileEvent(p.profile));
  }

  // --- threads ----------------------------------------------------------------------------------------------------

  /// The post [id] (or a comment or reply) and everything under it, oldest first at each level by when written and then
  /// id, as in every library. A deleted message with replies under it is a node with no message; one with none is left
  /// out. Null where [id] isn't here.
  ThreadNode? tree(String id) {
    final under = <String, List<({String id, int at, Message? message, int depth})>>{};
    void put(String? parent, ({String id, int at, Message? message, int depth}) n) {
      if (parent != null) (under[parent] ??= []).add(n);
    }

    for (final m in _messages) {
      put(m.parent, (id: m.id, at: m.at, message: m, depth: m.depth));
    }
    for (final g in _gone.values) {
      put(g.parent, (id: g.id, at: g.at, message: null, depth: g.depth));
    }
    ThreadNode? node(String id, Message? message, int depth, int seen) {
      final lot = (under[id] ?? [])
        ..sort((a, b) {
          final d = a.at - b.at;
          return d != 0 ? d : _byUnits(a.id, b.id);
        });
      // No deeper than a thread goes, whatever was kept.
      final children = seen >= threadDepthMost
          ? <ThreadNode>[]
          : [for (final c in lot) node(c.id, c.message, c.depth, seen + 1)].whereType<ThreadNode>().toList();
      return message == null && children.isEmpty
          ? null
          : ThreadNode(id: id, depth: depth, message: message, children: children);
    }

    final m = _byId[id];
    if (m != null) return node(id, m, m.depth, m.depth);
    final g = _gone[id];
    return g == null ? null : node(id, null, g.depth, g.depth);
  }

  /// The messages shown right under [id] (a post, comment or reply), oldest first.
  List<Message> children(String id) => _messages.where((m) => m.parent == id).toList();

  /// How many messages are shown right under [id]. Where [id] was deleted and this isn't 0, show a placeholder.
  int childCount(String id) => _messages.where((m) => m.parent == id).length;

  /// How many messages are shown under [id], at every depth.
  int replyCount(String id) {
    int count(ThreadNode t) => t.children.fold(0, (n, c) => n + (c.message != null ? 1 : 0) + count(c));
    final t = tree(id);
    return t == null ? 0 : count(t);
  }

  // --- reactions --------------------------------------------------------------------------------------------------

  /// The reactions on message [id]: each emoji, most first, then the one first used first.
  List<ReactionCount> reactions(String id) {
    final by = <String, List<_Reaction>>{};
    for (final k in _reactionsOf[id] ?? const <String>{}) {
      final r = _reactions[k]!;
      if (!r.on || _roster.isBanned(r.by)) continue;
      (by[r.emoji] ??= []).add(r);
    }
    int early(_Reaction a, _Reaction b) {
      final d = a.at - b.at;
      return d != 0 ? d : _byUnits(a.by, b.by);
    }

    final lots = [for (final MapEntry(key: emoji, value: lot) in by.entries) (emoji: emoji, lot: lot..sort(early))]
      ..sort((a, b) {
        final n = b.lot.length - a.lot.length;
        if (n != 0) return n;
        final d = a.lot.first.at - b.lot.first.at;
        return d != 0 ? d : _byScalars(a.emoji, b.emoji);
      });
    return [
      for (final (:emoji, :lot) in lots)
        ReactionCount(
          emoji: emoji,
          count: lot.length,
          by: List.unmodifiable([for (final r in lot) r.by]),
          mine: lot.any((r) => r.by == _me),
        ),
    ];
  }

  /// Reacts to message [id] (a post, comment or reply) with [emoji], signed; once a person an emoji.
  void react(String id, String emoji) => _react(id, emoji, true);

  /// Takes back this install's reaction with [emoji] on message [id].
  void unreact(String id, String emoji) => _react(id, emoji, false);

  void _react(String id, String emoji, bool on) {
    if (!isEmoji(emoji)) throw ArgumentError('not a reaction: an emoji is 1 to $emojiMost characters, with no spaces');
    if (!_byId.containsKey(id) && !_held.containsKey(id)) throw ArgumentError('no such message');
    if (!_roster.can(_me, Perm.comment)) throw const NotAllowed("this space's roles don't let you react");
    _mustNotBeTimedOut();
    final had = _reactions[_reactionKey(id, _me, emoji)];
    if ((had?.on ?? false) == on) return;
    if (on && _reactedWith(id, _me) >= reactionsPerPerson) {
      throw StateError('too many: $reactionsPerPerson reactions on a message at most');
    }
    // Later than the last, or no reader would take it.
    final now = _now(), after = had == null ? 0 : had.at + 1;
    final at = now > after ? now : after;
    final packet = _saySigned('react', {'id': id, 'e': emoji, 'on': on, 'at': at}, keep: true);
    _takeReaction(_Reaction(id, _me, emoji, on, at, packet));
  }

  /// How many emoji [by] has on message [id].
  int _reactedWith(String id, String by) {
    var n = 0;
    for (final k in _reactionsOf[id] ?? const <String>{}) {
      final r = _reactions[k]!;
      if (r.by == by && r.on) n++;
    }
    return n;
  }

  /// Keeps a signed reaction where it is the newest of its writer's with its emoji on its message (of two as new, the
  /// packet that sorts last), and its writer may comment. It may come before its message, so it is kept for it.
  void _takeReaction(_Reaction r) {
    if (!_roster.can(r.by, Perm.comment) || _timedOutAt(r.by, r.at) != null) return;
    final key = _reactionKey(r.id, r.by, r.emoji);
    final had = _reactions[key];
    if (had != null && (had.at > r.at || (had.at == r.at && _byUnits(had.packet, r.packet) >= 0))) return;
    if (r.on && !(had?.on ?? false) && _reactedWith(r.id, r.by) >= reactionsPerPerson) return;
    _reactions
      ..remove(key)
      ..[key] = r;
    (_reactionsOf[r.id] ??= <String>{}).add(key);
    while (_reactions.length > _reactionsMost) {
      final k = _reactions.keys.first;
      final old = _reactions.remove(k)!;
      final lot = _reactionsOf[old.id];
      lot?.remove(k);
      if (lot != null && lot.isEmpty) _reactionsOf.remove(old.id);
    }
    if ((had?.on ?? false) != r.on) _emit(ReactionEvent(r.id, r.by, r.emoji, r.on));
  }

  // --- pinned messages and comments turned off (pins.dart) -----------------------------------------------------------

  /// The ids of the pinned messages, pinned message #1 first: the newest list from someone who may pin.
  List<String> get pins => [...?_pinBook.current(_roster)?.ids];

  /// The pinned messages held here, in order: an id whose message isn't held (yet) is left out.
  List<Message> get pinned => [
        for (final id in pins)
          if (_byId[id] case final m?) m
      ];

  /// Whether this install may pin: the owner, or someone who may manage messages.
  bool get mayPin => rules.mayPin(_roster, _me);

  /// Pins message [id] as pinned message #1; the rest move down, the last going past [pinsMost].
  void pin(String id) {
    if (!_byId.containsKey(id)) throw ArgumentError('no such message');
    setPins([id, ...pins.where((x) => x != id)].take(pinsMost).toList());
  }

  /// Unpins message [id].
  void unpin(String id) => setPins(pins.where((x) => x != id).toList());

  /// Sets the whole list of pinned messages, #1 first, signed: [pinsMost] at most, each once.
  void setPins(List<String> ids) {
    if (!mayPin) throw const NotAllowed('only the owner and those who manage messages pin');
    final list = pinIdsOf(ids);
    if (list == null) throw ArgumentError('not a pin list: $pinsMost message ids at most, each once');
    // Later than the list that counts, or no reader would take it in its place.
    final held = _pinBook.current(_roster);
    final now = _now(), after = held == null ? 0 : held.at + 1;
    final at = now > after ? now : after;
    final packet = _saySigned('pins', {'ids': list, 'at': at}, keep: true);
    _takePins(PinList(_me, list, at, packet));
  }

  void _takePins(PinList l) {
    if (_pinBook.take(l, _roster)) _pinsMayHaveChanged();
  }

  void _pinsMayHaveChanged() {
    final now = pins;
    final same = now.length == _pinsSaid.length && Iterable<int>.generate(now.length).every((i) => now[i] == _pinsSaid[i]);
    if (same) return;
    _pinsSaid = now;
    _emit(PinsEvent(List.unmodifiable(now)));
  }

  /// Whether comments on post [id] are on, by the newest switch that counts. True for a post not held.
  bool commentsOpen(String id) {
    final post = _byId[id];
    return post == null || _openAt(post, 9007199254740991);
  }

  /// Whether this install may turn comments on post [id] on or off: its writer, the owner, or a moderator above them.
  bool mayTurnComments(String id) {
    final post = _byId[id];
    return post != null && post.thread == null && rules.mayTurnComments(_roster, _me, post.from);
  }

  /// Turns comments on post [id] on ([open]) or off, for everyone, signed.
  void setComments(String id, {required bool open}) {
    final post = _byId[id];
    if (post == null || post.thread != null) throw ArgumentError('no such post');
    if (!rules.mayTurnComments(_roster, _me, post.from)) {
      throw const NotAllowed(
          "only its writer and those above them who manage messages turn a post's comments on or off");
    }
    // Later than every switch on it, so this one is the newest.
    var at = _now();
    if (post.noComments && post.at + 1 > at) at = post.at + 1;
    for (final s in _switches.of(id)) {
      if (s.at + 1 > at) at = s.at + 1;
    }
    // And later than every comment shown under it: one as late would be judged by this switch, and turned away.
    for (final m in _messages) {
      if (m.thread == id && m.at + 1 > at) at = m.at + 1;
    }
    final packet = _saySigned('cmts', {'id': id, 'on': open, 'at': at}, keep: true);
    _takeSwitch(CommentSwitch(id, _me, open, at, packet));
  }

  bool _openAt(Message post, int at) =>
      commentsOpenAt(post.from, post.at, post.noComments, _switches.of(post.id), _roster, at,
          channelOff: channel?.noComments == true);

  void _takeSwitch(CommentSwitch s) {
    final was = commentsOpen(s.id);
    if (_switches.take(s)) _lookAgainUnder(s.id, was);
  }

  /// Keeps aside a comment written while comments on its post were off.
  void _setAside(Message m) {
    _aside
      ..remove(m.id)
      ..[m.id] = m;
    while (_aside.length > _asideMost) {
      _aside.remove(_aside.keys.first);
    }
  }

  /// Looks again at what is under post [id] after its switches or the roster changed: what is now closed is taken out of
  /// sight (deepest and latest first, so no placeholder is left), and what is now open is taken again. Tells of a change
  /// from [was].
  void _lookAgainUnder(String id, bool was) {
    final post = _byId[id];
    if (post == null) return;
    final shut = [
      for (final x in [..._messages, for (final h in _held.values) h.message])
        if (x.thread == id && !_openAt(post, x.at)) x,
    ]..sort((a, b) => a.depth != b.depth ? b.depth - a.depth : _order(b, a));
    for (final x in shut) {
      _drop(x.id);
      x.automod = null;
      _setAside(x);
    }
    final back = [
      for (final x in _aside.values)
        if (x.thread == id && _openAt(post, x.at)) x,
    ]..sort((a, b) => a.depth != b.depth ? a.depth - b.depth : _order(a, b));
    for (final x in back) {
      _aside.remove(x.id);
      _take(x);
    }
    final open = commentsOpen(id);
    if (open != was) _emit(CommentsEvent(id, open: open));
  }

  /// Edits one of this install's own messages.
  void edit(String id, String text) {
    final m = _byId[id];
    if (m == null) throw ArgumentError('no such message');
    if (m.from != _me) throw const NotAllowed('only its writer edits a message');
    if (!m.editable) throw const NotAllowed("only a message's words can be edited");
    _mustNotBeTimedOut();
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
    if (m != null && !mayDelete(id)) throw const NotAllowed("you can't delete that message");
    _saySigned('del', {'id': id}, keep: true);
    _drop(id);
  }

  /// Says this install is typing, or stopped.
  void typing(bool on) => _say({'t': 'typing', 'on': on});

  /// Signs and says a new roster, made by [change] from the one held. Only the owner and admins can; the owner's always
  /// replaces whatever an admin signed before it (it starts a new epoch: [Roster.nextBy]).
  ///
  /// A channel's roster is its group's: changed there, and handed to every channel open from it.
  Roster updateRoster(void Function(Roster r) change) {
    final g = _group;
    if (g != null) return g.updateRoster(change);
    if (!_roster.canManage(_me)) throw const NotAllowed('only the owner and admins change the roles');
    final n = _roster.nextBy(_me);
    final epoch = n.epoch, version = n.version;
    change(n);
    n
      ..epoch = epoch
      ..version = version;
    final signed = n.signedBy(hub.keys);
    if (!signed.trustedIn(space.owner, space.rosterRoom) || !signed.replaces(_roster)) {
      throw const NotAllowed('that roster would not be believed');
    }
    _say({'t': 'roster', 'r': signed.toJson()}, keep: true);
    _takeRoster(signed);
    return signed;
  }

  /// Bans [id] for good and puts them out now. An admin is one no longer, also once the ban is lifted. Where this install
  /// may change the roster the ban is written in it; where not (a moderator), it goes as a signed `ban` packet, which
  /// every library takes as the roster's own. Answers whether they are off the member list now (null in a space that
  /// has none): a ban takes them off it only where this install may change it, or a backend that may does.
  BanResult ban(String id, {String? reason}) {
    if (!mayBan(id)) throw const NotAllowed("you can't ban them");
    if (_roster.canManage(_me)) {
      updateRoster((r) {
        r.banned.add(id);
        r.dropAdmin(id);
      });
    } else {
      _sayBan(id, true, reason);
    }
    _saySigned('kick', {'to': id});
    return BanResult(_offTheList(id));
  }

  /// Takes [id] off the member list where this install may; answers whether they are off it now (null: no list).
  bool? _offTheList(String id) {
    final st = _mo?.st;
    if (st == null) return null;
    final members = st.members;
    if (members == null || !members.containsKey(id)) return members != null;
    if (!st.mayManage(_me)) return false;
    removeMembers([id]);
    return true;
  }

  /// Lets [id] back in, as an admin only where the owner lifts a ban that left them one. A ban in the roster is lifted by
  /// those who may change it; a `ban` packet's, by anyone who may ban them.
  void unban(String id) {
    final root = _root;
    final byPacket = root._bans.current(root._roster, id) != null;
    if (_roster.canManage(_me)) {
      updateRoster((r) {
        r.banned.remove(id);
        if (!r.isOwner(_me)) r.dropAdmin(id);
      });
      if (byPacket) _sayBan(id, false, null);
      return;
    }
    if (_roster.banned.contains(id) || !byPacket || !mayBanBy(_roster, _me, id)) {
      throw const NotAllowed("you can't lift that ban");
    }
    _sayBan(id, false, null);
  }

  /// Mutes [id] in the space's calls, for everyone (`on: false` lifts it). Written in the roster, so only the owner
  /// and admins can. It mutes calls only: [timeout] stops someone writing.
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
    final g = _group;
    if (g != null) return g.announceRoster();
    if (_roster.sig == null) return;
    _say({'t': 'roster', 'r': _roster.toJson()}, keep: true);
  }

  /// Gives [id] a role (`moderator`, `member`, or one of the space's own). Admin is [grantAdmin].
  void setRole(String id, String role) {
    if (!maySetRole(id, role)) throw const NotAllowed("you can't give them that role");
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

  // --- moderation (moderation.dart) ---------------------------------------------------------------------------------

  /// The group this is a channel of, or this chat: where timeouts, bans and where reports go are said.
  SpaceChat get _root => _group ?? this;

  /// The role [memberId] holds, by the roster held: for a badge.
  Role roleOf(String memberId) => _roster.roleOf(memberId).clone();

  /// Whether this install may delete message [id]: its own, or the owner, or one who manages messages above its writer.
  bool mayDelete(String id) {
    final m = _byId[id] ?? _held[id]?.message;
    return m != null && mayDeleteBy(_roster, _me, m.from);
  }

  /// Whether this install may hide message [id] for review: as [mayDelete], never its own.
  bool mayHide(String id) {
    final m = _byId[id] ?? _held[id]?.message;
    return m != null && mayHideBy(_roster, _me, m.from);
  }

  /// Whether this install may time [memberId] out: the owner, or one above them who may mute others.
  bool mayTimeout(String memberId) => mayTimeoutBy(_roster, _me, memberId);

  /// Whether this install may put [memberId] out ([kick]): one above them who may remove members, and in a members-only
  /// space one who may change the member list too.
  bool mayRemove(String memberId) {
    if (!mayRemoveBy(_roster, _me, memberId)) return false;
    final mo = _mo;
    return mo == null || mo.st.mayManage(_me);
  }

  /// Whether this install may ban [memberId]: the owner, or one above them who may ban.
  bool mayBan(String memberId) =>
      mayBanBy(_roster, _me, memberId) && (_roster.isOwner(_me) || !_roster.isBanned(_me));

  /// Whether this install may give [memberId] role [role] ([setRole]): the owner, or an admin; admin only the owner
  /// gives. Nobody changes the owner's.
  bool maySetRole(String memberId, String role) => maySetRoleBy(_roster, _me, memberId, role);

  /// The roles this install may give [memberId], highest first.
  List<Role> assignableRoles(String memberId) {
    final all = _roster.roles.isNotEmpty ? _roster.roles : Role.defaultsFor(space.kind);
    final may = [for (final (i, x) in all.indexed) if (maySetRole(memberId, x.id)) (i, x)]
      ..sort((a, b) => a.$2.rank != b.$2.rank ? b.$2.rank - a.$2.rank : a.$1 - b.$1);
    return [for (final (_, x) in may) x.clone()];
  }

  /// Puts [memberId] out now; they may be invited again, or ask again. In a space open to anyone with its link they are
  /// put out of the room; in a members-only space they are taken off the member list too, so only the owner and the
  /// list's admins may. Answers whether they are off the list (false in a space with none).
  KickResult kick(String memberId) {
    if (!mayRemoveBy(_roster, _me, memberId)) throw const NotAllowed("you can't remove them");
    final mo = _mo;
    if (mo != null && !mo.st.mayManage(_me)) {
      throw const NotAllowed("only the owner and the list's admins remove members");
    }
    final off = _offTheList(memberId);
    _saySigned('kick', {'to': memberId});
    return KickResult(off == true);
  }

  /// Everyone banned here: by the roster, and by `ban` packets that count. Sorted.
  List<String> get banned => ({..._roster.banned, ..._roster.alsoBanned}.toList()..sort());

  /// Hides message [id] for review, for everyone but its writer, until it is shown again ([unhide]).
  void hide(String id) {
    final m = _byId[id] ?? _held[id]?.message;
    if (m == null) throw ArgumentError('no such message');
    if (!mayHideBy(_roster, _me, m.from)) throw const NotAllowed("you can't hide that message");
    _sayHide(m, true);
  }

  /// Shows message [id] again after [hide]. The automod may still hold it.
  void unhide(String id) {
    final m = _byId[id] ?? _held[id]?.message;
    if (m == null) throw ArgumentError('no such message');
    if (!mayHideBy(_roster, _me, m.from)) throw const NotAllowed("you can't hide that message");
    _sayHide(m, false);
  }

  void _sayHide(Message m, bool on) {
    // Later than every switch on it, so this one is the newest.
    var at = _now();
    for (final s in _hides.of(m.id)) {
      if (s.at + 1 > at) at = s.at + 1;
    }
    final packet = _saySigned('hide', {'id': m.id, 'on': on, 'at': at}, keep: true);
    _takeHide(HideSwitch(m.id, _me, on, at, packet));
  }

  /// The switch that hides [m] now, where one does.
  HideSwitch? _hiddenBy(Message m) {
    final s = _hides.current(_roster, m.id, m.from);
    return s != null && s.on ? s : null;
  }

  void _takeHide(HideSwitch s) {
    if (_hides.take(s)) _lookAgainHidden(s.id);
  }

  /// Looks again at whether message [id] is hidden: taken out of sight (what is under it waiting for it), or shown again.
  void _lookAgainHidden(String id) {
    final shown = _byId[id];
    final held = _held[id];
    final m = shown ?? held?.message;
    if (m == null) return;
    final h = _hiddenBy(m);
    if (m.from == _me) {
      // The writer's own: still shown to them, marked.
      final was = m.hidden != null;
      m.hidden = h == null ? null : (by: h.by, at: h.at);
      if (was != (h != null)) _emit(HiddenEvent(id, m.from, on: h != null, by: h?.by ?? _lastBy(_hides.of(id))));
      return;
    }
    if (shown != null && h != null) {
      // Replies under it wait for it, as under a held message: deepest first, so no placeholder is left.
      final under = [
        for (final x in _messages)
          if (_hangsFrom(x, id)) x
      ]..sort((a, b) => a.depth != b.depth ? b.depth - a.depth : _order(b, a));
      for (final x in under) {
        _drop(x.id);
        _wait(x.parent ?? x.thread!, x);
      }
      _drop(id);
      _hold(m, _hiddenVerdict);
      _emit(HiddenEvent(id, m.from, on: true, by: h.by));
    } else if (held != null) {
      final was = identical(held._verdict, _hiddenVerdict);
      final v = _verdict(m);
      if (v == null) {
        _release(id, h?.by ?? _lastBy(_hides.of(id)));
      } else {
        held._verdict = v;
        m.automod = v;
      }
      if (was != (h != null)) _emit(HiddenEvent(id, m.from, on: h != null, by: h?.by ?? _lastBy(_hides.of(id))));
    }
  }

  /// Whether [x] is under message [id] in its thread, at any depth.
  bool _hangsFrom(Message x, String id) {
    var p = x.parent ?? x.thread;
    for (var i = 0; p != null && i <= threadDepthMost; i++) {
      if (p == id) return true;
      final up = _byId[p];
      final gone = _gone[p];
      p = up != null ? (up.parent ?? up.thread) : (gone != null ? (gone.parent ?? gone.thread) : null);
    }
    return false;
  }

  /// Times [memberId] out until [until] (milliseconds since 1970, or [timeoutForever]): what they write, react or edit
  /// from now until then isn't taken, everywhere in the group or in one [channel] of it. In a channel, said through its
  /// group. Only the owner, and those above them who may mute others, can.
  void timeout(String memberId, {required int until, String? channel, String? reason}) {
    if (!mayTimeout(memberId)) throw const NotAllowed("you can't time them out");
    _sayTimeout(memberId, until, channel, reason);
  }

  /// Ends [memberId]'s timeout, everywhere or in [channel]. What they wrote while it lasted stays out.
  void endTimeout(String memberId, {String? channel}) {
    if (!mayTimeout(memberId)) throw const NotAllowed("you can't time them out");
    _sayTimeout(memberId, 0, channel, null);
  }

  /// [memberId]'s timeout now, where they have one: until when, and who said it. In [channel] (in a channel chat, its
  /// own by default), one of the whole group or of that channel.
  MemberTimeout? timedOut(String memberId, {String? channel}) =>
      _root._timeouts.at(_roster, memberId, channel ?? space.channelOf?.id, _now());

  void _sayTimeout(String to, int until, String? ch, String? reason) {
    final root = _root;
    if (ch != null && !(root._groupList?.channels.any((c) => c.id == ch) ?? false)) {
      throw ArgumentError('no such channel');
    }
    final newest = root._timeouts.newest(to, ch);
    final now = _now(), after = newest == null ? 0 : newest.at + 1;
    final at = now > after ? now : after;
    if (until != 0 && (until < 0 || until > timeoutForever || until <= at)) {
      throw ArgumentError('not a timeout: it ends after it starts');
    }
    final rs = reasonOf(reason);
    // `mb`, not `to`: a packet with a `to` is for that one reader alone.
    final fields = <String, Object?>{'mb': to, 'u': until, 'at': at, if (ch != null) 'ch': ch, if (rs != null) 'rs': rs};
    final packet = root._saySigned('tmo', fields, keep: true);
    root._takeTimeout(MemberTimeout(to, ch, until, at, _me, rs, packet));
  }

  /// The timeout that held [who] at time [at] here, where one did.
  MemberTimeout? _timedOutAt(String who, int at) => _root._timeouts.at(_roster, who, space.channelOf?.id, at);

  void _mustNotBeTimedOut() {
    final t = _timedOutAt(_me, _now());
    if (t == null) return;
    final until = t.until >= timeoutForever || t.until > 8640000000000000
        ? 'it is lifted'
        : DateTime.fromMillisecondsSinceEpoch(t.until, isUtc: true).toIso8601String();
    throw NotAllowed('you are timed out until $until');
  }

  /// In the group: keeps timeout [t], and looks again at what its member wrote, here and in every channel open.
  void _takeTimeout(MemberTimeout t) {
    if (!_timeouts.take(t)) return;
    for (final c in [this, ..._channelChats]) {
      c._lookAgainTimedOut(t.to);
      final ch = c.space.channelOf?.id;
      if (t.channel != null && t.channel != ch) continue;
      final now = _timeouts.at(c._roster, t.to, ch, _now());
      c._emit(TimeoutEvent(t.to, now?.until, ch));
    }
  }

  void _asideTimedOut(Message m) {
    _timedAside
      ..remove(m.id)
      ..[m.id] = m;
    while (_timedAside.length > timedOutAsideMost) {
      _timedAside.remove(_timedAside.keys.first);
    }
  }

  /// Takes out of sight what [to] wrote while timed out, deepest and latest first, and takes again what no timeout holds
  /// now.
  void _lookAgainTimedOut(String to) {
    final out = [
      for (final x in [..._messages, for (final h in _held.values) h.message])
        if (x.from == to && _timedOutAt(to, x.at) != null) x,
    ]..sort((a, b) => a.depth != b.depth ? b.depth - a.depth : _order(b, a));
    for (final x in out) {
      _drop(x.id);
      x.automod = null;
      _asideTimedOut(x);
    }
    final back = [
      for (final x in _timedAside.values)
        if (x.from == to && _timedOutAt(to, x.at) == null) x,
    ]..sort((a, b) => a.depth != b.depth ? a.depth - b.depth : _order(a, b));
    for (final x in back) {
      _timedAside.remove(x.id);
      _take(x);
    }
  }

  void _sayBan(String to, bool on, String? reason) {
    final root = _root;
    final newest = root._bans.newest(to);
    final now = _now(), after = newest == null ? 0 : newest.at + 1;
    final at = now > after ? now : after;
    final rs = reasonOf(reason);
    final fields = <String, Object?>{'mb': to, 'on': on, 'at': at, if (rs != null) 'rs': rs};
    final packet = root._saySigned('ban', fields, keep: true);
    root._takeBan(BanSwitch(to, on, at, _me, rs, packet));
  }

  /// In the group: keeps `ban` packet [b], and bans by it whoever it bans now.
  void _takeBan(BanSwitch b) {
    if (_bans.take(b)) _applyBans();
  }

  /// In the group: who the `ban` packets ban by the roster held, here and in every channel open.
  void _applyBans() {
    final now = _bans.banned(_roster);
    final was = _roster.alsoBanned;
    for (final c in [this, ..._channelChats]) {
      c._roster.alsoBanned = {...now};
    }
    for (final id in now) {
      if (!was.contains(id)) _emit(BannedEvent(id, on: true));
    }
    for (final id in was) {
      if (!now.contains(id)) _emit(BannedEvent(id, on: false));
    }
  }

  /// The keys (66 hex) reports here go to: the newest list the owner or an admin said ([setReportKeys]), else the
  /// owner's key. Empty in a space with no owner.
  List<String> get reportKeys {
    final root = _root;
    final l = root._reportKeysBook.current(root._roster);
    return l != null ? [...l.keys] : [if (space.owner.isNotEmpty) space.owner];
  }

  /// Says, signed, where reports here go: [reportKeysMost] keys at most. Only the owner and admins can.
  void setReportKeys(List<String> keys) {
    final root = _root;
    if (!maySetReportKeysBy(_roster, _me)) throw const NotAllowed('only the owner and admins say where reports go');
    final list = reportKeysOf(keys);
    if (list == null) throw ArgumentError('not a list of report keys: $reportKeysMost public keys at most, each once');
    final held = root._reportKeysBook.current(root._roster);
    final now = _now(), after = held == null ? 0 : held.at + 1;
    final at = now > after ? now : after;
    final packet = root._saySigned('rkeys', {'ks': list, 'at': at}, keep: true);
    root._reportKeysBook.take(ReportKeys(list, at, _me, packet));
  }

  /// Reports a message or a member to those reports here go to ([reportKeys]), sealed to each, so nobody else reads it.
  /// A message's report carries what it said, signed by its writer ([reportEvidence]). [reason] is one of
  /// [reportReasons]. [reportsPerMinute] a minute at most.
  Future<void> report(ReportTarget target, {required String reason, String? note}) async {
    final keys = reportKeys.where((k) => k != hub.keys.publicHex).toList();
    if (keys.isEmpty) throw StateError('no one takes reports here');
    if (!reportReasons.contains(reason)) throw ArgumentError('not a reason: one of ${reportReasons.join(', ')}');
    String? ev;
    final Map<String, Object?> tg;
    final message = target.message;
    if (message != null) {
      final m = _byId[message] ?? _held[message]?.message;
      if (m == null) throw ArgumentError('no such message');
      ev = evidenceOf(m);
      tg = {'m': message};
    } else {
      final member = target.member;
      if (member == null || !isId(member)) throw ArgumentError('no such member');
      tg = {'u': member};
    }
    final now = _now();
    _reportsSent = [for (final t in _reportsSent) if (now - t < 60000) t];
    if (_reportsSent.length >= reportsPerMinute) throw StateError('too many reports');
    _reportsSent.add(now);
    final nt = reasonOf(note, noteMost);
    final json = <String, Object?>{
      't': 'report',
      'rm': room,
      if (space.channelOf != null) 'ch': space.channelOf!.id,
      'tg': tg,
      'r': reason,
      if (nt != null) 'nt': nt,
      if (ev != null) 'ev': ev,
      'at': now,
    };
    for (final k in keys) {
      hub.sendTo(idOf(fromHex(k)), sealReport(hub.keys, k, json));
    }
  }

  /// What message [id] said, signed by its writer: its packet and latest edit, as a report carries it. Null where unsigned
  /// or not held.
  String? reportEvidence(String id) {
    final m = _byId[id] ?? _held[id]?.message;
    return m == null ? null : evidenceOf(m);
  }

  /// Checks a report's evidence for room [room]: who wrote the message, its id and its words. Null where it doesn't check
  /// out.
  static Evidence? verifyEvidence(String text, String room) => moderation.verifyEvidence(text, room);

  /// The reports that reached this install about this room, newest first: one for each reporter and target.
  List<Report> get reports {
    final all = [..._reportsHeard.values.indexed]
      ..sort((a, b) => a.$2.at != b.$2.at ? b.$2.at - a.$2.at : a.$1 - b.$1);
    return [for (final (_, r) in all) r];
  }

  void _takeReport(Report r) {
    final key = reportDedupeKey(r);
    if (_reportsHeard.containsKey(key)) return;
    _reportsHeard[key] = r;
    while (_reportsHeard.length > reportsKeptMost) {
      _reportsHeard.remove(_reportsHeard.keys.first);
    }
    _emit(ReportEvent(r));
  }

  /// [memberId]'s messages held here, newest first: [limit] at most, with what is held for review where [includeHeld],
  /// and in a group, across the group's room and its channels open here where [acrossChannels]. Only what this device
  /// holds: the hub keeps a room's newest packets.
  List<Message> messagesBy(String memberId, {int limit = 50, bool includeHeld = false, bool acrossChannels = false}) {
    final root = _root;
    final chats = acrossChannels ? [root, ...root._channelChats] : [this];
    final out = <Message>[
      for (final c in chats) ...[
        for (final m in c._messages)
          if (m.from == memberId) m,
        if (includeHeld)
          for (final h in c._held.values)
            if (h.message.from == memberId) h.message,
      ],
    ]..sort((a, b) => _order(b, a));
    return out.take(limit < 0 ? 0 : limit).toList();
  }

  /// Deprecated: [kick], which in a members-only space takes them off the list too. Puts [id] out now; they can come
  /// back.
  void remove(String id) {
    if (!mayRemoveBy(_roster, _me, id)) throw const NotAllowed("you can't remove them");
    _saySigned('kick', {'to': id});
  }

  /// Leaves the chat's room. A group closes its channels with it.
  Future<void> close() async {
    for (final c in [..._channelChats]) {
      await c.close();
    }
    _group?._channelChats.remove(this);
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
    // Replies under it stay, under a placeholder.
    if (_messages.any((x) => x.parent == id) || _held.values.any((h) => h.message.parent == id)) {
      _gone[id] = _Gone(id, m.thread, m.parent, m.depth, m.at);
      while (_gone.length > _goneMost) {
        _gone.remove(_gone.keys.first);
      }
    }
    _emit(DeletedEvent(id, m.from));
  }

  void _takeRoster(Roster r) {
    // Who may turn comments off may have changed: as they stood before it, to tell of a change.
    final switched = [for (final id in _switches.posts) (id, commentsOpen(id))];
    // Those `ban` packets ban, as found so far, until they are found again by this roster.
    if (_group == null) r.alsoBanned = {..._roster.alsoBanned};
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
    } else {
      if (gone) _emit(AutomodEvent(automod));
      if (_held.isNotEmpty) _lookAgain(r.by ?? '');
    }
    // Who may pin, and who may turn comments off, as this roster says.
    _pinsMayHaveChanged();
    for (final (id, was) in switched) {
      _lookAgainUnder(id, was);
    }
    // Who is banned by a `ban` packet, who may hide and who may time out, as this roster says.
    if (_group == null) _applyBans();
    for (final id in _hides.ids) {
      _lookAgainHidden(id);
    }
    for (final to in _root._timeouts.members()) {
      _lookAgainTimedOut(to);
    }
    // A group hands its roster to its channels.
    for (final c in [..._channelChats]) {
      if (r.replaces(c._roster)) c._takeRoster(r.clone());
    }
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
    if (_roster.isBanned(from)) return;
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
    if (signed && roster.isBanned(writer)) return;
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
        if (_timedOutAt(writer, at) != null) break;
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
        // In a channel, the group's: the group takes it and hands it to its channels.
        final to = _group ?? this;
        if (r != null && r.replaces(to._roster) && r.trustedIn(space.owner, space.rosterRoom)) to._takeRoster(r);
      case 'kick':
        // Only from whoever signed it, as the hub says: nobody hands a kick on, so one that comes from anyone else is an
        // old one said again.
        if (m['to'] == me && writer == sender && roster.can(writer, Perm.removeMembers) && roster.outranks(writer, me)) {
          // Put out: no more pushes of the space to this device.
          if (hub.info.push) {
            try {
              hub.sendJson(unregFrame(pushKeys.scope));
            } catch (_) {
              // closed
            }
          }
          _emit(RemovedEvent(banned: roster.isBanned(me)));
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
      case 'react':
        // Signed only: who reacted is never the relay's word.
        final id = m['id'], e = m['e'], on = m['on'], at = timeOf(m['at']);
        if (!signed || id is! String || id.isEmpty || id.runes.length > 64 || !isEmoji(e) || on is! bool) break;
        if (at == null || at > _now() + aheadMostMs) break;
        _takeReaction(_Reaction(id, writer, e as String, on, at, clear));
      case 'pins':
        // Signed only, as reactions: who pinned is never the relay's word.
        final ids = pinIdsOf(m['ids']), at = timeOf(m['at']);
        if (!signed || ids == null || at == null || at > _now() + aheadMostMs) break;
        _takePins(PinList(writer, ids, at, clear));
      case 'cmts':
        final id = m['id'], on = m['on'], at = timeOf(m['at']);
        if (!signed || !isMessageId(id) || on is! bool || at == null || at > _now() + aheadMostMs) break;
        _takeSwitch(CommentSwitch(id as String, writer, on, at, clear));
      case 'hide':
        // Signed only, as pins: who hid a message is never the relay's word.
        final id = m['id'], on = m['on'], at = timeOf(m['at']);
        if (!signed || !isMessageId(id) || on is! bool || at == null || at > _now() + aheadMostMs) break;
        _takeHide(HideSwitch(id as String, writer, on, at, clear));
      case 'tmo':
        final mb = m['mb'], at = timeOf(m['at']), until = timeOf(m['u']), ch = m['ch'];
        if (!signed || mb is! String || !isId(mb) || until == null || at == null || at > _now() + aheadMostMs) break;
        if (m.containsKey('ch') && !isChannelId(ch)) break;
        if (until != 0 && until <= at) break;
        // Said in the group's room, for every channel: one heard in a channel is the group's.
        _root._takeTimeout(MemberTimeout(mb, ch as String?, until, at, writer, reasonOf(m['rs']), clear));
      case 'ban':
        final mb = m['mb'], on = m['on'], at = timeOf(m['at']);
        if (!signed || mb is! String || !isId(mb) || on is! bool || at == null || at > _now() + aheadMostMs) break;
        _root._takeBan(BanSwitch(mb, on, at, writer, reasonOf(m['rs']), clear));
      case 'rkeys':
        final at = timeOf(m['at']), keys = reportKeysOf(m['ks']);
        if (!signed || keys == null || at == null || at > _now() + aheadMostMs) break;
        _root._reportKeysBook.take(ReportKeys(keys, at, writer, clear));
      case 'group':
        // A group's channels: the owner's, signed, in the group's own room.
        final va = versionOf(m), channels = channelsOf(m['ch']);
        if (!signed || _group != null || !roster.isOwner(writer) || va == null || channels == null) break;
        if (va.at > _now() + aheadMostMs) break;
        _takeGroupList(GroupList(va.v, va.at, channels, clear));
      case 'gprof':
        final va = versionOf(m);
        if (!signed || _group != null || !roster.isOwner(writer) || va == null || va.at > _now() + aheadMostMs) break;
        _takeProfile(HeldProfile(va.v, va.at, profileOf(m), clear));
      case 'marks':
        // Pin lists, comment switches, and a group's channels and profile handed on with a history: each read by its own
        // signature, whoever passes it.
        final list = m['p'];
        for (final p in list is List ? list.take(_answerMost) : const []) {
          if (p is! String) continue;
          final Object? inner;
          try {
            inner = readJson(p);
          } on FormatException {
            continue;
          }
          if (inner is Map<String, Object?> && _markKinds.contains(inner['t']) && inner.containsKey('sg')) {
            _readPacket(inner, p, sender);
          }
        }
      case 'reacts':
        // Reactions handed on with a history: each read by its own signature, whoever passes it.
        final list = m['r'];
        for (final p in list is List ? list.take(_answerMost) : const []) {
          if (p is! String) continue;
          final Object? inner;
          try {
            inner = readJson(p);
          } on FormatException {
            continue;
          }
          if (inner is Map<String, Object?> && inner['t'] == 'react' && inner.containsKey('sg')) {
            _readPacket(inner, p, sender);
          }
        }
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
      // And their reactions, each its latest packet: an older build passes over `reacts` too.
      final reactions = [
        for (final id in ids) ...[for (final k in _reactionsOf[id] ?? const <String>{}) _reactions[k]!.packet],
      ];
      for (var i = 0; i < reactions.length; i += _reactionsLot) {
        final end = i + _reactionsLot < reactions.length ? i + _reactionsLot : reactions.length;
        _say({'t': 'reacts', 'to': from, 'r': reactions.sublist(i, end)}, to: from);
      }
      // And the pin list that counts, a group's channels and profile, and the comment switches on what was handed on:
      // `marks`, passed over by older builds.
      final marks = [
        if (_pinBook.current(roster) case final l?) l.packet,
        if (_groupList case final l?) l.packet,
        if (_profile case final p?) p.packet,
        for (final id in ids) ...[for (final s in _switches.of(id)) s.packet],
        // Hide switches on what was handed on; and, in the group's room, timeouts, bans and where reports go.
        for (final id in ids) ...[for (final s in _hides.of(id)) s.packet],
        if (_group == null) ...[
          for (final t in _timeouts.all()) t.packet,
          for (final b in _bans.all()) b.packet,
          if (_reportKeysBook.current(roster) case final l?) l.packet,
        ],
      ];
      for (var i = 0; i < marks.length; i += _marksLot) {
        final end = i + _marksLot < marks.length ? i + _marksLot : marks.length;
        _say({'t': 'marks', 'to': from, 'p': marks.sublist(i, end)}, to: from);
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
    r.isOwner(id) || (!r.isBanned(id) && (r.can(id, Perm.manageMessages) || r.canManage(id) || r.roleOf(id).rank >= 20));
