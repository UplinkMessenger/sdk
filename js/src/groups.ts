/**
 * Groups and channels, and group profiles (`PROTOCOL.md`, "Groups and channels" and "Group profiles"): a group is a space
 * whose chat room also holds a signed list of channels, each a room of its own sharing the group's roster and, in a
 * members-only group, its member list and keys. What a reader makes of each signed packet is here; the chat
 * ({@link SpaceChat}) says and hears them.
 *
 * Pure and runtime-neutral (no Node modules).
 */
import { concat, derive, fromHex, sha256, toHex, utf8 } from './crypto.ts';
import { embedLink } from './embed.ts';
import { isEmoji } from './chat.ts';
import { isObject } from './json.ts';
import { openSigned } from './signed.ts';
import { TIME_MOST, cut, intIn, isHex, timeOf, trim } from './text.ts';

type Json = Record<string, unknown>;

/** The most channels a group lists. */
export const CHANNELS_MOST = 50;
/** The most characters of a channel's line about it. */
export const CHANNEL_ABOUT_MOST = 200;
/** The most characters of a group profile's `ds` and `ab`. */
export const PROFILE_TEXT_MOST = 1000;
/** The most links, topics and request keys a group profile holds. */
export const PROFILE_LINKS_MOST = 8;
export const PROFILE_TOPICS_MOST = 16;
export const PROFILE_TOPIC_MOST = 32;
export const PROFILE_REQUEST_KEYS_MOST = 8;
const PLACE_MOST = 2_147_483_647;

/** What a channel is for: anyone who may chat posts (`chat`), or only those who lead the group (`posts`, and any other). */
export type ChannelKind = 'chat' | 'posts' | (string & {});

/** A channel of a group, as its list says it. */
export interface Channel {
  /** 1 to 32 of `a`–`z`, `0`–`9`, `_` and `-`: its room is made from it, so it never changes. */
  id: string;
  /** Its name, 64 characters at most. */
  name: string;
  kind: ChannelKind;
  /** An emoji shown beside it. */
  emoji: string | null;
  /** A line about it, 200 characters at most. */
  about: string | null;
  /** Its place: channels are shown by place, then id. */
  place: number;
  /** Whether every post in it has comments off from the start. */
  noComments: boolean;
}

/** A channel to list ({@link SpaceChat.setChannels}): `kind` is `chat` where missing. */
export interface ChannelInput {
  id: string;
  name: string;
  kind?: ChannelKind;
  emoji?: string | null;
  about?: string | null;
  place?: number;
  noComments?: boolean;
}

/** Whether `s` is a channel id. */
export function isChannelId(s: unknown): s is string {
  return typeof s === 'string' && /^[a-z0-9_-]{1,32}$/.test(s);
}

/** A channel's chat room: `sha256("ghost-channel|" ‖ group room ‖ id)`, its first 16 bytes, as hex. */
export function channelRoom(groupRoom: string, id: string): string {
  return toHex(sha256(concat(utf8('ghost-channel|'), fromHex(groupRoom), utf8(id))).slice(0, 16));
}

/** A channel's seed: `derive(group seed, "channel|<id>")`, as hex. */
export function channelSeed(groupSeed: string, id: string): string {
  return toHex(derive(fromHex(groupSeed), `channel|${id}`));
}

/** A channel's key for an epoch of a members-only group: `derive(the group's key of that epoch, "channel|<id>")`. */
export function channelEpochKey(groupKey: Uint8Array, id: string): Uint8Array {
  return derive(groupKey, `channel|${id}`);
}

/** A channel as an entry of a list says it; null where it isn't one. */
export function channelOf(j: unknown): Channel | null {
  if (!isObject(j) || !isChannelId(j.id) || typeof j.n !== 'string' || typeof j.k !== 'string') return null;
  const name = cut(j.n, 64);
  const kind = j.k;
  if (!name || [...kind].length < 1 || [...kind].length > 16) return null;
  const about = typeof j.ds === 'string' ? cut(j.ds, CHANNEL_ABOUT_MOST) : '';
  return {
    id: j.id,
    name,
    kind,
    emoji: isEmoji(j.e) ? (j.e as string) : null,
    about: about || null,
    place: intIn(j.o, 0, PLACE_MOST) ?? 0,
    noComments: j.nc === true,
  };
}

/** Channels by place, then id. */
export function byPlace(a: Channel, b: Channel): number {
  return a.place - b.place || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

/** The channels a list's `ch` names, in order of place: null where it is no list. */
export function channelsOf(ch: unknown): Channel[] | null {
  if (!Array.isArray(ch) || ch.length > CHANNELS_MOST) return null;
  const out: Channel[] = [];
  for (const j of ch) {
    const c = channelOf(j);
    if (c && !out.some((x) => x.id === c.id)) out.push(c);
  }
  return out.sort(byPlace);
}

/** A channel as its list says it: `{id, n, k, e?, ds?, o?, nc?}`. */
export function channelJson(c: ChannelInput): Json {
  const j: Json = { id: c.id, n: c.name, k: c.kind ?? 'chat' };
  if (c.emoji != null) j.e = c.emoji;
  if (c.about) j.ds = c.about;
  if (c.place) j.o = c.place;
  if (c.noComments) j.nc = true;
  return j;
}

/** Refuses a list of channels a reader would read otherwise. */
export function checkChannels(cs: readonly ChannelInput[]): void {
  if (cs.length > CHANNELS_MOST) throw new Error(`a group has ${CHANNELS_MOST} channels at most`);
  const seen = new Set<string>();
  for (const c of cs) {
    if (!isChannelId(c.id)) throw new Error(`not a channel id: 1 to 32 of a-z, 0-9, _ and -: ${JSON.stringify(c.id)}`);
    if (seen.has(c.id)) throw new Error(`channel ${c.id} is listed twice`);
    seen.add(c.id);
    if (!cut(c.name, 64)) throw new Error(`channel ${c.id} has no name`);
    const k = c.kind ?? 'chat';
    if ([...k].length < 1 || [...k].length > 16) throw new Error(`channel ${c.id}: a kind is 1 to 16 characters`);
    if (c.emoji != null && !isEmoji(c.emoji)) throw new Error(`channel ${c.id}: not an emoji`);
    if (c.place !== undefined && intIn(c.place, 0, PLACE_MOST) === null) throw new Error(`channel ${c.id}: a place is 0 to ${PLACE_MOST}`);
  }
}

/** A signed group packet (`group` or `gprof`) held: its version, time and text decide which is newest. */
export interface GroupSigned {
  v: number;
  at: number;
  packet: string;
}

/** Whether `a` replaces `b`: a greater `v`, then a greater `at`, then the packet whose text sorts last (by scalar values). */
export function newerSigned(a: GroupSigned, b: GroupSigned | null): boolean {
  if (!b) return true;
  if (a.v !== b.v) return a.v > b.v;
  if (a.at !== b.at) return a.at > b.at;
  return byScalars(a.packet, b.packet) > 0;
}

function byScalars(a: string, b: string): number {
  const x = [...a].map((c) => c.codePointAt(0)!);
  const y = [...b].map((c) => c.codePointAt(0)!);
  for (let i = 0; i < x.length && i < y.length; i++) if (x[i] !== y[i]) return x[i]! - y[i]!;
  return x.length - y.length;
}

/** A group's list of channels, held. */
export interface GroupList extends GroupSigned {
  channels: Channel[];
}

/** `v` and `at` of a group packet's fields; null where either is not as the protocol says. */
export function versionOf(f: Json): { v: number; at: number } | null {
  const v = intIn(f.v, 1, TIME_MOST);
  const at = timeOf(f.at);
  return v === null || at === null ? null : { v, at };
}

/** A link in a group profile. */
export interface ProfileLink {
  /** What it is: `web`, `x`, `telegram`, `discord`, `youtube`… 1 to 16 characters. */
  kind: string;
  url: string;
}

/** What is shown of a group to anyone ({@link SpaceChat.profile}). */
export interface GroupProfile {
  name: string | null;
  /** What the group is. */
  description: string | null;
  /** About who runs it. */
  about: string | null;
  /** Its picture and banner: `https://` links. */
  avatar: string | null;
  banner: string | null;
  links: ProfileLink[];
  /** What it is about: words or tags, as the app shows them. */
  topics: string[];
  /** The keys (66 hex) a request to join goes to. */
  requestKeys: string[];
}

/** A group profile to set: every field optional. */
export type GroupProfileInput = Partial<GroupProfile>;

/** A group profile held: what it says, and the signed packet it came in. */
export interface HeldProfile extends GroupSigned {
  profile: GroupProfile;
}

/** A profile as a `gprof` packet's fields say it: each field passed over where not as the protocol says. */
export function profileOf(f: Json): GroupProfile {
  const text = (v: unknown, most: number) => (typeof v === 'string' ? cut(v, most) || null : null);
  const links: ProfileLink[] = [];
  for (const l of Array.isArray(f.ln) ? f.ln : []) {
    if (links.length >= PROFILE_LINKS_MOST) break;
    if (!isObject(l) || typeof l.k !== 'string') continue;
    const kind = trim(l.k);
    const url = embedLink(l.u);
    if ([...kind].length >= 1 && [...kind].length <= 16 && url) links.push({ kind, url });
  }
  const topics: string[] = [];
  for (const t of Array.isArray(f.tp) ? f.tp : []) {
    if (topics.length >= PROFILE_TOPICS_MOST) break;
    const c = typeof t === 'string' ? cut(t, PROFILE_TOPIC_MOST) : '';
    if (c && !topics.includes(c)) topics.push(c);
  }
  const requestKeys: string[] = [];
  for (const k of Array.isArray(f.rq) ? f.rq : []) {
    if (requestKeys.length >= PROFILE_REQUEST_KEYS_MOST) break;
    if (isHex(k, 66) && (k.startsWith('02') || k.startsWith('03')) && !requestKeys.includes(k)) requestKeys.push(k);
  }
  return {
    name: text(f.n, 64),
    description: text(f.ds, PROFILE_TEXT_MOST),
    about: text(f.ab, PROFILE_TEXT_MOST),
    avatar: embedLink(f.av),
    banner: embedLink(f.bn),
    links,
    topics,
    requestKeys,
  };
}

/** A profile's fields as said (without `v` and `at`): only what is set, as every reader will read it. */
export function profileJson(p: GroupProfileInput): Json {
  const j: Json = {};
  const put = (k: string, v: string | null | undefined, most: number) => {
    const c = v == null ? '' : cut(v, most);
    if (c) j[k] = c;
  };
  put('n', p.name, 64);
  put('ds', p.description, PROFILE_TEXT_MOST);
  put('ab', p.about, PROFILE_TEXT_MOST);
  for (const [k, v] of [['av', p.avatar], ['bn', p.banner]] as const) {
    if (v == null) continue;
    const u = embedLink(v);
    if (!u) throw new Error(`a profile's ${k === 'av' ? 'avatar' : 'banner'} is an https:// link, 1024 characters at most`);
    j[k] = u;
  }
  if (p.links?.length) {
    if (p.links.length > PROFILE_LINKS_MOST) throw new Error(`a profile has ${PROFILE_LINKS_MOST} links at most`);
    j.ln = p.links.map((l) => {
      const kind = trim(l.kind);
      const url = embedLink(l.url);
      if (!url || [...kind].length < 1 || [...kind].length > 16) throw new Error(`not a profile link: ${JSON.stringify(l)}`);
      return { k: kind, u: url };
    });
  }
  if (p.topics?.length) {
    const tp = [...new Set(p.topics.map((t) => cut(t, PROFILE_TOPIC_MOST)).filter((t) => t))];
    if (tp.length > PROFILE_TOPICS_MOST) throw new Error(`a profile has ${PROFILE_TOPICS_MOST} topics at most`);
    if (tp.length) j.tp = tp;
  }
  if (p.requestKeys?.length) {
    if (p.requestKeys.length > PROFILE_REQUEST_KEYS_MOST) throw new Error(`a profile names ${PROFILE_REQUEST_KEYS_MOST} request keys at most`);
    for (const k of p.requestKeys) if (!isHex(k, 66) || !(k.startsWith('02') || k.startsWith('03'))) throw new Error(`not a public key: ${k}`);
    j.rq = [...new Set(p.requestKeys)];
  }
  return j;
}

/**
 * A group profile from its signed packet's text alone, as a directory or a page to join from hands it on: checked
 * against the group's chat room and its owner's key (66 hex). Null where it isn't one, or isn't the owner's.
 */
export function openGroupProfile(packet: string, groupRoom: string, owner: string): HeldProfile | null {
  const o = openSigned(packet, 'gprof', groupRoom);
  if (!o || o.fields.k !== owner) return null;
  const va = versionOf(o.fields);
  return va && { ...va, packet, profile: profileOf(o.fields) };
}
