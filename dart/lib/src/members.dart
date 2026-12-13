/// Members-only spaces (`PROTOCOL.md`, "Members-only spaces"): a signed member list, keys that change with every
/// removal (epochs), each handed to each member alone, and a history policy that says which old epochs a newcomer is
/// given. As `js/src/members.ts`, byte for byte (`vectors/members.json`).
///
/// - Every packet in a members-only room is `epoch (4 bytes, big-endian) ‖ sealed` ([sealFrame]). Epoch 0 is sealed
///   with the space's own key and carries only the list, its pages and key boxes; every other epoch has a random key.
/// - A box ([sealBox]) gives one member one epoch's key, sealed under a key only its issuer and that member can make.
/// - The list is signed by the owner or an admin it names (`a`, each with the owner's grant), so a relay checks it
///   without the roster: [MemberList.replaces], [MemberList.admits].
library;

import 'dart:convert';
import 'dart:typed_data';

import 'crypto.dart';
import 'json.dart';
import 'roster.dart';
import 'space.dart' show sortedMap;
import 'text.dart';

/// The most members a list holds.
const membersMost = 20000;

/// Members in one page of a list.
const pageMost = 400;

/// The most removed in one update.
const outMost = 1000;

/// The most days a `lastDays` policy reaches back.
const daysMost = 36500;

/// A day, in milliseconds.
const dayMs = 86400000;

/// Boxes in one `mkeys` packet.
const boxesAtOnce = 200;

/// The most boxes in an invite: the newest.
const inviteBoxesMost = 200;

/// Which old epochs a newcomer is given: every one ([HistoryPolicy.all]), none before they joined
/// ([HistoryPolicy.fromJoin]), or also those that ended less than [days] days before they joined
/// ([HistoryPolicy.lastDays]).
final class HistoryPolicy {
  const HistoryPolicy._(this.kind, [this.days]);

  /// Every epoch.
  static const all = HistoryPolicy._('all');

  /// None before they joined.
  static const fromJoin = HistoryPolicy._('fromJoin');

  /// Those of the last [days] days (1 to [daysMost]) before they joined, and every one after.
  factory HistoryPolicy.lastDays(int days) {
    if (days < 1 || days > daysMost) {
      throw ArgumentError('a history policy is all, fromJoin, or lastDays of 1 to $daysMost days');
    }
    return HistoryPolicy._('lastDays', days);
  }

  /// `all`, `fromJoin` or `lastDays`.
  final String kind;
  final int? days;

  @override
  bool operator ==(Object other) => other is HistoryPolicy && other.kind == kind && other.days == days;

  @override
  int get hashCode => Object.hash(kind, days);

  @override
  String toString() => days == null ? kind : '$kind($days)';
}

/// A member: their public key (66 hex), their name, the epoch they joined in and when (ms).
final class Member {
  const Member({required this.key, required this.id, required this.joinEpoch, required this.joinedAt});

  final String key;
  final String id;
  final int joinEpoch;
  final int joinedAt;

  /// As a list's pages say it: `[key, joinEpoch, joinedAt]`.
  List<Object> get entry => [key, joinEpoch, joinedAt];

  /// A member from a page's entry; null where it isn't one.
  static Member? of(Object? e) {
    if (e is! List || e.length != 3) return null;
    final k = e[0];
    if (k is! String || !_isKey(k)) return null;
    final j = intIn(e[1], 1, versionMost);
    final at = timeOf(e[2]);
    if (j == null || at == null) return null;
    return Member(key: k, id: idOf(fromHex(k)), joinEpoch: j, joinedAt: at);
  }

  @override
  bool operator ==(Object other) =>
      other is Member && other.key == key && other.joinEpoch == joinEpoch && other.joinedAt == joinedAt;

  @override
  int get hashCode => Object.hash(key, joinEpoch, joinedAt);
}

/// An epoch's key and when it began.
final class EpochKey {
  const EpochKey(this.key, this.at);
  final Uint8List key;
  final int at;
}

bool _isKey(String s) => isHex(s, 66) && (s.startsWith('02') || s.startsWith('03'));

String _ownerId(String owner) {
  try {
    return owner.isEmpty ? '' : idOf(fromHex(owner));
  } on FormatException {
    return '';
  }
}

bool _byKey(String key, List<int> message, String sig) {
  try {
    return verify(fromHex(key), message, fromHex(sig));
  } on FormatException {
    return false;
  }
}

/// The 16 bytes a members-only chat room is made from, as hex.
String membersBase(String seed) => toHex(derive(fromHex(seed), 'hangout room').sublist(0, 16));

/// A members-only space's chat room, bound to its owner: `sha256("ghost-members|" ‖ base ‖ owner)`, its first 16 bytes.
String membersRoom(String base, String owner) =>
    toHex(sha256([...utf8.encode('ghost-members|'), ...fromHex(base), ...fromHex(owner)]).sublist(0, 16));

/// The members in the order a list holds them: by key.
List<Member> sortMembers(Iterable<Member> ms) => [...ms]..sort((a, b) => a.key.compareTo(b.key));

/// What a list's `d` is: the SHA-256 of all its entries, sorted by key, as one JSON array.
String membersDigest(Iterable<Member> ms) =>
    toHex(sha256(utf8.encode(jsonEncode([for (final m in sortMembers(ms)) m.entry]))));

/// The epochs a member is owed (`epochs`: every epoch's number and start), as [policy] says; an admin, every one.
List<int> owedEpochs(HistoryPolicy policy, int joinEpoch, int joinedAt, Iterable<(int, int)> epochs,
    {bool manager = false}) {
  final s = [
    for (final x in epochs)
      if (x.$1 > 0) x
  ]..sort((a, b) => a.$1.compareTo(b.$1));
  final out = <int>[];
  for (var i = 0; i < s.length; i++) {
    final e = s[i].$1;
    final end = i + 1 < s.length ? s[i + 1].$2.toDouble() : double.infinity;
    final owed = manager ||
        policy.kind == 'all' ||
        e >= joinEpoch ||
        (policy.kind == 'lastDays' && end > joinedAt - policy.days! * dayMs);
    if (owed) out.add(e);
  }
  return out;
}

/// A members-only space's member list, signed.
final class MemberList {
  MemberList._(this.room, this.version, this.epoch, this.epochAt, this.policy, this.count, this.digest, this.out,
      this.admins, this.by, this.byKey, this.sig);

  final String room;
  final int version;

  /// The current key epoch, and when it began.
  final int epoch;
  final int epochAt;
  final HistoryPolicy policy;
  final int count;
  final String digest;

  /// Who this update removed.
  final List<String> out;

  /// Who besides the owner may sign the list: id → the owner's grant ([Roster.grantMessageIn]).
  final Map<String, String> admins;
  final String by;
  final String byKey;
  final String sig;

  Map<String, Object?> _body() => {
        'rm': room,
        'v': version,
        'ke': epoch,
        'ka': epochAt,
        'h': policy.kind,
        if (policy.days != null) 'hd': policy.days,
        'n': count,
        'd': digest,
        'out': out,
        'a': sortedMap(admins),
        'by': by,
        'k': byKey,
      };

  /// What is signed: `ghost-hangout members v1|` and the list's JSON, its signer in it.
  Uint8List signedBytes() => utf8Bytes('ghost-hangout members v1|${jsonEncode(_body())}');

  /// As said.
  Map<String, Object?> toJson() => {..._body(), 's': sig};

  /// A list of these members, signed by [keys].
  static MemberList sign(Keys keys,
      {required String room,
      required int version,
      required int epoch,
      required int epochAt,
      required HistoryPolicy policy,
      required Iterable<Member> members,
      Iterable<String> out = const [],
      Map<String, String> admins = const {}}) {
    final ms = [...members];
    final unsigned = MemberList._(room, version, epoch, epochAt, policy, ms.length, membersDigest(ms),
        ({...out}.toList()..sort()), sortedMap(admins), keys.id, keys.publicHex, '');
    return MemberList._(room, version, epoch, epochAt, policy, ms.length, unsigned.digest, unsigned.out,
        unsigned.admins, unsigned.by, unsigned.byKey, toHex(keys.sign(unsigned.signedBytes())));
  }

  static const _known = {'rm', 'v', 'ke', 'ka', 'h', 'hd', 'n', 'd', 'out', 'a', 'by', 'k', 's'};

  /// A list from its JSON, read strictly: every field there and in range, nothing else. Null where it isn't one.
  static MemberList? fromJson(Object? o) {
    if (o is! Map<String, Object?> || o.keys.any((k) => !_known.contains(k))) return null;
    final rm = o['rm'];
    final version = intIn(o['v'], 1, timeMost);
    final epoch = intIn(o['ke'], 1, versionMost);
    final epochAt = timeOf(o['ka']);
    final count = intIn(o['n'], 0, membersMost);
    if (rm is! String || !isHex(rm, 32) || version == null || epoch == null || epochAt == null || count == null) {
      return null;
    }
    final HistoryPolicy policy;
    switch (o['h']) {
      case 'all' when !o.containsKey('hd'):
        policy = HistoryPolicy.all;
      case 'fromJoin' when !o.containsKey('hd'):
        policy = HistoryPolicy.fromJoin;
      case 'lastDays':
        final d = intIn(o['hd'], 1, daysMost);
        if (d == null) return null;
        policy = HistoryPolicy.lastDays(d);
      default:
        return null;
    }
    final d = o['d'], by = o['by'], k = o['k'], s = o['s'], out = o['out'], a = o['a'];
    if (d is! String || !isHex(d, 64) || by is! String || !isId(by) || k is! String || !_isKey(k)) return null;
    if (s is! String || !isHex(s, 128) || out is! List || out.length > outMost) return null;
    final ids = <String>[];
    for (final x in out) {
      if (x is! String || !isId(x) || (ids.isNotEmpty && ids.last.compareTo(x) >= 0)) return null;
      ids.add(x);
    }
    if (a is! Map<String, Object?>) return null;
    final admins = <String, String>{};
    for (final e in a.entries) {
      final g = e.value;
      if (!isId(e.key) || g is! String || !isHex(g, 128)) return null;
      admins[e.key] = g;
    }
    return MemberList._(rm, version, epoch, epochAt, policy, count, d, ids, sortedMap(admins), by, k, s);
  }

  /// Whether [id] may sign the list: the owner (key [owner]), or an admin it names with the owner's grant.
  bool mayManage(String id, String owner) {
    if (_ownerId(owner) == id) return true;
    final g = admins[id];
    return g != null && _byKey(owner, Roster.grantMessageIn(owner, room, id), g);
  }

  /// Whether the list checks out by itself for the space owned by [owner] whose chat room is [chatRoom].
  bool signedIn(String owner, String chatRoom) {
    if (room != chatRoom || !_isKey(owner)) return false;
    if (idOf(fromHex(byKey)) != by || !_byKey(byKey, signedBytes(), sig)) return false;
    for (final e in admins.entries) {
      if (!_byKey(owner, Roster.grantMessageIn(owner, room, e.key), e.value)) return false;
    }
    return mayManage(by, owner);
  }

  /// Whether a reader (or the relay) holding [held] takes this list in its place (`PROTOCOL.md`).
  bool replaces(MemberList? held, String owner, String chatRoom) {
    if (!signedIn(owner, chatRoom)) return false;
    if (held == null) return true;
    if (version <= held.version || epoch < held.epoch) return false;
    if (_ownerId(owner) == by) return true;
    return held.mayManage(by, owner) && _sameAdmins(admins, held.admins) && version <= versionMost;
  }

  /// Whether the relay lets [id] into the room: the owner, or one of [members].
  static bool admits(String id, String owner, Set<String> members) => _ownerId(owner) == id || members.contains(id);

  /// The list's pages for these members, each `{v, d, p, m}`.
  List<Map<String, Object?>> pages(Iterable<Member> members) {
    final all = [for (final m in sortMembers(members)) m.entry];
    return [
      for (var i = 0; i * pageMost < all.length; i++)
        {
          'v': version,
          'd': digest,
          'p': i,
          'm': all.sublist(i * pageMost, (i + 1) * pageMost > all.length ? all.length : (i + 1) * pageMost),
        },
    ];
  }

  /// How many pages it has.
  int get pageCount => (count + pageMost - 1) ~/ pageMost;

  /// The members from all of its pages; null until every one is here and they are this list's.
  List<Member>? membersFrom(Map<int, List<Object?>> pages) {
    final out = <Member>[];
    for (var i = 0; i < pageCount; i++) {
      final p = pages[i];
      if (p == null) return null;
      for (final e in p) {
        final m = Member.of(e);
        if (m == null || (out.isNotEmpty && out.last.key.compareTo(m.key) >= 0)) return null;
        out.add(m);
      }
    }
    return out.length == count && membersDigest(out) == digest ? out : null;
  }
}

bool _sameAdmins(Map<String, String> a, Map<String, String> b) =>
    a.length == b.length && a.entries.every((e) => b[e.key] == e.value);

// --- boxes, frames and invites ---

/// The key a box for epoch [epoch] of [room] is sealed with, between [mine] and [theirs] (33 bytes).
Uint8List boxKey(Keys mine, List<int> theirs, String room, int epoch) =>
    derive(conversationKey(mine, theirs), 'members key|$room|$epoch');

/// Epoch [epoch]'s key and start, sealed by [issuer] for the member whose key is [member] (66 hex), as hex.
String sealBox(Keys issuer, String member, String room, int epoch, EpochKey k, [List<int>? nonce]) {
  final clear = Uint8List(40)..setAll(0, k.key);
  ByteData.sublistView(clear)
    ..setUint32(32, k.at ~/ 0x100000000)
    ..setUint32(36, k.at % 0x100000000);
  final key = boxKey(issuer, fromHex(member), room, epoch);
  return toHex(nonce == null ? seal(key, clear) : sealWithNonce(key, nonce, clear));
}

/// What a box from [issuer] (66 hex) for [me] holds; null where it isn't one for this room and epoch.
EpochKey? openBox(Keys me, String issuer, String room, int epoch, String box) {
  if (!isHex(box, 136) || !_isKey(issuer)) return null;
  final Uint8List? clear;
  try {
    clear = open(boxKey(me, fromHex(issuer), room, epoch), fromHex(box));
  } on Object {
    return null;
  }
  if (clear == null || clear.length != 40) return null;
  final v = ByteData.sublistView(clear);
  final at = v.getUint32(32) * 0x100000000 + v.getUint32(36);
  return timeOf(at) == null ? null : EpochKey(Uint8List.fromList(clear.sublist(0, 32)), at);
}

/// [clear] as said in a members-only room under [epoch], whose key is [key]: the epoch's 4 bytes, then sealed.
Uint8List sealFrame(int epoch, List<int> key, List<int> clear, [List<int>? nonce]) {
  final head = Uint8List(4);
  ByteData.sublistView(head).setUint32(0, epoch);
  return concatBytes([head, nonce == null ? seal(key, clear) : sealWithNonce(key, nonce, clear)]);
}

/// The epoch a frame says it is sealed under; null where it is too short to be one.
int? frameEpoch(List<int> payload) =>
    payload.length < 4 + 12 + 16 ? null : ByteData.sublistView(Uint8List.fromList(payload.sublist(0, 4))).getUint32(0);

/// What a frame holds, opened with its epoch's key; null where it doesn't open.
Uint8List? openFrame(List<int> key, List<int> payload) =>
    payload.length < 4 + 12 + 16 ? null : open(key, payload.sublist(4));

/// The key an invite from [mine] to [theirs] is sealed with.
Uint8List inviteKey(Keys mine, List<int> theirs) => derive(conversationKey(mine, theirs), 'members invite');

/// An invite: the inviter's key (33 bytes), then [json] sealed to [to] (66 hex).
Uint8List sealInvite(Keys from, String to, Map<String, Object?> json) =>
    concatBytes([from.public, seal(inviteKey(from, fromHex(to)), utf8Bytes(jsonEncode(json)))]);

/// An invite's JSON and who sealed it (their key), where [payload] is one for [me] from [from].
({Map<String, Object?> json, String by})? openInvite(Keys me, String from, List<int> payload) {
  if (payload.length < 33 + 28) return null;
  final by = Uint8List.fromList(payload.sublist(0, 33));
  if (!_isKey(toHex(by)) || idOf(by) != from) return null;
  try {
    final clear = open(inviteKey(me, by), payload.sublist(33));
    if (clear == null) return null;
    final v = readJson(utf8.decode(clear));
    return v is Map<String, Object?> ? (json: v, by: toHex(by)) : null;
  } on Object {
    return null;
  }
}

// --- what a member holds ---

/// What one install holds of a members-only space: the list believed, its members where all its pages have come, and
/// the epoch keys it was given. Keep it between runs ([toJson]): **it holds keys; keep it as safe as the install's own
/// key.**
final class MembersState {
  MembersState(this.owner, this.room);

  final String owner;
  final String room;
  MemberList? list;

  /// The list's members, by id, once all its pages are here and check out.
  Map<String, Member>? members;
  final keys = <int, EpochKey>{};
  final _pages = <int, List<Object?>>{};

  /// The newest epoch whose key is held; 0 where none is.
  int get newestKey => keys.keys.fold(0, (a, b) => b > a ? b : a);

  /// Takes [l] where it replaces the one held. Answers whether it did.
  bool takeList(MemberList l) {
    if (!l.replaces(list, owner, room)) return false;
    final same = list?.digest == l.digest;
    if (!same) {
      _pages.clear();
      members = l.count == 0 ? {} : null;
    }
    list = l;
    return true;
  }

  /// Takes a page of the list held. Answers whether the members are all here now (and were not before).
  bool takePage(Map<String, Object?> p) {
    final l = list;
    final m = p['m'];
    if (l == null || members != null || p['v'] != l.version || p['d'] != l.digest || m is! List) return false;
    final i = intIn(p['p'], 0, l.pageCount - 1);
    if (i == null || m.length > pageMost) return false;
    _pages[i] = m;
    final ms = l.membersFrom(_pages);
    if (ms == null) return false;
    members = {for (final x in ms) x.id: x};
    _pages.clear();
    return true;
  }

  /// Keeps what an update made: its new key, its list and members.
  void apply(MembersUpdate u) {
    final k = u.newKey;
    if (k != null) keys[k.$1] = k.$2;
    list = u.list;
    members = {for (final m in u.members) m.id: m};
    _pages.clear();
  }

  /// Whether [id] may sign the list held (the owner, before any list).
  bool mayManage(String id) => list?.mayManage(id, owner) ?? _ownerId(owner) == id;

  /// Whether [id] is let in (the owner, or a member); null where the members aren't all here yet.
  bool? admits(String id) => _ownerId(owner) == id ? true : members?.containsKey(id);

  /// Every epoch whose key is held, with its start.
  List<(int, int)> epochs() => [for (final e in keys.entries) (e.key, e.value.at)];

  /// The members, sorted by key.
  List<Member>? get memberList => members == null ? null : sortMembers(members!.values);

  /// The state to keep: `{l, m, x}`.
  Map<String, Object?> toJson() => {
        'l': list?.toJson(),
        'm': memberList?.map((m) => m.entry).toList(),
        'x': [
          for (final e in (keys.keys.toList()..sort())) [e, toHex(keys[e]!.key), keys[e]!.at],
        ],
      };

  /// What [toJson] wrote, for the space owned by [owner] whose chat room is [room]; what doesn't check out is left out.
  static MembersState fromJson(Object? j, String owner, String room) {
    final s = MembersState(owner, room);
    if (j is! Map<String, Object?>) return s;
    final l = MemberList.fromJson(j['l']);
    final m = j['m'];
    if (l != null && s.takeList(l) && m is List) {
      final ms = m.map(Member.of).toList();
      if (ms.every((x) => x != null) && ms.length == l.count && membersDigest(ms.cast<Member>()) == l.digest) {
        s.members = {for (final x in ms.cast<Member>()) x.id: x};
      }
    }
    final x = j['x'];
    for (final e in x is List ? x : const []) {
      if (e is! List || e.length != 3) continue;
      final n = intIn(e[0], 1, versionMost);
      final k = e[1];
      final at = timeOf(e[2]);
      if (n != null && k is String && isHex(k, 64) && at != null) s.keys[n] = EpochKey(fromHex(k), at);
    }
    return s;
  }
}

/// One box: the member it is for, the epoch, and the box (hex).
typedef MemberBox = ({String id, int epoch, String box});

/// A list's update: the list, its members and pages, the boxes to hand out, who is new and who went.
final class MembersUpdate {
  MembersUpdate._(this.list, this.members, this.pages, this.issuer, this.boxes, this.added, this.removed, this.newKey);
  final MemberList list;
  final List<Member> members;
  final List<Map<String, Object?>> pages;
  final String issuer;
  final List<MemberBox> boxes;
  final List<Member> added;
  final List<String> removed;
  final (int, EpochKey)? newKey;
}

/// The next list, as [keys] (the owner, or an admin of the list) makes it from [state]: [add] are public keys (66
/// hex), [remove] ids. Removing anyone starts a new epoch, adding does where the policy is `fromJoin`, and [rotate]
/// always does. Changes nothing: [MembersState.apply].
MembersUpdate planUpdate(MembersState state, Keys keys, int now,
    {List<String> add = const [],
    List<String> remove = const [],
    HistoryPolicy? policy,
    bool rotate = false,
    Map<String, String>? admins}) {
  final owner = state.owner;
  final me = keys.id;
  final isOwner = _ownerId(owner) == me;
  final held = state.list;
  if (!state.mayManage(me)) {
    throw NotAllowed("only the owner and the list's admins change who is a member");
  }
  if (held != null && state.members == null) {
    throw StateError("the member list isn't all here yet: ask for it (members?) and try again");
  }
  final members = {...?state.members};
  final adding = {...add}.toList();
  final removing = {...remove};
  for (final k in adding) {
    if (!_isKey(k)) throw ArgumentError('not a public key: $k');
  }
  for (final id in removing) {
    if (!isId(id)) throw ArgumentError('not a name: $id');
    if (id == _ownerId(owner)) throw NotAllowed('the owner is always a member');
  }
  final out = [
    for (final id in removing)
      if (members.containsKey(id)) id
  ];
  if (out.length > outMost) throw ArgumentError('at most $outMost are removed in one update');
  for (final id in out) {
    members.remove(id);
  }
  final fresh = [
    for (final k in adding)
      if (!members.containsKey(idOf(fromHex(k))) && !removing.contains(idOf(fromHex(k)))) k,
  ];
  final p = policy ?? held?.policy ?? HistoryPolicy.all;
  final turns = held == null || out.isNotEmpty || rotate || (p.kind == 'fromJoin' && fresh.isNotEmpty);
  final epoch = turns ? (held?.epoch ?? 0) + 1 : held.epoch;
  if (epoch > versionMost) throw NotAllowed("the list's key epoch is at its ceiling");
  final newKey = turns ? (epoch, EpochKey(randomBytes(32), now)) : null;
  final epochAt = turns ? now : held.epochAt;
  final added = [for (final k in fresh) Member(key: k, id: idOf(fromHex(k)), joinEpoch: epoch, joinedAt: now)];
  for (final m in added) {
    members[m.id] = m;
  }
  if (members.length > membersMost) throw ArgumentError('a list holds $membersMost members at most');
  var a = held?.admins ?? const <String, String>{};
  if (admins != null) {
    if (!isOwner) throw NotAllowed('only the owner says who may change the member list');
    a = admins;
  }
  a = {
    for (final e in a.entries)
      if (members.containsKey(e.key)) e.key: e.value
  };
  final version = (held?.version ?? 0) + 1;
  if (!isOwner && version > versionMost) {
    throw NotAllowed("the list's version is at its ceiling: only the owner can go on");
  }
  final list = MemberList.sign(keys,
      room: state.room,
      version: version,
      epoch: epoch,
      epochAt: epochAt,
      policy: p,
      members: members.values,
      out: out,
      admins: a);
  final ring = {...state.keys};
  if (newKey != null) ring[newKey.$1] = newKey.$2;
  final epochs = [for (final e in ring.entries) (e.key, e.value.at)];
  final boxes = <MemberBox>[];
  void box(String memberKey, int e) =>
      boxes.add((id: idOf(fromHex(memberKey)), epoch: e, box: sealBox(keys, memberKey, state.room, e, ring[e]!)));
  if (newKey != null) {
    if (!isOwner) box(owner, epoch);
    for (final m in members.values) {
      if (m.id != me) box(m.key, epoch);
    }
  }
  for (final m in added) {
    if (m.id == me) continue;
    for (final e in owedEpochs(p, m.joinEpoch, m.joinedAt, epochs, manager: a.containsKey(m.id))) {
      if (newKey == null || e != epoch) box(m.key, e);
    }
  }
  return MembersUpdate._(
      list, members.values.toList(), list.pages(members.values), keys.publicHex, boxes, added, out, newKey);
}

/// The boxes [keys] owes [member] now, besides those in [have], as the held list's policy says.
List<MemberBox> boxesOwed(MembersState state, Keys keys, Member member, Set<int> have) {
  final l = state.list;
  if (l == null) return [];
  return [
    for (final e in owedEpochs(l.policy, member.joinEpoch, member.joinedAt, state.epochs(),
        manager: l.mayManage(member.id, state.owner)))
      if (!have.contains(e)) (id: member.id, epoch: e, box: sealBox(keys, member.key, state.room, e, state.keys[e]!)),
  ];
}
