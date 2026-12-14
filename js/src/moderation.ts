/**
 * Moderation (`PROTOCOL.md`, "Moderation"): who may act on whom by the roster held, and what a reader keeps of the
 * signed packets that hide a message for review (`hide`), time a member out (`tmo`), ban without signing the roster
 * (`ban`) and say where reports go (`rkeys`). The chat ({@link SpaceChat}) says and hears them.
 */
import { type Keys, concat, conversationKey, derive, fromHex, idOf, open, seal, toHex, utf8 } from './crypto.ts';
import { isObject, parse, stringify } from './json.ts';
import { isChannelId } from './groups.ts';
import { isMessageId } from './pins.ts';
import type { Roster } from './roster.ts';
import { openSigned } from './signed.ts';
import { cut, isHex, isId, timeOf } from './text.ts';

type Json = Record<string, unknown>;
const isKey = (s: unknown): s is string => isHex(s, 66) && (s.startsWith('02') || s.startsWith('03'));

/** A timeout that lasts until it is lifted: 2^53 − 1. */
export const TIMEOUT_FOREVER = Number.MAX_SAFE_INTEGER;
/** The most signers whose hide switches are kept on one message. */
export const HIDE_SIGNERS_MOST = 20;
/** The most messages whose hide switches are kept. */
export const HIDE_MESSAGES_MOST = 5000;
/** The most `tmo` (or `ban`) packets kept for one member and scope. */
export const MOD_PACKETS_MOST = 64;
/** The most members (and scopes) whose `tmo` or `ban` packets are kept. */
export const MOD_MEMBERS_MOST = 10_000;
/** The most messages kept aside because their writer was timed out when they wrote them. */
export const TIMED_OUT_ASIDE_MOST = 1000;
/** The most keys reports go to. */
export const REPORT_KEYS_MOST = 8;
/** The most reports a library sends in a minute, in one space. */
export const REPORTS_PER_MINUTE = 10;
/** The most reports a receiver keeps (one for each reporter and target). */
export const REPORTS_KEPT_MOST = 5000;
/** The most characters of a reason given with a timeout or a ban. */
export const REASON_MOST = 200;
/** The most characters of a report's note. */
export const NOTE_MOST = 500;
/** What a report may say is wrong. */
export const REPORT_REASONS = ['spam', 'abuse', 'scam', 'impersonation', 'other'] as const;
export type ReportReason = (typeof REPORT_REASONS)[number];

/** The category a message hidden by a moderator is held under (`AutomodVerdict.reasons`). */
export const MODERATOR_CATEGORY = 'moderator' as const;

// --- who may -----------------------------------------------------------------------------------------------------------

/** Whether `by` may delete a message `writer` wrote: its writer, the owner, or one above the writer who manages messages. */
export function mayDeleteBy(r: Roster, by: string, writer: string): boolean {
  return by === writer || r.isOwner(by) || (r.can(by, 'manageMessages') && r.outranks(by, writer));
}

/** Whether `by` may hide a message `writer` wrote for review: as deleting, never one's own. */
export function mayHideBy(r: Roster, by: string, writer: string): boolean {
  return by !== writer && (r.isOwner(by) || (r.can(by, 'manageMessages') && r.outranks(by, writer)));
}

/** Whether `by` may time `to` out: the owner, or one above them who may mute others. */
export function mayTimeoutBy(r: Roster, by: string, to: string): boolean {
  return by !== to && !r.isOwner(to) && (r.isOwner(by) || (r.can(by, 'muteOthers') && r.outranks(by, to)));
}

/**
 * Whether `by` may ban `to`: the owner, or one above them who may ban. Judged by the roster's own bans alone (not by
 * `ban` packets), so that two `ban` packets never decide each other.
 */
export function mayBanBy(r: Roster, by: string, to: string): boolean {
  if (by === to || r.isOwner(to)) return false;
  if (r.isOwner(by)) return true;
  return r.hasOwner && !r.banned.has(by) && r.roleOf(by).perms.has('ban') && r.outranks(by, to);
}

/** Whether `by` may put `to` out of a room open to anyone with its link: one above them who may remove members. */
export function mayRemoveBy(r: Roster, by: string, to: string): boolean {
  return r.can(by, 'removeMembers') && r.outranks(by, to);
}

/** Whether `by` may give `to` role `role`: the owner or an admin; admin only the owner gives; nobody changes the owner's. */
export function maySetRoleBy(r: Roster, by: string, to: string, role: string): boolean {
  if (!r.canManage(by) || r.isOwner(to)) return false;
  return role === 'admin' ? r.isOwner(by) : true;
}

/** Whether `by` may say where reports go: the owner, or an admin. */
export function maySetReportKeysBy(r: Roster, by: string): boolean {
  return r.canManage(by);
}

// --- what a reader keeps -----------------------------------------------------------------------------------------------

/** Strings by their Unicode scalar values, as Rust and Go compare them (not by UTF-16 code units). */
export function byScalars(a: string, b: string): number {
  const x = Array.from(a);
  const y = Array.from(b);
  for (let i = 0; i < Math.min(x.length, y.length); i++) {
    const d = x[i]!.codePointAt(0)! - y[i]!.codePointAt(0)!;
    if (d) return d;
  }
  return x.length - y.length;
}

/** Whether `a` comes after `b`: later, or as late and its packet's text sorts last. */
export function later(a: { at: number; packet: string }, b: { at: number; packet: string }): boolean {
  return a.at > b.at || (a.at === b.at && byScalars(a.packet, b.packet) > 0);
}

/** A signed switch hiding message `id` for review (`on`), or showing it again. */
export interface HideSwitch {
  id: string;
  by: string;
  on: boolean;
  at: number;
  packet: string;
}

/** A signed timeout of member `to`, in channel `ch` (or everywhere, null), until `until` (0: lifted). */
export interface Timeout {
  to: string;
  ch: string | null;
  until: number;
  at: number;
  by: string;
  reason: string | null;
  packet: string;
}

/** A signed ban of member `to` (`on`), or its lifting, by one who may ban but may not sign the roster. */
export interface BanSwitch {
  to: string;
  on: boolean;
  at: number;
  by: string;
  reason: string | null;
  packet: string;
}

/** A signed list of the keys reports go to. */
export interface ReportKeys {
  keys: string[];
  at: number;
  by: string;
  packet: string;
}

/** The hide switches kept: for each message and signer, the newest. */
export class HideBook {
  #messages = new Map<string, Map<string, HideSwitch>>();

  /** Keeps `s` where it is the newest of its signer's on its message. Answers whether it was kept. */
  take(s: HideSwitch): boolean {
    const of = this.#messages.get(s.id) ?? new Map<string, HideSwitch>();
    const had = of.get(s.by);
    if (had && !later(s, had)) return false;
    of.delete(s.by);
    of.set(s.by, s);
    while (of.size > HIDE_SIGNERS_MOST) of.delete(of.keys().next().value!);
    this.#messages.delete(s.id);
    this.#messages.set(s.id, of);
    while (this.#messages.size > HIDE_MESSAGES_MOST) this.#messages.delete(this.#messages.keys().next().value!);
    return true;
  }

  of(id: string): HideSwitch[] {
    return [...(this.#messages.get(id)?.values() ?? [])];
  }

  ids(): string[] {
    return [...this.#messages.keys()];
  }

  /** The newest switch on message `id` (by `writer`) that counts by `r`; null where none does. */
  current(r: Roster, id: string, writer: string): HideSwitch | null {
    let best: HideSwitch | null = null;
    for (const s of this.of(id)) if (mayHideBy(r, s.by, writer) && (best === null || later(s, best))) best = s;
    return best;
  }
}

/**
 * Signed packets about members kept in lots, one lot for each member and scope (`tmo`: member and channel; `ban`:
 * member), the oldest heard going first: what counts at a time is the latest that counts no later than it.
 */
class Lots<T extends { at: number; packet: string; by: string }> {
  #lots = new Map<string, T[]>();

  take(key: string, x: T): boolean {
    const lot = this.#lots.get(key) ?? [];
    if (lot.some((y) => y.packet === x.packet)) return false;
    lot.push(x);
    while (lot.length > MOD_PACKETS_MOST) lot.shift();
    this.#lots.delete(key);
    this.#lots.set(key, lot);
    while (this.#lots.size > MOD_MEMBERS_MOST) this.#lots.delete(this.#lots.keys().next().value!);
    return true;
  }

  of(key: string): T[] {
    return this.#lots.get(key) ?? [];
  }

  all(): T[] {
    return [...this.#lots.values()].flat();
  }

  /** The latest of `key`'s lot no later than `at` for which `counts` holds. */
  latest(key: string, at: number, counts: (x: T) => boolean): T | null {
    let best: T | null = null;
    for (const x of this.of(key)) if (x.at <= at && counts(x) && (best === null || later(x, best))) best = x;
    return best;
  }
}

const scopeKey = (to: string, ch: string | null) => `${to}|${ch ?? ''}`;

/** The timeouts kept. */
export class TimeoutBook {
  #lots = new Lots<Timeout>();

  take(t: Timeout): boolean {
    return this.#lots.take(scopeKey(t.to, t.ch), t);
  }

  /** Every timeout kept, to hand on. */
  all(): Timeout[] {
    return this.#lots.all();
  }

  /** Every timeout kept of member `to` in scope `ch`. */
  of(to: string, ch: string | null): Timeout[] {
    return this.#lots.of(scopeKey(to, ch));
  }

  /** The timeout of scope `ch` that holds `to` at time `at` by `r`, or null. */
  #in(r: Roster, to: string, ch: string | null, at: number): Timeout | null {
    const t = this.#lots.latest(scopeKey(to, ch), at, (x) => mayTimeoutBy(r, x.by, to));
    return t !== null && t.until > at ? t : null;
  }

  /**
   * The timeout that holds `to` at time `at` in channel `ch` (null: the group's own room, or a space with no channels):
   * one of the whole group, or one of that channel. Null where neither does.
   */
  at(r: Roster, to: string, ch: string | null, at: number): Timeout | null {
    const all = this.#in(r, to, null, at);
    const one = ch === null ? null : this.#in(r, to, ch, at);
    if (!all) return one;
    if (!one) return all;
    return one.until > all.until ? one : all;
  }

  /** The newest timeout of `to` in scope `ch` (lifted or not), for stamping the next. */
  newest(to: string, ch: string | null): Timeout | null {
    let best: Timeout | null = null;
    for (const x of this.of(to, ch)) if (best === null || later(x, best)) best = x;
    return best;
  }

  /** The members with timeouts kept. */
  members(): string[] {
    return [...new Set(this.all().map((t) => t.to))];
  }
}

/** The `ban` packets kept. */
export class BanBook {
  #lots = new Lots<BanSwitch>();

  take(b: BanSwitch): boolean {
    return this.#lots.take(b.to, b);
  }

  all(): BanSwitch[] {
    return this.#lots.all();
  }

  /** Whether `to` is banned by a `ban` packet that counts by `r`: the latest that counts says so. */
  current(r: Roster, to: string): BanSwitch | null {
    const b = this.#lots.latest(to, Number.MAX_SAFE_INTEGER, (x) => mayBanBy(r, x.by, to));
    return b?.on ? b : null;
  }

  newest(to: string): BanSwitch | null {
    let best: BanSwitch | null = null;
    for (const x of this.#lots.of(to)) if (best === null || later(x, best)) best = x;
    return best;
  }

  /** Everyone banned by a `ban` packet that counts by `r`. */
  banned(r: Roster): Set<string> {
    const out = new Set<string>();
    for (const to of new Set(this.all().map((b) => b.to))) if (this.current(r, to)) out.add(to);
    return out;
  }
}

/** The report key lists kept: each signer's newest. */
export class ReportKeysBook {
  #lists = new Map<string, ReportKeys>();

  take(l: ReportKeys): boolean {
    const had = this.#lists.get(l.by);
    if (had && !later(l, had)) return false;
    this.#lists.delete(l.by);
    this.#lists.set(l.by, l);
    while (this.#lists.size > 64) this.#lists.delete(this.#lists.keys().next().value!);
    return true;
  }

  /** The newest list from one who may say where reports go. */
  current(r: Roster): ReportKeys | null {
    let best: ReportKeys | null = null;
    for (const l of this.#lists.values()) if (maySetReportKeysBy(r, l.by) && (best === null || later(l, best))) best = l;
    return best;
  }
}

// --- reading the packets -----------------------------------------------------------------------------------------------

/** A reason as written: a string, trimmed and cut to {@link REASON_MOST}; null for anything else or empty. */
export function reasonOf(v: unknown, most = REASON_MOST): string | null {
  if (typeof v !== 'string') return null;
  const s = cut(v.trim(), most);
  return s === '' ? null : s;
}

/** A list of report keys: 0 to {@link REPORT_KEYS_MOST} keys (66 lowercase hex), each once; null for anything else. */
export function reportKeysOf(v: unknown): string[] | null {
  if (!Array.isArray(v) || v.length > REPORT_KEYS_MOST) return null;
  if (!v.every(isKey) || new Set(v).size !== v.length) return null;
  return [...(v as string[])];
}


// --- reports -----------------------------------------------------------------------------------------------------------

/** What a report is about: one message, or one member. */
export type ReportTarget = { message: string } | { member: string };

/** A report as its receiver reads it. */
export interface Report {
  /** The reporter's id, and key (66 hex). */
  from: string;
  fromKey: string;
  /** The space's chat room, and the channel, where it was said in one. */
  room: string;
  channel: string | null;
  target: ReportTarget;
  reason: ReportReason;
  note: string | null;
  /** What the message said, signed by its writer ({@link verifyEvidence}); null where none was sent. */
  evidence: string | null;
  at: number;
}

/** What evidence shows, checked: the message's writer, its id and its words as last edited. */
export interface Evidence {
  from: string;
  id: string;
  text: string;
}

function reportKey(mine: Keys, theirs: Uint8Array): Uint8Array {
  return derive(conversationKey(mine, theirs), 'uplink report');
}

/** A report: the reporter's key (33 bytes), then `json` sealed to `to` (66 hex). Sent to `to`'s name on the hub. */
export function sealReport(from: Keys, to: string, json: Json): Uint8Array {
  return concat(from.public, seal(reportKey(from, fromHex(to)), utf8(stringify(json))));
}

/**
 * The evidence for a message: its signed packet, and its latest signed edit where it has one, as a JSON list of their
 * texts. Null for a message that isn't signed.
 */
export function evidenceOf(m: { packet: string | null; editPacket: string | null }): string | null {
  if (!m.packet) return null;
  return stringify(m.editPacket ? [m.packet, m.editPacket] : [m.packet]);
}

/**
 * Checks evidence ({@link evidenceOf}) for a message said in `room`: its packet signed by its writer, and its edit, where
 * there is one, by the same writer of the same message. Null where it doesn't check out.
 */
export function verifyEvidence(text: string, room: string): Evidence | null {
  let v: unknown;
  try {
    v = parse(text);
  } catch {
    return null;
  }
  if (!Array.isArray(v) || v.length < 1 || v.length > 2 || !v.every((x) => typeof x === 'string')) return null;
  const msg = openSigned(v[0] as string, 'msg', room);
  if (!msg || typeof msg.fields.id !== 'string' || !isMessageId(msg.fields.id)) return null;
  let words = typeof msg.fields.x === 'string' ? msg.fields.x : '';
  if (v.length === 2) {
    const ed = openSigned(v[1] as string, 'edit', room);
    if (!ed || ed.writer !== msg.writer || ed.fields.id !== msg.fields.id || typeof ed.fields.x !== 'string') return null;
    words = ed.fields.x;
  }
  return { from: msg.writer, id: msg.fields.id, text: words };
}

/** The report in a packet the hub handed `me` from `from`; null where it isn't one. */
export function openReport(me: Keys, from: string, payload: Uint8Array): Report | null {
  if (payload.length < 33 + 28) return null;
  const by = payload.slice(0, 33);
  const byHex = toHex(by);
  if (!isKey(byHex) || idOf(by) !== from) return null;
  let clear: Uint8Array | null;
  try {
    clear = open(reportKey(me, by), payload.subarray(33));
  } catch {
    return null;
  }
  if (!clear) return null;
  let j: unknown;
  try {
    j = parse(new TextDecoder('utf-8', { fatal: true }).decode(clear));
  } catch {
    return null;
  }
  return reportOf(j, from, byHex);
}

/** A report's JSON, read: null where it isn't one. */
export function reportOf(j: unknown, from: string, fromKey: string): Report | null {
  if (!isObject(j) || j.t !== 'report' || !isHex(j.rm, 32)) return null;
  const at = timeOf(j.at);
  if (at === null) return null;
  let target: ReportTarget;
  if (isObject(j.tg) && isMessageId(j.tg.m) && j.tg.u === undefined) target = { message: j.tg.m };
  else if (isObject(j.tg) && isId(j.tg.u) && j.tg.m === undefined) target = { member: j.tg.u };
  else return null;
  if (j.ch !== undefined && !isChannelId(j.ch)) return null;
  const reason = (REPORT_REASONS as readonly unknown[]).includes(j.r) ? (j.r as ReportReason) : 'other';
  return {
    from,
    fromKey,
    room: j.rm,
    channel: (j.ch as string | undefined) ?? null,
    target,
    reason,
    note: reasonOf(j.nt, NOTE_MOST),
    evidence: typeof j.ev === 'string' ? j.ev : null,
    at,
  };
}

/** The key a receiver keeps one report under: its reporter and its target. */
export function reportDedupeKey(r: Report): string {
  return `${r.from}|${r.room}|${'message' in r.target ? `m:${r.target.message}` : `u:${r.target.member}`}`;
}

