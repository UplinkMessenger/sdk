/**
 * Push notifications that say nothing (`PROTOCOL.md`, "Push"; `core/src/push.rs`): a device registers its APNs or FCM
 * token with the relay for a space, and whoever writes there hands the relay a **hint** with the message: what kind it
 * is (a leader's post, a reply) and, sealed so only the space's members can open it, the message's id and who wrote it.
 * Never its words.
 *
 * The relay learns who registered and that something was said; of a reply, only a **bucket** (one byte of a keyed hash)
 * of whoever is answered, and wakes every device in it that wants replies. Each opens the hint ({@link openHint}) and
 * shows it only where {@link hintShows} says so.
 *
 * Every name here comes from one key ({@link PushKeys.of}): the space's key, or in a members-only space the members'
 * key, which turns when someone is put out: the pushes move with it, and the removed device is left registered where
 * nobody hints any more. An app keeps the keys ({@link PushKeys.toJSON}), not the space's key, for its background
 * handler, and keeps them again on the chat's `pushKeys` event.
 *
 * Nothing here needs Node: it runs under Hermes (React Native) as the rest of the library does.
 */
import { type Keys, derive, fromHex, hmac, open as openSealed, seal, sealWithNonce, toHex, utf8 } from './crypto.ts';
import type { Hub } from './hub.ts';
import type { Roster } from './roster.ts';
import { openSigned, signPacket } from './signed.ts';
import { AHEAD_MOST_MS, NAME_MOST, cut, isHex, isId, timeOf } from './text.ts';
import { isObject } from './json.ts';
import { base64 } from './space.ts';

/** The packet kind a hint is signed as. */
export const HINT_KIND = 'push';
/** The most people a reply hint names, and buckets it carries. */
export const HINT_TO_MOST = 8;
/** A sealed hint's text is padded with spaces to a multiple of this many bytes, so its size says little. */
export const HINT_PAD = 256;
/** The longest device token taken. */
export const TOKEN_MOST = 4096;

/** What a device wants to be woken for: a leader's post ({@link isLeader}), or an answer to something it wrote. */
export type PushKind = 'leaderPost' | 'replyToMe';

const WIRE: Record<PushKind, string> = { leaderPost: 'lp', replyToMe: 'rm' };
const KIND_OF: Record<string, PushKind> = { lp: 'leaderPost', rm: 'replyToMe' };
const KINDS: readonly PushKind[] = ['leaderPost', 'replyToMe'];

/** Each once, in the order first given. */
const once = <T>(xs: readonly T[]): T[] => [...new Set(xs)];

/** {@link PushKeys} as an app keeps them ({@link PushKeys.toJSON}). */
export interface KeptPushKeys {
  /** The form's version: 1. */
  v: 1;
  /** The scope (16 bytes as hex). */
  s: string;
  /** The token (32 bytes as hex). */
  t: string;
  /** The hint key (32 bytes as hex). */
  h: string;
  /** The reply key (32 bytes as hex). */
  r: string;
}

const KEPT_FIELDS = ['v', 's', 't', 'h', 'r'];

/** Everything a space's pushes are named and sealed with, made from one key. */
export class PushKeys {
  /** What the relay knows the registrations and hints of this key by (16 bytes as hex). */
  readonly scope: string;
  /** What lets one register or hint in the scope (32 bytes as hex): the relay keeps its hash, as a room's token. */
  readonly token: string;
  /** What a hint is sealed with. */
  readonly hintKey: Uint8Array;
  /** What a reply's bucket is a keyed hash under. */
  readonly replyKey: Uint8Array;

  private constructor(scope: string, token: string, hintKey: Uint8Array, replyKey: Uint8Array) {
    this.scope = scope;
    this.token = token;
    this.hintKey = hintKey;
    this.replyKey = replyKey;
  }

  /** The names made from `key` (a space's key, or the members' key where a space has one). */
  static of(key: Uint8Array): PushKeys {
    return new PushKeys(
      toHex(derive(key, 'push scope').slice(0, 16)),
      toHex(derive(key, 'push token')),
      derive(key, 'push hint'),
      derive(key, 'push reply'),
    );
  }

  /**
   * The keys as an app keeps them, to open hints where the chat isn't open (a background push handler):
   * `{"v":1,"s":scope,"t":token,"h":hint key,"r":reply key}`, all lowercase hex, in that order. `JSON.stringify` writes
   * it; {@link PushKeys.fromJson} reads it back.
   *
   * It holds no message key: the hint key opens only hints, and the token only registers. Keep it in place of the
   * space's key, which opens every message; it is still a secret, so keep it in the device's secure store (Keychain,
   * Keystore). In a members-only space it changes when the members' key turns (the chat's `pushKeys` event): keep the
   * newest.
   */
  toJSON(): KeptPushKeys {
    return { v: 1, s: this.scope, t: this.token, h: toHex(this.hintKey), r: toHex(this.replyKey) };
  }

  /**
   * The keys {@link PushKeys.toJSON} kept (parsed, not the text); null where `j` isn't exactly that: `v` 1, `s` 32
   * lowercase hex digits, `t`, `h` and `r` 64 each, and nothing else.
   */
  static fromJson(j: unknown): PushKeys | null {
    if (!isObject(j)) return null;
    const ks = Object.keys(j);
    if (ks.length !== KEPT_FIELDS.length || !KEPT_FIELDS.every((k) => ks.includes(k))) return null;
    if (j.v !== 1 || !isHex(j.s, 32) || !isHex(j.t, 64) || !isHex(j.h, 64) || !isHex(j.r, 64)) return null;
    return new PushKeys(j.s, j.t, fromHex(j.h), fromHex(j.r));
  }

  /** The bucket `id`'s replies are pushed to: the first byte of HMAC-SHA256 of the id under the reply key. */
  bucket(id: string): number {
    return hmac(this.replyKey, utf8(id))[0]!;
  }

  /** The buckets of `ids`: sorted, each once, {@link HINT_TO_MOST} at most. */
  buckets(ids: readonly string[]): number[] {
    return once(ids.map((id) => this.bucket(id))).sort((a, b) => a - b).slice(0, HINT_TO_MOST);
  }
}

/** What a hint says, sealed: the message it is of, and why a device might be woken for it. No words. */
export interface Hint {
  /** The message's id. */
  id: string;
  /** Who signed it (the message's writer). Ignored when sealing: the signer's. */
  from: string;
  /** The name its writer wrote under. */
  name: string;
  /** When the message was written. */
  at: number;
  /** Why it may wake someone, in the order said, each once. */
  kinds: PushKind[];
  /** Whoever it answers (`replyToMe`): sorted, each once, {@link HINT_TO_MOST} at most. */
  to: string[];
  /** The message it replies to. */
  replyTo: string | null;
  /** The post whose thread it is in. */
  thread: string | null;
}

/** An id of a message as a hint names it: 1 to 64 characters. */
function messageId(v: unknown): string | null {
  return typeof v === 'string' && v !== '' && [...v].length <= 64 ? v : null;
}

/** A hint's fields as signed, in this order: `id`, `at`, `n`, `w`, `to`, then `rp` and `th` where there are. */
export function hintFields(h: Hint): Record<string, unknown> {
  const to = once([...h.to].sort()).slice(0, HINT_TO_MOST);
  const f: Record<string, unknown> = { id: h.id, at: h.at, n: cut(h.name, NAME_MOST), w: once(h.kinds).map((k) => WIRE[k]), to };
  if (h.replyTo != null) f.rp = h.replyTo;
  if (h.thread != null) f.th = h.thread;
  return f;
}

/** A hint from its signed fields and signer; null where it isn't one. */
function hintOf(f: Record<string, unknown>, from: string): Hint | null {
  const id = messageId(f.id);
  const at = timeOf(f.at);
  if (id === null || at === null || typeof f.n !== 'string' || !Array.isArray(f.w) || !Array.isArray(f.to)) return null;
  const kinds = once(f.w.filter((w): w is string => typeof w === 'string' && w in KIND_OF).map((w) => KIND_OF[w]!));
  if (!kinds.length || f.to.length > HINT_TO_MOST || !f.to.every(isId)) return null;
  return { id, from, name: cut(f.n, NAME_MOST), at, kinds, to: [...f.to], replyTo: messageId(f.rp), thread: messageId(f.th) };
}

/** The text a hint is sealed as: its signed packet, then spaces to a multiple of {@link HINT_PAD} bytes. */
export function hintText(push: PushKeys, signer: Keys, hint: Hint): string {
  const t = signPacket(signer, push.scope, HINT_KIND, hintFields(hint));
  return t + ' '.repeat((HINT_PAD - (utf8(t).length % HINT_PAD)) % HINT_PAD);
}

/** `hint` signed by `signer` and sealed for the space's members: what goes to the relay as the frame's `h`. */
export function sealHint(push: PushKeys, signer: Keys, hint: Hint): Uint8Array {
  return seal(push.hintKey, hintText(push, signer, hint));
}

/** {@link sealHint} with a nonce of the caller's: for test vectors only. */
export function sealHintWithNonce(push: PushKeys, signer: Keys, hint: Hint, nonce: Uint8Array): Uint8Array {
  return sealWithNonce(push.hintKey, nonce, hintText(push, signer, hint));
}

/** Standard base64 with its padding, as bytes; null where it isn't. */
function fromBase64(s: string): Uint8Array | null {
  if (s.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(s)) return null;
  try {
    return Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
  } catch {
    return null;
  }
}

/**
 * What a pushed hint says, where it was sealed with these keys and signed by its writer; null otherwise. `sealed` is the
 * push's `h` as the relay hands it on (standard base64), or its bytes.
 */
export function openHint(push: PushKeys, sealed: string | Uint8Array): Hint | null {
  const bytes = typeof sealed === 'string' ? fromBase64(sealed) : sealed;
  const clear = bytes && openSealed(push.hintKey, bytes);
  if (!clear) return null;
  let text: string;
  try {
    text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(clear);
  } catch {
    return null;
  }
  const opened = openSigned(text.replace(/ +$/, ''), HINT_KIND, push.scope);
  return opened && hintOf(opened.fields, opened.writer);
}

/**
 * Whether `id` leads the space: its owner, or someone who may post and whose role outranks the one newcomers get. In a
 * feed that is whoever posts; in an open chat, its moderators and admins.
 */
export function isLeader(roster: Roster, id: string): boolean {
  if (roster.isOwner(id)) return true;
  // Nobody is ever named "": its role is the one newcomers get.
  return roster.can(id, 'chat') && roster.roleOf(id).rank > roster.roleOf('').rank;
}

/**
 * The message a message answers, whose writer a reply wakes: the one it replies to, else the comment or reply it is
 * under (`parent`), else the post whose thread it is in.
 */
export function parentOf(m: { replyTo: string | null; thread: string | null; parent?: string | null }): string | null {
  return m.replyTo ?? m.parent ?? m.thread;
}

/**
 * Whether a device that is `me`, holds `roster` and wants `wants` shows `hint`, and as what: a reply to it first, then a
 * leader's post; null where it doesn't. Never its own, a banned writer's, or one dated more than 5 minutes after `now`.
 */
export function hintShows(
  hint: Hint,
  o: { me: string; roster: Roster; wants: readonly PushKind[]; now?: number },
): PushKind | null {
  const now = o.now ?? Date.now();
  if (hint.from === o.me || o.roster.banned.has(hint.from) || hint.at > now + AHEAD_MOST_MS) return null;
  if (o.wants.includes('replyToMe') && hint.kinds.includes('replyToMe') && hint.to.includes(o.me)) return 'replyToMe';
  if (o.wants.includes('leaderPost') && hint.kinds.includes('leaderPost') && hint.thread === null && isLeader(o.roster, hint.from))
    return 'leaderPost';
  return null;
}

/** A device's registration for a space's pushes. */
export interface PushRegistration {
  platform: 'apns' | 'fcm';
  /** The token APNs or FCM gave the app. */
  token: string;
  /** What it wants to be woken for. */
  wants: readonly PushKind[];
  /** APNs only: `sandbox` or `production` (the relay's default where none). */
  env?: string;
  /** APNs only: the app's bundle id, the push's topic. */
  app?: string;
  /** APNs only: `bg` (a background push, the default) or `nse` (an alert a notification service extension opens). */
  ios?: string;
}

/** Whether a device token can be one: 1 to {@link TOKEN_MOST} printable ASCII characters, no spaces. */
export function tokenOk(t: string): boolean {
  return t.length > 0 && t.length <= TOKEN_MOST && /^[\x21-\x7e]*$/.test(t);
}

/**
 * The frame that registers this device, of the install `me`, for `push`'s scope: with `me`'s reply bucket where it
 * wants replies. Throws where the registration can't be one.
 */
export function regFrame(push: PushKeys, reg: PushRegistration, me: string): Record<string, unknown> {
  if (!tokenOk(reg.token)) throw new Error(`a device token is 1 to ${TOKEN_MOST} printable characters`);
  if (reg.platform !== 'apns' && reg.platform !== 'fcm') throw new Error('a platform is apns or fcm');
  const wants = KINDS.filter((k) => reg.wants.includes(k));
  if (!wants.length) throw new Error('nothing to be woken for');
  const f: Record<string, unknown> = { push: 'reg', s: push.scope, st: push.token, p: reg.platform, tok: reg.token, w: wants.map((k) => WIRE[k]) };
  if (wants.includes('replyToMe')) f.rb = push.bucket(me);
  for (const k of ['env', 'app', 'ios'] as const) if (reg[k] != null) f[k] = reg[k];
  return f;
}

/** The frame that unregisters this device: from one scope, or from every one where `scope` is null (signing out). */
export function unregFrame(scope: string | null): Record<string, unknown> {
  return scope === null ? { push: 'unreg' } : { push: 'unreg', s: scope };
}

/** The frame that hands the relay a hint: its kinds and buckets in the clear, the rest sealed. */
export function hintFrame(push: PushKeys, hint: Hint, sealed: Uint8Array): Record<string, unknown> {
  const f: Record<string, unknown> = { push: 'hint', s: push.scope, st: push.token, w: once(hint.kinds).map((k) => WIRE[k]) };
  if (hint.kinds.includes('replyToMe')) f.rb = push.buckets(hint.to);
  f.h = base64(sealed);
  return f;
}

/**
 * The hint for a message `me` just sent, where it may wake anyone: a leader's post, or a reply to `parentWriter` (the
 * writer of {@link parentOf}, where that message is held here and isn't `me`'s). Null where it wakes nobody.
 */
export function hintFor(
  m: { id: string; name: string; at: number; replyTo: string | null; thread: string | null },
  me: string,
  roster: Roster,
  parentWriter: string | null,
): Hint | null {
  const kinds: PushKind[] = [];
  if (m.thread === null && isLeader(roster, me)) kinds.push('leaderPost');
  const to = parentWriter !== null && parentWriter !== me && isId(parentWriter) ? [parentWriter] : [];
  if (to.length) kinds.push('replyToMe');
  if (!kinds.length) return null;
  return { id: m.id, from: me, name: m.name, at: m.at, kinds, to, replyTo: m.replyTo, thread: m.thread };
}

/** How long the relay has to answer a registration. */
const ANSWER_IN = 10_000;

/**
 * Says `frame` (a `reg` or `unreg`) and waits for the relay's answer: `{"push":"ok"}` or `{"push":"err"}` about it.
 * Throws where the relay doesn't send pushes (its hello didn't say `push`), refuses, or doesn't answer in time.
 */
export async function askRelay(hub: Hub, frame: Record<string, unknown>): Promise<void> {
  if (!hub.info.push) throw new Error('the relay refused: this relay sends no pushes');
  const about = frame.push;
  const scope = frame.s;
  const answer = hub.next<true>((e) => {
    if (e.type === 'closed') throw new Error('the connection closed');
    if (e.type !== 'text' || e.json.about !== about || e.json.s !== scope) return undefined;
    if (e.json.push === 'ok') return true;
    if (e.json.push === 'err') throw new Error(`the relay refused: ${typeof e.json.err === 'string' ? e.json.err : 'push'}`);
    return undefined;
  }, ANSWER_IN);
  hub.sendJson(frame);
  await answer;
}

/** Takes this device off every space's pushes: for signing out, before the hub is closed. */
export function unregisterAllPush(hub: Hub): Promise<void> {
  return askRelay(hub, unregFrame(null));
}
