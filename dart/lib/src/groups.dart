/// Groups and channels, and group profiles (`PROTOCOL.md`, "Groups and channels" and "Group profiles"): a group is a
/// space whose chat room also holds a signed list of channels, each a room of its own sharing the group's roster and, in
/// a members-only group, its member list and keys. What a reader makes of each signed packet is here; the chat
/// ([SpaceChat]) says and hears them. As `js/src/groups.ts` and `core/src/groups.rs`.
library;

import 'dart:convert';
import 'dart:typed_data';

import 'chat.dart' show isEmoji, openSigned;
import 'crypto.dart';
import 'embed.dart';
import 'text.dart';

/// The most channels a group lists.
const channelsMost = 50;

/// The most characters of a channel's line about it.
const channelAboutMost = 200;

/// The most characters of a group profile's `ds` and `ab`.
const profileTextMost = 1000;

/// The most links, topics and request keys a group profile holds, and the most characters of a topic.
const profileLinksMost = 8;
const profileTopicsMost = 16;
const profileTopicMost = 32;
const profileRequestKeysMost = 8;
const _placeMost = 2147483647;

/// A channel of a group, as its list says it.
class Channel {
  /// A channel to list: `chat`, place 0, comments on, where not said.
  const Channel(this.id, this.name,
      {this.kind = 'chat', this.emoji, this.about, this.place = 0, this.noComments = false});

  /// 1 to 32 of `a`–`z`, `0`–`9`, `_` and `-`: its room is made from it, so it never changes.
  final String id;

  /// Its name, 64 characters at most.
  final String name;

  /// What it is for: `chat` (anyone who may chat posts) or `posts` (only those who lead the group post); a kind a reader
  /// doesn't know is read as `posts`.
  final String kind;

  /// An emoji shown beside it.
  final String? emoji;

  /// A line about it, 200 characters at most.
  final String? about;

  /// Its place: channels are shown by place, then id.
  final int place;

  /// Whether every post in it has comments off from the start.
  final bool noComments;

  /// As the vectors write it.
  Map<String, Object?> toValue() => {
        'id': id,
        'name': name,
        'kind': kind,
        'emoji': emoji,
        'about': about,
        'place': place,
        'noComments': noComments,
      };

  @override
  bool operator ==(Object other) =>
      other is Channel &&
      other.id == id &&
      other.name == name &&
      other.kind == kind &&
      other.emoji == emoji &&
      other.about == about &&
      other.place == place &&
      other.noComments == noComments;

  @override
  int get hashCode => Object.hash(id, name, kind, emoji, about, place, noComments);

  @override
  String toString() => 'Channel($id, $name, $kind)';
}

final _channelId = RegExp(r'^[a-z0-9_-]{1,32}$');

/// Whether [s] is a channel id.
bool isChannelId(Object? s) => s is String && _channelId.hasMatch(s);

/// A channel's chat room: `sha256("ghost-channel|" ‖ group room ‖ id)`, its first 16 bytes, as hex.
String channelRoom(String groupRoom, String id) =>
    toHex(sha256([...utf8.encode('ghost-channel|'), ...fromHex(groupRoom), ...utf8.encode(id)]).sublist(0, 16));

/// A channel's seed: `derive(group seed, "channel|<id>")`, as hex.
String channelSeed(String groupSeed, String id) => toHex(derive(fromHex(groupSeed), 'channel|$id'));

/// A channel's key for an epoch of a members-only group: `derive(the group's key of that epoch, "channel|<id>")`.
Uint8List channelEpochKey(List<int> groupKey, String id) => derive(groupKey, 'channel|$id');

int _chars(String s) => s.runes.length;

/// A channel as an entry of a list says it; null where it isn't one.
Channel? channelOf(Object? j) {
  if (j is! Map) return null;
  final id = j['id'], n = j['n'], k = j['k'];
  if (!isChannelId(id) || n is! String || k is! String) return null;
  final name = cutText(n, 64);
  if (name.isEmpty || _chars(k) < 1 || _chars(k) > 16) return null;
  final ds = j['ds'];
  final about = ds is String ? cutText(ds, channelAboutMost) : '';
  final e = j['e'];
  return Channel(
    id as String,
    name,
    kind: k,
    emoji: isEmoji(e) ? e as String : null,
    about: about.isEmpty ? null : about,
    place: intIn(j['o'], 0, _placeMost) ?? 0,
    noComments: j['nc'] == true,
  );
}

/// Channels by place, then id.
int byPlace(Channel a, Channel b) => a.place != b.place ? a.place.compareTo(b.place) : a.id.compareTo(b.id);

/// The channels a list's `ch` names, by place and then id: null where it is no list.
List<Channel>? channelsOf(Object? ch) {
  if (ch is! List || ch.length > channelsMost) return null;
  final out = <Channel>[];
  for (final j in ch) {
    final c = channelOf(j);
    if (c != null && out.every((x) => x.id != c.id)) out.add(c);
  }
  return out..sort(byPlace);
}

/// A channel as its list says it: `{id, n, k, e?, ds?, o?, nc?}`.
Map<String, Object?> channelJson(Channel c) => {
      'id': c.id,
      'n': c.name,
      'k': c.kind,
      if (c.emoji != null) 'e': c.emoji,
      if (c.about != null && c.about!.isNotEmpty) 'ds': c.about,
      if (c.place != 0) 'o': c.place,
      if (c.noComments) 'nc': true,
    };

/// Refuses ([ArgumentError]) a list of channels a reader would read otherwise.
void checkChannels(List<Channel> cs) {
  if (cs.length > channelsMost) throw ArgumentError('a group has $channelsMost channels at most');
  final seen = <String>{};
  for (final c in cs) {
    if (!isChannelId(c.id)) throw ArgumentError('not a channel id: 1 to 32 of a-z, 0-9, _ and -: ${jsonEncode(c.id)}');
    if (!seen.add(c.id)) throw ArgumentError('channel ${c.id} is listed twice');
    if (cutText(c.name, 64).isEmpty) throw ArgumentError('channel ${c.id} has no name');
    if (_chars(c.kind) < 1 || _chars(c.kind) > 16) throw ArgumentError('channel ${c.id}: a kind is 1 to 16 characters');
    if (c.emoji != null && !isEmoji(c.emoji)) throw ArgumentError('channel ${c.id}: not an emoji');
    if (c.place < 0 || c.place > _placeMost) throw ArgumentError('channel ${c.id}: a place is 0 to $_placeMost');
  }
}

/// A signed group packet (`group` or `gprof`) held: its version, time and text decide which is newest.
abstract class GroupSigned {
  const GroupSigned(this.v, this.at, this.packet);
  final int v;
  final int at;

  /// The signed packet, to hand on.
  final String packet;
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

/// Whether [a] replaces [b]: a greater `v`, then a greater `at`, then the packet whose text sorts last (by scalar
/// values).
bool newerSigned(GroupSigned a, GroupSigned? b) {
  if (b == null) return true;
  if (a.v != b.v) return a.v > b.v;
  if (a.at != b.at) return a.at > b.at;
  return _byScalars(a.packet, b.packet) > 0;
}

/// A group's list of channels, held.
class GroupList extends GroupSigned {
  const GroupList(super.v, super.at, this.channels, super.packet);
  final List<Channel> channels;
}

/// `v` and `at` of a group packet's fields; null where either is not as the protocol says.
({int v, int at})? versionOf(Map<String, Object?> f) {
  final v = intIn(f['v'], 1, timeMost), at = timeOf(f['at']);
  return v == null || at == null ? null : (v: v, at: at);
}

/// A link in a group profile.
class ProfileLink {
  const ProfileLink(this.kind, this.url);

  /// What it is: `web`, `x`, `telegram`, `discord`, `youtube`… 1 to 16 characters.
  final String kind;
  final String url;

  @override
  bool operator ==(Object other) => other is ProfileLink && other.kind == kind && other.url == url;

  @override
  int get hashCode => Object.hash(kind, url);

  @override
  String toString() => 'ProfileLink($kind, $url)';
}

/// What is shown of a group to anyone ([SpaceChat.profile]). Every field is optional where one is set.
class GroupProfile {
  const GroupProfile({
    this.name,
    this.description,
    this.about,
    this.avatar,
    this.banner,
    this.links = const [],
    this.topics = const [],
    this.requestKeys = const [],
  });

  final String? name;

  /// What the group is.
  final String? description;

  /// About who runs it.
  final String? about;

  /// Its picture and banner: `https://` links.
  final String? avatar;
  final String? banner;
  final List<ProfileLink> links;

  /// What it is about: words or tags, as the app shows them.
  final List<String> topics;

  /// The keys (66 hex) a request to join goes to.
  final List<String> requestKeys;

  /// As the vectors write it.
  Map<String, Object?> toValue() => {
        'name': name,
        'description': description,
        'about': about,
        'avatar': avatar,
        'banner': banner,
        'links': [
          for (final l in links) {'kind': l.kind, 'url': l.url}
        ],
        'topics': [...topics],
        'requestKeys': [...requestKeys],
      };

  @override
  String toString() => 'GroupProfile($name)';
}

/// A group profile held: what it says, and the signed packet it came in.
class HeldProfile extends GroupSigned {
  const HeldProfile(super.v, super.at, this.profile, super.packet);
  final GroupProfile profile;
}

bool _isPublicKey(Object? k) => k is String && isHex(k, 66) && (k.startsWith('02') || k.startsWith('03'));

/// A profile as a `gprof` packet's fields say it: each field passed over where not as the protocol says.
GroupProfile profileOf(Map<String, Object?> f) {
  String? text(String k, int most) {
    final v = f[k];
    final c = v is String ? cutText(v, most) : '';
    return c.isEmpty ? null : c;
  }

  List<Object?> list(String k) {
    final v = f[k];
    return v is List ? v : const [];
  }

  final links = <ProfileLink>[];
  for (final l in list('ln')) {
    if (links.length >= profileLinksMost) break;
    if (l is! Map || l['k'] is! String) continue;
    final kind = trimText(l['k'] as String);
    final url = Embed.linkOf(l['u']);
    if (_chars(kind) >= 1 && _chars(kind) <= 16 && url != null) links.add(ProfileLink(kind, url));
  }
  final topics = <String>[];
  for (final t in list('tp')) {
    if (topics.length >= profileTopicsMost) break;
    final c = t is String ? cutText(t, profileTopicMost) : '';
    if (c.isNotEmpty && !topics.contains(c)) topics.add(c);
  }
  final requestKeys = <String>[];
  for (final k in list('rq')) {
    if (requestKeys.length >= profileRequestKeysMost) break;
    if (_isPublicKey(k) && !requestKeys.contains(k)) requestKeys.add(k as String);
  }
  return GroupProfile(
    name: text('n', 64),
    description: text('ds', profileTextMost),
    about: text('ab', profileTextMost),
    avatar: Embed.linkOf(f['av']),
    banner: Embed.linkOf(f['bn']),
    links: List.unmodifiable(links),
    topics: List.unmodifiable(topics),
    requestKeys: List.unmodifiable(requestKeys),
  );
}

/// A profile's fields as said (without `v` and `at`): only what is set, as every reader will read it. Throws
/// [ArgumentError] where a reader would pass over a field.
Map<String, Object?> profileJson(GroupProfile p) {
  final j = <String, Object?>{};
  void put(String k, String? v, int most) {
    final c = v == null ? '' : cutText(v, most);
    if (c.isNotEmpty) j[k] = c;
  }

  put('n', p.name, 64);
  put('ds', p.description, profileTextMost);
  put('ab', p.about, profileTextMost);
  for (final (k, v, what) in [('av', p.avatar, 'avatar'), ('bn', p.banner, 'banner')]) {
    if (v == null) continue;
    final u = Embed.linkOf(v);
    if (u == null) throw ArgumentError("a profile's $what is an https:// link, 1024 characters at most");
    j[k] = u;
  }
  if (p.links.isNotEmpty) {
    if (p.links.length > profileLinksMost) throw ArgumentError('a profile has $profileLinksMost links at most');
    j['ln'] = [
      for (final l in p.links)
        () {
          final kind = trimText(l.kind);
          final url = Embed.linkOf(l.url);
          if (url == null || _chars(kind) < 1 || _chars(kind) > 16) throw ArgumentError('not a profile link: $l');
          return {'k': kind, 'u': url};
        }(),
    ];
  }
  final tp = <String>[];
  for (final t in p.topics) {
    final c = cutText(t, profileTopicMost);
    if (c.isNotEmpty && !tp.contains(c)) tp.add(c);
  }
  if (tp.length > profileTopicsMost) throw ArgumentError('a profile has $profileTopicsMost topics at most');
  if (tp.isNotEmpty) j['tp'] = tp;
  if (p.requestKeys.isNotEmpty) {
    if (p.requestKeys.length > profileRequestKeysMost) {
      throw ArgumentError('a profile names $profileRequestKeysMost request keys at most');
    }
    final rq = <String>[];
    for (final k in p.requestKeys) {
      if (!_isPublicKey(k)) throw ArgumentError('not a public key: $k');
      if (!rq.contains(k)) rq.add(k);
    }
    j['rq'] = rq;
  }
  return j;
}

/// A group profile from its signed packet's text alone, as a directory or a page to join from hands it on: checked
/// against the group's chat room and its owner's key (66 hex). Null where it isn't one, or isn't the owner's.
HeldProfile? openGroupProfile(String packet, String groupRoom, String owner) {
  final o = openSigned(packet, 'gprof', groupRoom);
  if (o == null || o.fields['k'] != owner) return null;
  final va = versionOf(o.fields);
  return va == null ? null : HeldProfile(va.v, va.at, profileOf(o.fields), packet);
}
