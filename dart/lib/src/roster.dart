/// A space's roles, signed by its owner or an admin (`lib/voice/roles.dart`, `core/src/roster.rs`): who may write,
/// moderate, remove and ban. Every device enforces what the roster says of what it hears, since the relay checks none
/// of it; a roster is believed only where its signature checks out and its signer may manage the space.
library;

import 'dart:convert';
import 'dart:typed_data';

import 'crypto.dart';
import 'space.dart';
import 'text.dart';

/// Something this install's roles don't allow.
class NotAllowed implements Exception {
  const NotAllowed(this.message);
  final String message;
  @override
  String toString() => 'not allowed: $message';
}

/// What a role lets someone do. The order is the app's, and is the order a role's list is written in.
enum Perm {
  speak,
  video,
  chat,
  invite,
  muteOthers,
  removeMembers,
  ban,
  manageMessages,
  uploadFiles,
  manageFiles,

  /// Writes under a post, in its thread, without starting one: a feed where leaders post and everyone comments. Send
  /// messages ([chat]) covers it, so a role with chat need not name it; new permissions go at the end.
  comment;

  /// What writing takes: [comment] in a thread, [chat] anywhere else.
  static Perm toWrite({required bool inThread}) => inThread ? comment : chat;

  /// The permission a word names, or null.
  static Perm? of(String s) {
    for (final p in values) {
      if (p.name == s) return p;
    }
    return null;
  }
}

/// The permissions a space of [kind] has.
Set<Perm> permsOf(SpaceKind kind) => {
      for (final p in Perm.values)
        if (kind == SpaceKind.files || (p != Perm.uploadFiles && p != Perm.manageFiles)) p,
    };

/// A role.
class Role {
  Role({
    required this.id,
    required this.name,
    required this.rank,
    required Iterable<Perm> perms,
    List<String>? extra,
    this.color,
    Map<String, Object?>? rest,
  })  : perms = {...perms},
        extra = extra ?? [],
        rest = rest ?? {};

  static const admin = 'admin';
  static const moderator = 'moderator';
  static const member = 'member';

  String id;
  String name;
  Set<Perm> perms;

  /// Permissions from a newer build, kept as they came.
  List<String> extra;

  /// Higher outranks lower.
  int rank;

  /// `#rrggbb`.
  String? color;

  /// Anything else a newer build wrote, kept so its signature still checks out.
  Map<String, Object?> rest;

  /// Admin, Moderator and Member, as a new space has them.
  static List<Role> defaultsFor(SpaceKind kind) {
    final files = kind == SpaceKind.files;
    return [
      // Send messages covers comment, so the admins' role doesn't name it: a new space's roster reads as it did.
      Role(id: admin, name: 'Admin', rank: 30, perms: permsOf(kind).difference({Perm.comment})),
      Role(
        id: moderator,
        name: 'Moderator',
        rank: 20,
        perms: [
          Perm.speak,
          Perm.video,
          Perm.chat,
          Perm.invite,
          Perm.muteOthers,
          Perm.removeMembers,
          Perm.manageMessages,
          if (files) ...[Perm.uploadFiles, Perm.manageFiles],
        ],
      ),
      Role(
        id: member,
        name: 'Member',
        rank: 10,
        perms: [Perm.speak, Perm.video, Perm.chat, Perm.invite, if (files) Perm.uploadFiles],
      ),
    ];
  }

  /// As written into a roster: unknown fields first, then id, name, permissions in the app's order, rank, colour.
  Map<String, Object?> toJson() => {
        for (final e in rest.entries)
          if (e.value != null && !const {'id', 'n', 'p', 'r', 'c'}.contains(e.key)) e.key: e.value,
        'id': id,
        'n': name,
        'p': [
          for (final p in Perm.values)
            if (perms.contains(p)) p.name,
          ...extra,
        ],
        'r': rank,
        if (color != null) 'c': color,
      };

  static Role? fromJson(Object? j) {
    if (j is! Map<String, Object?>) return null;
    final id = j['id'], n = j['n'], r = intIn(j['r'], -2147483648, 2147483647), p = j['p'];
    if (id is! String || n is! String || r == null || p is! List) return null;
    if (p.any((x) => x is! String)) return null;
    final names = p.cast<String>();
    final rest = {
      for (final e in j.entries)
        if (!const {'id', 'n', 'p', 'r', 'c'}.contains(e.key)) e.key: e.value,
    };
    // What a newer build wrote is signed with the rest, so it is read only where every library writes it alike.
    if (rest.entries.any((e) => isIndex(e.key) || !sameEverywhere(e.value))) return null;
    final c = j['c'];
    return Role(
      id: id,
      name: n,
      rank: r,
      perms: names.map(Perm.of).whereType<Perm>(),
      extra: names.where((x) => Perm.of(x) == null).toList(),
      color: c is String && RegExp(r'^#[0-9a-fA-F]{6}$').hasMatch(c) ? c.toLowerCase() : null,
      rest: rest,
    );
  }

  Role clone() => Role(id: id, name: name, rank: rank, perms: perms, extra: [...extra], color: color, rest: {...rest});
}

/// A space's roster: its roles, who holds which, who is banned or muted, and the signature that makes it believed.
class Roster {
  Roster({
    required this.owner,
    this.version = 0,
    List<Role>? roles,
    Map<String, String>? assigned,
    Map<String, String>? adminGrants,
    Iterable<String>? banned,
    Iterable<String>? muted,
    this.newcomer = Role.member,
    this.by,
    this.byKey,
    this.sig,
    this.room,
    this.epoch = 0,
    this.epochSig,
  })  : roles = roles ?? [],
        assigned = assigned ?? {},
        adminGrants = adminGrants ?? {},
        banned = {...?banned},
        muted = {...?muted};

  /// The owner's public key (33 bytes as hex); empty for a space with no owner.
  String owner;

  /// Only a higher version replaces one held, in one epoch ([newerThan]).
  int version;
  List<Role> roles;

  /// Name → role id.
  Map<String, String> assigned;

  /// Name → the owner's signature naming them admin (128 hex).
  Map<String, String> adminGrants;
  Set<String> banned;

  /// Those banned by a signed `ban` packet that counts (`PROTOCOL.md`, "Moderation"), as the chat holding this roster
  /// found them: banned as those in [banned] are. Never signed or written: not part of the roster.
  Set<String> alsoBanned = {};
  Set<String> muted;

  /// The role of anyone not assigned one.
  String newcomer;
  String? by;
  String? byKey;
  String? sig;

  /// The space's chat room, in a roster of form 2 (`PROTOCOL.md`): what binds it, and its grants, to one space. Null in
  /// form 1, the app's, which any space of the same owner would believe.
  String? room;

  /// Form 2's epoch: only the owner starts one, and a roster of a later epoch replaces any of an earlier one.
  int epoch;

  /// The owner's signature over the epoch (128 hex), where the epoch is above 0.
  String? epochSig;

  /// A new space's roster: the default roles, nobody assigned.
  factory Roster.first(String owner, SpaceKind kind) => Roster(owner: owner, roles: Role.defaultsFor(kind));

  /// A new space's roster in form 2, bound to its chat [room]: what every library writes from now on. Its moderators may
  /// ban too (a `ban` packet, as they can't sign the roster: `PROTOCOL.md`, "Moderation"); a roster that names no roles
  /// still reads as [Role.defaultsFor].
  factory Roster.firstIn(String owner, SpaceKind kind, String room) {
    final r = Roster.first(owner, kind)..room = room;
    r.roles.firstWhere((x) => x.id == Role.moderator).perms.add(Perm.ban);
    return r;
  }

  String get _ownerId {
    try {
      return idOf(fromHex(owner));
    } on FormatException {
      return '';
    }
  }

  bool get hasOwner => owner.isNotEmpty;

  bool isOwner(String id) => hasOwner && id == _ownerId;

  List<Role> get _roles => roles.isNotEmpty ? roles : Role.defaultsFor(SpaceKind.voice);

  Role? roleById(String id) {
    for (final r in _roles) {
      if (r.id == id) return r;
    }
    return null;
  }

  /// The message an owner signs to name [id] an admin, in form 1 (good in every space of the owner's).
  static Uint8List grantMessage(String owner, String id) => utf8Bytes('ghost-hangout admin|$owner|$id');

  /// The message an owner signs to name [id] an admin of the space whose chat room is [room] (form 2).
  static Uint8List grantMessageIn(String owner, String room, String id) =>
      utf8Bytes('ghost-hangout admin v2|$owner|$room|$id');

  /// The message an owner signs to start [epoch] of the roster of the space whose chat room is [room].
  static Uint8List epochMessage(String owner, String room, int epoch) =>
      utf8Bytes('ghost-hangout epoch v2|$owner|$room|$epoch');

  Uint8List _grantBytes(String id) => switch (room) {
        final String room => grantMessageIn(owner, room, id),
        null => grantMessage(owner, id),
      };

  bool _byOwner(String sig, Uint8List message) {
    try {
      return verify(fromHex(owner), message, fromHex(sig));
    } on FormatException {
      return false;
    }
  }

  bool _granted(String id) {
    final g = adminGrants[id];
    return g != null && hasOwner && _byOwner(g, _grantBytes(id));
  }

  /// The role [id] holds.
  Role roleOf(String id) {
    final defaults = Role.defaultsFor(SpaceKind.voice);
    if (isOwner(id)) return roleById(Role.admin) ?? defaults[0];
    var named = assigned[id] ?? newcomer;
    if (named == Role.admin && !_granted(id)) named = newcomer == Role.admin ? Role.member : newcomer;
    return roleById(named) ?? roleById(Role.member) ?? defaults[2];
  }

  /// Whether [id] is banned: in the roster, or by a `ban` packet ([alsoBanned]). Never the owner.
  bool isBanned(String id) => !isOwner(id) && (banned.contains(id) || alsoBanned.contains(id));

  /// Whether [id] may do [p].
  bool can(String id, Perm p) {
    if (isOwner(id)) return true;
    if (isBanned(id)) return false;
    if (p == Perm.speak && muted.contains(id)) return false;
    final perms = hasOwner ? roleOf(id).perms : Role.defaultsFor(SpaceKind.voice)[2].perms;
    // Whoever may send messages may comment.
    return perms.contains(p) || (p == Perm.comment && perms.contains(Perm.chat));
  }

  /// Whether [id] may change the roster: the owner, or an admin who isn't banned.
  bool canManage(String id) => isOwner(id) || (hasOwner && !isBanned(id) && roleOf(id).id == Role.admin);

  /// Whether [actor] is above [target].
  bool outranks(String actor, String target) {
    if (actor == target || isOwner(target)) return false;
    if (isOwner(actor)) return true;
    return roleOf(actor).rank > roleOf(target).rank;
  }

  Map<String, Object?> _body() => {
        'o': owner,
        'v': version,
        'roles': [for (final r in roles) r.toJson()],
        'a': sortedMap(assigned),
        'g': sortedMap(adminGrants),
        'b': banned.toList()..sort(),
        'm': muted.toList()..sort(),
        'n': newcomer,
        if (room != null) ...{
          'rm': room,
          'sv': 2,
          'e': epoch,
          if (epoch > 0) 'es': epochSig,
        },
        'by': by,
        'k': byKey,
      };

  /// What is signed: `ghost-hangout roster|` (form 1) or `ghost-hangout roster v2|` (form 2) and the roster as JSON, its
  /// signer in it.
  Uint8List signedBytes() =>
      utf8Bytes('${room == null ? 'ghost-hangout roster|' : 'ghost-hangout roster v2|'}${jsonEncode(_body())}');

  /// As said in a space's chat.
  Map<String, Object?> toJson() => {..._body(), 's': sig};

  /// A roster from its JSON, read strictly (`PROTOCOL.md`): every id 32 lowercase hex digits, every number an integer in
  /// its range, every role whole. Null for anything else. Its text is read with `readJson`, which tells `1` from `1.0`
  /// in a browser too.
  static Roster? fromJson(Object? j) {
    if (j is! Map<String, Object?>) return null;
    final o = j['o'], v = intIn(j['v'], 0, versionMost);
    if (o is! String || !(o.isEmpty || isHex(o, 66)) || v == null) return null;

    final roles = <Role>[];
    if (j.containsKey('roles')) {
      final l = j['roles'];
      if (l is! List) return null;
      for (final x in l) {
        final r = Role.fromJson(x);
        if (r == null) return null;
        roles.add(r);
      }
    }
    Map<String, String>? strs(String key) {
      if (!j.containsKey(key)) return {};
      final m = j[key];
      if (m is! Map<String, Object?>) return null;
      final out = <String, String>{};
      for (final e in m.entries) {
        final v = e.value;
        if (!isId(e.key) || v is! String) return null;
        out[e.key] = v;
      }
      return out;
    }

    Set<String>? set(String key) {
      if (!j.containsKey(key)) return {};
      final l = j[key];
      if (l is! List) return null;
      final out = <String>{};
      for (final x in l) {
        if (x is! String || !isId(x)) return null;
        out.add(x);
      }
      return out;
    }

    final assigned = strs('a'), adminGrants = strs('g'), banned = set('b'), muted = set('m');
    if (assigned == null || adminGrants == null || banned == null || muted == null) return null;
    final newcomer = j.containsKey('n') ? j['n'] : Role.member;
    if (newcomer is! String) return null;
    final by = j['by'], byKey = j['k'], sig = j['s'];
    if (by is! String? || byKey is! String? || sig is! String?) return null;

    // Form 2 says so with `sv`; form 1 has none of its fields.
    String? room, epochSig;
    var epoch = 0;
    if (j.containsKey('sv')) {
      final rm = j['rm'], e = intIn(j['e'], 0, versionMost), es = j['es'];
      if (intIn(j['sv'], 2, 2) == null || rm is! String || !isHex(rm, 32) || e == null) return null;
      if (e > 0 ? es is! String || !isHex(es, 128) : j.containsKey('es')) return null;
      room = rm;
      epoch = e;
      epochSig = es as String?;
    } else if (const ['rm', 'e', 'es'].any(j.containsKey)) {
      return null;
    }
    return Roster(
      owner: o,
      version: v,
      roles: roles,
      assigned: assigned,
      adminGrants: adminGrants,
      banned: banned,
      muted: muted,
      newcomer: newcomer,
      by: by,
      byKey: byKey,
      sig: sig,
      room: room,
      epoch: epoch,
      epochSig: epochSig,
    );
  }

  /// Whether this roster, in form 1, is to be believed for a space owned by [spaceOwner]. A roster of form 2 is believed
  /// only in its space: [trustedIn].
  bool trustedFor(String spaceOwner) => room == null && _believed(spaceOwner);

  /// Whether this roster is to be believed in the space owned by [spaceOwner] whose chat room is [chatRoom]: form 1 as
  /// [trustedFor], form 2 only where it names this room and its epoch is the owner's.
  bool trustedIn(String spaceOwner, String chatRoom) {
    if (room == null) return _believed(spaceOwner);
    if (room != chatRoom) return false;
    final es = epochSig;
    final epochOk = es == null ? epoch == 0 : epoch > 0 && _byOwner(es, epochMessage(owner, chatRoom, epoch));
    return epochOk && _believed(spaceOwner);
  }

  bool _believed(String spaceOwner) {
    if (spaceOwner.isEmpty || owner != spaceOwner) return false;
    if (version < 0 || version > versionMost || epoch < 0 || epoch > versionMost) return false;
    final by = this.by, byKey = this.byKey, sig = this.sig;
    if (by == null || byKey == null || sig == null) return false;
    Uint8List k, s;
    try {
      k = fromHex(byKey);
      s = fromHex(sig);
    } on FormatException {
      return false;
    }
    if (idOf(k) != by || !verify(k, signedBytes(), s) || !canManage(by)) return false;
    for (final e in assigned.entries) {
      if (e.value == Role.admin && !_granted(e.key)) return false;
    }
    final oid = _ownerId;
    if (banned.contains(oid) || muted.contains(oid)) return false;
    return roleById(Role.admin) != null && roleById(newcomer) != null && newcomer != Role.admin;
  }

  /// Whether this roster replaces [held]: its epoch and then its version are greater, and it is not form 1 where a signed
  /// roster of form 2 is held. Both are taken to be believed already.
  bool newerThan(Roster held) {
    if (held.room != null && held.sig != null && room == null) return false;
    return epoch != held.epoch ? epoch > held.epoch : version > held.version;
  }

  /// Whether a reader who holds [held] takes this roster in its place (both believed): where it is newer ([newerThan])
  /// and, within one epoch of form 2, where [held] lets its signer change the roster. An admin's grant from the owner
  /// doesn't end, so without this one the owner removed could put themselves back.
  ///
  /// The owner signs one roster an epoch, its first ([nextBy]), and only the owner says who may change it: so in an epoch
  /// an admin's that lets someone new change it, or lifts the owner's ban on an admin, isn't taken, and the owner's own
  /// takes the place, whatever its version, of an admin's it couldn't have led to.
  bool replaces(Roster held) {
    final by = this.by, heldBy = held.by;
    if (by == null || heldBy == null || room == null || held.room == null || epoch != held.epoch) return newerThan(held);
    if (version > held.version) return isOwner(by) || (held.canManage(by) && _managersWithin(held));
    return isOwner(by) && !isOwner(heldBy) && !(canManage(heldBy) && held._managersWithin(this));
  }

  /// Whether everyone who may change this roster may change [other].
  bool _managersWithin(Roster other) => assigned.keys.every((id) => !canManage(id) || other.canManage(id));

  Roster clone() => Roster(
        owner: owner,
        version: version,
        roles: [for (final r in roles) r.clone()],
        assigned: {...assigned},
        adminGrants: {...adminGrants},
        banned: banned,
        muted: muted,
        newcomer: newcomer,
        by: by,
        byKey: byKey,
        sig: sig,
        room: room,
        epoch: epoch,
        epochSig: epochSig,
      )..alsoBanned = {...alsoBanned};

  /// The next version, unsigned: change what you like, then [signedBy]. Stays at [versionMost] there: [nextBy] says
  /// whether going on is allowed. Not for an owner to sign in form 2: an owner's roster starts an epoch ([nextBy]), and
  /// of two the owner signed in one epoch either may be put back for the other.
  Roster next() => clone()
    ..version = version >= versionMost ? versionMost : version + 1
    ..by = null
    ..byKey = null
    ..sig = null;

  /// The next roster as [signer] (an id) may make it. In form 2 the owner always starts a new epoch, so the owner's
  /// roster replaces whatever an admin signed before it, at any version; an admin can't go past the ceiling. Throws
  /// [NotAllowed] where there is no going on.
  Roster nextBy(String signer) {
    if (room != null && isOwner(signer)) {
      if (epoch >= versionMost) throw const NotAllowed("the roster's epoch is at its ceiling");
      return next()
        ..epoch = epoch + 1
        ..epochSig = null
        ..version = version >= versionMost ? 1 : version + 1;
    }
    if (version >= versionMost) {
      throw const NotAllowed("the roster's version is at its ceiling: only the owner can go on");
    }
    return next();
  }

  /// This roster signed by [keys]; in form 2, signed by the owner, its epoch signed too.
  Roster signedBy(Keys keys) {
    final r = clone()
      ..by = keys.id
      ..byKey = keys.publicHex
      ..sig = null;
    if (room case final String room when keys.publicHex == owner) {
      r.epochSig = epoch > 0 ? toHex(keys.sign(epochMessage(owner, room, epoch))) : null;
    }
    r.sig = toHex(keys.sign(r.signedBytes()));
    return r;
  }

  /// Names [id] an admin: only the owner can.
  void grantAdmin(Keys ownerKeys, String id) {
    adminGrants[id] = toHex(ownerKeys.sign(_grantBytes(id)));
    assigned[id] = Role.admin;
  }

  /// Takes the admin's role from [id], where they have it, and the owner's grant with it.
  void dropAdmin(String id) {
    if (assigned[id] == Role.admin) assigned.remove(id);
    adminGrants.remove(id);
  }
}
