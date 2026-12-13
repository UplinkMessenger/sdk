/**
 * Pinned messages and comments turned off (`PROTOCOL.md`, "Pinned messages" and "Comments turned off"): what a reader
 * keeps of each signed packet, and what counts by the roster held. The chat ({@link SpaceChat}) says and hears them.
 */
import type { Roster } from './roster.ts';
import { first } from './text.ts';

/** The most messages pinned at once. */
export const PINS_MOST = 20;
/** The most signers whose pin lists are kept. */
export const PIN_SIGNERS_MOST = 64;
/** The most signers whose comment switches are kept on one post. */
export const SWITCH_SIGNERS_MOST = 20;
/** The most posts whose comment switches are kept. */
export const SWITCH_POSTS_MOST = 5000;

/** A signed pin list: the whole ordered list its signer pinned. */
export interface PinList {
  by: string;
  ids: string[];
  at: number;
  /** The signed packet, to hand on. */
  packet: string;
}

/** A signed switch turning comments on post `id` on or off. */
export interface CommentSwitch {
  id: string;
  by: string;
  on: boolean;
  at: number;
  packet: string;
}

/** Whether `v` is a message id as a pin list or a switch names one: 1 to 64 characters. */
export function isMessageId(v: unknown): v is string {
  return typeof v === 'string' && v !== '' && first(v, 64) === v;
}

/** A pin list's `ids`: 0 to {@link PINS_MOST} message ids, each once; null for anything else. */
export function pinIdsOf(v: unknown): string[] | null {
  if (!Array.isArray(v) || v.length > PINS_MOST) return null;
  const seen = new Set<string>();
  for (const x of v) {
    if (!isMessageId(x) || seen.has(x)) return null;
    seen.add(x);
  }
  return [...(v as string[])];
}

/** Strings by their Unicode scalar values, as Rust and Go compare them (not by UTF-16 code units). */
function byScalars(a: string, b: string): number {
  const x = Array.from(a);
  const y = Array.from(b);
  for (let i = 0; i < Math.min(x.length, y.length); i++) {
    const d = x[i]!.codePointAt(0)! - y[i]!.codePointAt(0)!;
    if (d) return d;
  }
  return x.length - y.length;
}

/** Whether `a` comes after `b`: later, or as late and its packet's text sorts last. */
function later(a: { at: number; packet: string }, b: { at: number; packet: string }): boolean {
  return a.at > b.at || (a.at === b.at && byScalars(a.packet, b.packet) > 0);
}

/** Whether `id` may pin: the owner, or someone not banned who may manage messages. */
export function mayPin(r: Roster, id: string): boolean {
  return r.isOwner(id) || r.can(id, 'manageMessages');
}

/**
 * Whether `by` may turn comments on a post by `writer` on or off: its writer (not banned), the owner, or someone above
 * the writer who may manage messages.
 */
export function mayTurnComments(r: Roster, by: string, writer: string): boolean {
  if (by === writer) return !r.banned.has(by);
  return r.isOwner(by) || (r.can(by, 'manageMessages') && r.outranks(by, writer));
}

/** The pin lists kept: each signer's newest. */
export class PinBook {
  /** By signer, the one heard longest ago first. */
  #lists = new Map<string, PinList>();

  /** Keeps `l` where it is the newest of its signer's. Answers whether it was kept. */
  take(l: PinList, roster: Roster): boolean {
    const had = this.#lists.get(l.by);
    if (had && !later(l, had)) return false;
    this.#lists.delete(l.by);
    this.#lists.set(l.by, l);
    while (this.#lists.size > PIN_SIGNERS_MOST) {
      // One the roster doesn't let pin goes first; only where there is none, the one heard longest ago.
      let out: string | undefined;
      for (const by of this.#lists.keys()) if (!mayPin(roster, by)) { out = by; break; }
      this.#lists.delete(out ?? this.#lists.keys().next().value!);
    }
    return true;
  }

  /** The list that counts by `roster`: the newest from a signer who may pin. */
  current(roster: Roster): PinList | null {
    let best: PinList | null = null;
    for (const l of this.#lists.values()) if (mayPin(roster, l.by) && (best === null || later(l, best))) best = l;
    return best;
  }
}

/** The comment switches kept: for each post and signer, the newest. */
export class SwitchBook {
  /** By post, the one heard longest ago first; in each, by signer, the same. */
  #posts = new Map<string, Map<string, CommentSwitch>>();

  /** Keeps `s` where it is the newest of its signer's on its post. Answers whether it was kept. */
  take(s: CommentSwitch): boolean {
    const of = this.#posts.get(s.id) ?? new Map<string, CommentSwitch>();
    const had = of.get(s.by);
    if (had && !later(s, had)) return false;
    of.delete(s.by);
    of.set(s.by, s);
    while (of.size > SWITCH_SIGNERS_MOST) of.delete(of.keys().next().value!);
    this.#posts.delete(s.id);
    this.#posts.set(s.id, of);
    while (this.#posts.size > SWITCH_POSTS_MOST) this.#posts.delete(this.#posts.keys().next().value!);
    return true;
  }

  /** The switches kept on post `id`. */
  of(id: string): CommentSwitch[] {
    return [...(this.#posts.get(id)?.values() ?? [])];
  }

  /** The posts with switches kept. */
  posts(): string[] {
    return [...this.#posts.keys()];
  }
}

/**
 * Whether comments on `post` are open at time `at`: the switch that counts with the greatest `at` no later than this one
 * is on, or there is none. A post sent with comments off (`nc`) counts as its writer's off switch at its own time, and
 * sorts before any packet as late. In a channel with comments off (`channelOff`), they are off until a switch turns them on.
 */
export function commentsOpenAt(
  post: { from: string; at: number; noComments?: boolean },
  switches: readonly CommentSwitch[],
  roster: Roster,
  at: number,
  channelOff = false,
): boolean {
  // A channel with comments off: an off switch by the owner before any other.
  let best: { on: boolean; at: number; packet: string | null } | null = channelOff ? { on: false, at: -Infinity, packet: null } : null;
  if (post.noComments && post.at <= at && mayTurnComments(roster, post.from, post.from)) best = { on: false, at: post.at, packet: null };
  for (const s of switches) {
    if (s.at > at || !mayTurnComments(roster, s.by, post.from)) continue;
    if (best === null || s.at > best.at || (s.at === best.at && (best.packet === null || byScalars(s.packet, best.packet) > 0))) best = s;
  }
  return best?.on ?? true;
}
