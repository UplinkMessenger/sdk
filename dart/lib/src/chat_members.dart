// A members-only space's chat (members.dart): sealing under epoch keys, reading the list, its pages and boxes, asking
// for what is missing, and the admin's side. As js/src/chat.ts. A part of chat.dart, for the chat's own state.
part of 'chat.dart';

/// What is said in a members-only room under the seed's key (epoch 0), about the list. Nothing else is read there, and
/// none of these anywhere else.
const _memberKinds = {'members', 'mpage', 'mkeys', 'mkeys?', 'members?'};
const _stalledMost = 1000;
const _askAgain = Duration(seconds: 10);

/// What a chat holds of a members-only space.
final class _MembersChat {
  _MembersChat(this.st, [this.channel]);
  final MembersState st;

  /// In a channel of a members-only group, its id: its keys are made from the group's ([channelEpochKey]), and nothing
  /// is read under epoch 0, where the group's list is said in the group's room.
  final String? channel;
  bool relayChecks = false;
  final stalled = <(String, Uint8List)>[];
  Duration? askedKeys;
  Duration? askedList;
  final answered = <String, List<Duration>>{};

  /// Epoch [e]'s key here: the list's, or in a channel, made from its group's for this channel.
  EpochKey? keyOf(int e) {
    final k = st.keys[e];
    final ch = channel;
    return k == null || ch == null ? k : EpochKey(channelEpochKey(k.key, ch), k.at);
  }
}

/// A members-only space's list changed ([SpaceChatMembers.memberList]).
final class MembersEvent extends ChatEvent {
  const MembersEvent(this.list);
  final MemberList list;
}

/// A members-only space's push keys changed ([SpaceChat.pushKeys]): its members' key turned, or the first came. An app
/// that keeps them for a background push handler ([PushKeys.toJson]) keeps these now. Never said in a space that isn't
/// members-only, nor at open.
final class PushKeysEvent extends ChatEvent {
  const PushKeysEvent(this.keys);
  final PushKeys keys;
}

/// An invite to a members-only space ([readInvite]): open it with
/// `SpaceChat.open(hub, invite.space, name, members: invite.members)`.
final class Invite {
  Invite(this.space, this.from, this.fromKey, this.members);
  final Space space;

  /// Who sent it (their name), and their public key.
  final String from;
  final String fromKey;
  final MembersState members;
}

/// A members-only space's side of [SpaceChat]: the list, its keys, and the owner's and admins' changes to it.
extension SpaceChatMembers on SpaceChat {
  /// Whether the hub said it lets only the list's members into this room.
  bool get relayChecksMembers => _mo?.relayChecks ?? false;

  /// The member list believed; null in a space that isn't members-only, or before one has come.
  MemberList? get memberList => _mo?.st.list;

  /// The members, where the whole list is here.
  List<Member>? get members => _mo?.st.memberList;

  /// What this install holds of a members-only space, to keep between runs and pass back to [SpaceChat.open]
  /// ([MembersState.fromJson]). It holds the space's keys: keep it as safe as the install's own key.
  Map<String, Object?>? get membersState => _mo?.st.toJson();

  /// Lets in those whose public keys (66 hex) these are, as one signed update, and sends each an invite.
  MemberList addMembers(List<String> keys) => _updateMembers(add: keys);

  /// Lets in the one whose public key this is, and sends them an invite.
  MemberList addMember(String key) => addMembers([key]);

  /// Puts these (ids) out, as one signed update, and starts a new epoch whose key only those left are given.
  MemberList removeMembers(List<String> ids) => _updateMembers(remove: ids);

  /// Puts [id] out of a members-only space for good: they read nothing said from now on.
  MemberList removeMember(String id) => removeMembers([id]);

  /// Sets which old epochs whoever joins from now on is given.
  MemberList setHistoryPolicy(HistoryPolicy p) => _updateMembers(policy: p);

  /// Starts a new epoch, its key given to every member.
  MemberList rotateKeys() => _updateMembers(rotate: true);

  /// Starts a new epoch where the policy is `lastDays` and the current one began [every] (a day) or more ago, so what
  /// ends that many days before someone joins is given to nobody new. Answers whether it did.
  bool tick(int now, {int every = dayMs}) {
    final l = memberList;
    if (l == null || l.policy.kind != 'lastDays' || now - l.epochAt < every) return false;
    rotateKeys();
    return true;
  }

  MemberList _updateMembers(
      {List<String> add = const [], List<String> remove = const [], HistoryPolicy? policy, bool rotate = false}) {
    // A channel's list is its group's.
    final g = _group;
    if (g != null) return g._updateMembers(add: add, remove: remove, policy: policy, rotate: rotate);
    final mo = _mo;
    if (mo == null) throw StateError('not a members-only space');
    Map<String, String>? admins;
    if (_roster.isOwner(_me) && _roster.room != null) {
      // The owner names the list's admins: the roster's.
      admins = {
        for (final e in _roster.adminGrants.entries)
          if (_roster.canManage(e.key)) e.key: e.value,
      };
    }
    final u =
        planUpdate(mo.st, hub.keys, _now(), add: add, remove: remove, policy: policy, rotate: rotate, admins: admins);
    mo.st.apply(u);
    _sayList(u.list, u.pages);
    _sayBoxes(u.issuer, u.boxes);
    for (final m in u.added) {
      _invite(m, u);
    }
    if (u.newKey != null) {
      _followPushKey();
      // A channel's keys are made from its group's: they turned too.
      for (final c in [..._channelChats]) {
        c._followPushKey();
      }
    }
    _emit(MembersEvent(u.list));
    return u.list;
  }

  /// Says the list (kept) and its pages, and gives both to a hub that checks.
  void _sayList(MemberList l, List<Map<String, Object?>> pages, [String? to]) {
    _say({'t': 'members', if (to != null) 'to': to, 'l': l.toJson()}, keep: to == null, to: to);
    for (final p in pages) {
      _say({'t': 'mpage', if (to != null) 'to': to, ...p}, to: to);
    }
    if (to == null && relayChecksMembers) {
      hub.sendJson({'members': room, 'l': l.toJson()});
      for (final p in pages) {
        hub.sendJson({'members': room, 'p': p});
      }
    }
  }

  /// Says boxes a lot at a time: kept where there are few.
  void _sayBoxes(String issuer, List<MemberBox> boxes, [String? to]) {
    final lots = (boxes.length + boxesAtOnce - 1) ~/ boxesAtOnce;
    for (var i = 0; i < lots; i++) {
      final lot = boxes.skip(i * boxesAtOnce).take(boxesAtOnce);
      _say({
        't': 'mkeys',
        if (to != null) 'to': to,
        'k': issuer,
        'x': [
          for (final b in lot) [b.id, b.epoch, b.box]
        ],
      }, keep: to == null && lots <= 2, to: to);
    }
  }

  /// Sends [m] an invite: the space, the list, their newest boxes.
  void _invite(Member m, MembersUpdate u) {
    final mine = [
      for (final b in u.boxes)
        if (b.id == m.id) b
    ]..sort((a, b) => b.epoch.compareTo(a.epoch));
    final j = {
      't': 'invite',
      'sp': space.toInviteJson(),
      'l': u.list.toJson(),
      'x': [
        for (final b in mine.take(inviteBoxesMost)) [b.epoch, b.box]
      ],
    };
    try {
      hub.sendTo(m.id, sealInvite(hub.keys, m.key, j));
    } on HubException {
      // closed: they are on the list, and ask for their keys when they come
    }
  }

  /// Asks for what is missing: the whole list, and keys of epochs not held.
  void _askMembers() {
    final mo = _mo;
    if (mo == null || mo.channel != null) return;
    if (mo.st.members == null) _askList();
    final l = mo.st.list;
    if (l == null || mo.st.newestKey < l.epoch) _askKeys();
  }

  void _askKeys({bool now = false}) {
    // A channel's keys are its group's: asked for there.
    final g = _group;
    if (g != null) return g._askKeys(now: now);
    final mo = _mo!;
    final t = _clock.elapsed;
    final asked = mo.askedKeys;
    if (!now && asked != null && t - asked < _askAgain) return;
    mo.askedKeys = t;
    _sayQuietly({
      't': 'mkeys?',
      'h': mo.st.keys.keys.toList()..sort(),
    });
  }

  void _askList() {
    final mo = _mo!;
    final t = _clock.elapsed;
    final asked = mo.askedList;
    if (asked != null && t - asked < _askAgain) return;
    mo.askedList = t;
    _sayQuietly({'t': 'members?'});
  }

  void _sayQuietly(Map<String, Object?> what, {String? to}) {
    try {
      _say(what, to: to);
    } on HubException {
      // closed
    }
  }

  void _removedFromList() {
    // Put out: no more pushes of the space to this device.
    if (hub.info.push) {
      try {
        hub.sendJson(unregFrame(pushKeys.scope));
      } catch (_) {
        // closed
      }
    }
    // Out of the group, out of every channel of it.
    for (final c in [..._channelChats]) {
      c._removedFromList();
    }
    _emit(RemovedEvent(banned: _roster.banned.contains(_me)));
    close();
  }

  /// Keys came: what waited for them is read, here and in every channel open from here, and, where they are the first,
  /// this install greets and asks for what it missed.
  void _tookKeys(bool first) {
    final mo = _mo;
    if (mo == null) return;
    _followPushKey();
    final lot = [...mo.stalled];
    mo.stalled.clear();
    for (final (f, p) in lot) {
      _heard(f, p);
    }
    for (final c in [..._channelChats]) {
      c._tookKeys(first);
    }
    if (first) {
      _greet(null, ask: true);
      _askSync();
    }
  }

  /// Whether the list held says this install is out.
  bool _outOfList(_MembersChat mo) {
    final l = mo.st.list;
    if (l == null) return false;
    final a = mo.st.admits(_me);
    if (a == true) return false;
    return l.out.contains(_me) || a != null;
  }

  /// As [SpaceChat._mayAnswer], for asking for keys or the list.
  bool _mayAnswerMembers(_MembersChat mo, String asker) {
    final now = _clock.elapsed;
    if (!mo.answered.containsKey(asker) && mo.answered.length >= presentMost) return false;
    final times = (mo.answered[asker] ??= [])..removeWhere((t) => now - t >= _answersIn);
    if (times.length >= _answersMost) return false;
    times.add(now);
    return true;
  }

  /// `clear` sealed for the room: about the list under the seed's key, anything else under the newest epoch held.
  Uint8List _sealMembers(_MembersChat mo, List<int> clear, bool about) {
    if (about) return sealFrame(0, space.key, clear);
    final e = mo.st.newestKey;
    if (e == 0) throw const NotAllowed('this install holds no key of this members-only space yet');
    // A list naming a newer epoch has come, its key not yet: what is said now would be read by whoever it removed.
    final l = mo.st.list;
    if (l != null && e < l.epoch) throw const NotAllowed("this install holds no key of the space's newest epoch yet");
    return sealFrame(e, mo.keyOf(e)!.key, clear);
  }

  /// A frame's epoch and what it holds; where its epoch's key isn't here, keeps it and asks for keys.
  (int, Uint8List?) _openMembers(_MembersChat mo, String from, Uint8List payload) {
    final e = frameEpoch(payload);
    if (e == null) return (-1, null);
    // In a channel, nothing: what is about the list is said in the group's room.
    if (e == 0) return (0, mo.channel != null ? null : openFrame(space.key, payload));
    final k = mo.keyOf(e);
    if (k != null) return (e, openFrame(k.key, payload));
    mo.stalled.add((from, payload));
    if (mo.stalled.length > _stalledMost) mo.stalled.removeAt(0);
    _askKeys();
    return (e, null);
  }

  /// Reads what is said about the list (under the seed's key).
  void _readMembers(_MembersChat mo, Map<String, Object?> m, String from) {
    final st = mo.st;
    switch (m['t']) {
      case 'members':
        final l = MemberList.fromJson(m['l']);
        if (l == null || !st.takeList(l)) return;
        if (_outOfList(mo)) return _removedFromList();
        _emit(MembersEvent(l));
        _askMembers();
      case 'mpage':
        if (st.takePage(m) && _outOfList(mo)) _removedFromList();
      case 'mkeys':
        final issuer = m['k'];
        final x = m['x'];
        if (issuer is! String || !_isKey(issuer) || x is! List || !st.mayManage(idOf(fromHex(issuer)))) return;
        final first = st.newestKey == 0;
        var took = false;
        for (final e in x.take(boxesAtOnce)) {
          if (e is! List || e.length != 3 || e[0] != _me) continue;
          final n = intIn(e[1], 1, versionMost);
          final b = e[2];
          if (n == null || b is! String || st.keys.containsKey(n)) continue;
          final k = openBox(hub.keys, issuer, room, n, b);
          if (k != null) {
            st.keys[n] = k;
            took = true;
          }
        }
        if (took) _tookKeys(first);
      case 'mkeys?':
        final owner = st.owner;
        final who =
            idOf(fromHex(owner)) == from ? Member(key: owner, id: from, joinEpoch: 1, joinedAt: 0) : st.members?[from];
        if (who == null || !st.mayManage(_me) || !_mayAnswerMembers(mo, from)) return;
        final h = m['h'];
        final have = {
          for (final x in h is List ? h : const [])
            if (x is int) x
        };
        _sayBoxes(hub.keys.publicHex, boxesOwed(st, hub.keys, who, have), from);
      case 'members?':
        final l = st.list;
        final ms = st.memberList;
        if (l != null && ms != null && st.mayManage(_me) && st.admits(from) == true && _mayAnswerMembers(mo, from)) {
          _sayList(l, l.pages(ms), from);
        }
    }
  }

  /// From when [asker] is handed what was said: in a members-only space, the start of the first epoch the history
  /// policy owes them of those held here; never (null) where they aren't a member. 0 in any other space.
  int? _historyFrom(String asker) {
    final mo = _mo;
    if (mo == null) return 0;
    final st = mo.st;
    final l = st.list;
    final isOwner = _roster.isOwner(asker);
    final who = isOwner ? const Member(key: '', id: '', joinEpoch: 1, joinedAt: 0) : st.members?[asker];
    if (who == null || l == null) return null;
    final owed = owedEpochs(l.policy, who.joinEpoch, who.joinedAt, st.epochs(),
        manager: isOwner || l.mayManage(asker, st.owner));
    return owed.isEmpty ? null : st.keys[owed.first]!.at;
  }
}

/// The invite in a packet the hub handed [keys] from [from]; null where it isn't one or doesn't check out: its list
/// signed for its space, by whoever sealed it, who may sign the list.
Invite? readInvite(Keys keys, String from, List<int> payload) {
  final o = openInvite(keys, from, payload);
  if (o == null || o.json['t'] != 'invite') return null;
  final space = Space.fromInviteJson(o.json['sp']);
  final l = MemberList.fromJson(o.json['l']);
  if (space == null || !space.membersOnly || l == null) return null;
  final room = space.chatRoom;
  final st = MembersState(space.owner, room);
  if (!l.mayManage(from, space.owner) || !st.takeList(l)) return null;
  final x = o.json['x'];
  for (final e in x is List ? x : const []) {
    if (e is! List || e.length != 2) continue;
    final n = intIn(e[0], 1, versionMost);
    final b = e[1];
    if (n == null || b is! String) continue;
    final k = openBox(keys, o.by, room, n, b);
    if (k != null) st.keys[n] = k;
  }
  return Invite(space, from, o.by, st);
}

/// Every invite [hub] hands over from now on.
Stream<Invite> invitesFrom(Hub hub) => hub.events
    .map((e) => e is PeerPacket ? readInvite(hub.keys, e.from, e.payload) : null)
    .where((i) => i != null)
    .cast<Invite>();

bool _isKey(String s) => isHex(s, 66) && (s.startsWith('02') || s.startsWith('03'));
