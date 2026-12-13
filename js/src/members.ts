/**
 * Members-only spaces (`PROTOCOL.md`, "Members-only spaces"): a signed member list, keys that change with every removal
 * (epochs), each handed to each member alone, and a history policy that says which old epochs a newcomer is given.
 *
 * Everything here is pure and runtime-neutral (no Node modules), so it runs in a browser, in React Native's Hermes, in
 * Node, and is what a relay calls to check a list ({@link MemberList.replaces}, {@link MemberList.admits}).
 *
 * - Every packet in a members-only room is `epoch (4 bytes, big-endian) ‖ sealed` ({@link sealFrame}). Epoch 0 is
 *   sealed with the space's own key, made from its seed, and carries only the list, its pages and key boxes; every other
 *   epoch has a random key.
 * - A box ({@link sealBox}) gives one member one epoch's key: sealed under a key only its issuer and that member can make.
 * - The list is signed by the owner or by an admin it names (`a`, each with the owner's grant), so a relay checks it
 *   without the roster.
 */
import { type Keys, concat, conversationKey, derive, fromHex, idOf, open, randomBytes, seal, sealWithNonce, sha256, toHex, utf8, verify } from './crypto.ts';
import { isObject, parse, sortedMap, stringify } from './json.ts';
import { Roster } from './roster.ts';
import { TIME_MOST, VERSION_MOST, intIn, isHex, isId, timeOf } from './text.ts';

type Json = Record<string, unknown>;

/** The most members a list holds. */
export const MEMBERS_MOST = 20_000;
/** Members in one page of a list. */
export const PAGE_MOST = 400;
/** The most removed in one update, named in its `out`. */
export const OUT_MOST = 1_000;
/** The most days a `lastDays` policy reaches back. */
export const DAYS_MOST = 36_500;
/** A day, in milliseconds. */
export const DAY_MS = 86_400_000;
/** Boxes in one `mkeys` packet (each about 190 bytes as said). */
export const BOXES_AT_ONCE = 200;
/** The most boxes in an invite: the newest; the rest are asked for. */
export const INVITE_BOXES_MOST = 200;

/** Which old epochs a newcomer is given: every one, none before they joined, or those of the last `days` days. */
export type HistoryPolicy = { kind: 'all' } | { kind: 'fromJoin' } | { kind: 'lastDays'; days: number };

/** A member: their public key (66 hex), the epoch they joined in and when (ms). */
export interface Member {
  key: string;
  id: string;
  joinEpoch: number;
  joinedAt: number;
}

/** An epoch's key and when it began. */
export interface EpochKey {
  key: Uint8Array;
  at: number;
}

const isKey = (s: unknown): s is string => isHex(s, 66) && (s.startsWith('02') || s.startsWith('03'));

/** The 16 bytes a members-only chat room is made from (its `base`), as hex. */
export function membersBase(seed: string): string {
  return toHex(derive(fromHex(seed), 'hangout room').slice(0, 16));
}

/**
 * A members-only space's chat room: bound to its owner as a read-only room is, so no one else can open it first on the
 * hub. `sha256("ghost-members|" ‖ base ‖ owner)`, its first 16 bytes as hex.
 */
export function membersRoom(base: string, owner: string): string {
  return toHex(sha256(concat(utf8('ghost-members|'), fromHex(base), fromHex(owner))).slice(0, 16));
}

/** A member's entry as a list's pages say it: `[key, joinEpoch, joinedAt]`. */
export function memberEntry(m: Member): [string, number, number] {
  return [m.key, m.joinEpoch, m.joinedAt];
}

/** A member from a page's entry; null where it isn't one. */
export function memberOf(e: unknown): Member | null {
  if (!Array.isArray(e) || e.length !== 3 || !isKey(e[0])) return null;
  const j = intIn(e[1], 1, VERSION_MOST);
  const at = timeOf(e[2]);
  if (j === null || at === null) return null;
  return { key: e[0], id: idOf(fromHex(e[0])), joinEpoch: j, joinedAt: at };
}

/** The members in the order a list holds them: by key. */
export function sortMembers(ms: Iterable<Member>): Member[] {
  return [...ms].sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
}

/** What a list's `d` is: the SHA-256 of all its entries, sorted by key, as one JSON array. */
export function membersDigest(ms: Iterable<Member>): string {
  return toHex(sha256(utf8(stringify(sortMembers(ms).map(memberEntry)))));
}

/** A policy as a list says it. */
function policyWire(p: HistoryPolicy): [string, number | undefined] {
  return p.kind === 'lastDays' ? ['lastDays', p.days] : [p.kind, undefined];
}

/** A policy from `{kind}` or the shorthands `'all'`, `'fromJoin'`, `{lastDays: n}`. Throws where it isn't one. */
export function historyPolicy(p: HistoryPolicy | 'all' | 'fromJoin' | { lastDays: number }): HistoryPolicy {
  if (p === 'all' || p === 'fromJoin') return { kind: p };
  if ('lastDays' in p) p = { kind: 'lastDays', days: p.lastDays };
  if (p.kind === 'all' || p.kind === 'fromJoin') return { kind: p.kind };
  if (p.kind === 'lastDays' && intIn(p.days, 1, DAYS_MOST) !== null) return { kind: 'lastDays', days: p.days };
  throw new Error(`a history policy is all, fromJoin, or lastDays of 1 to ${DAYS_MOST} days`);
}

/**
 * The epochs a member is owed (`epochs`: every epoch's number and start, any order), as `policy` says: all of them; from
 * the one they joined in; or, for `lastDays`, also those that ended less than that many days before they joined. An
 * admin of the list is owed every one, to hand them on.
 */
export function owedEpochs(policy: HistoryPolicy, member: { joinEpoch: number; joinedAt: number }, epochs: { e: number; at: number }[], manager = false): number[] {
  const sorted = [...epochs].filter((x) => x.e > 0).sort((a, b) => a.e - b.e);
  const out: number[] = [];
  sorted.forEach((x, i) => {
    const end = sorted[i + 1]?.at ?? Infinity;
    const owed =
      manager ||
      policy.kind === 'all' ||
      x.e >= member.joinEpoch ||
      (policy.kind === 'lastDays' && end > member.joinedAt - policy.days * DAY_MS);
    if (owed) out.push(x.e);
  });
  return out;
}

/**
 * A members-only space's member list, signed. Its members are in pages ({@link MemberList.pages}) checked against `d`.
 */
export class MemberList {
  readonly room: string;
  readonly version: number;
  /** The current key epoch, and when it began. */
  readonly epoch: number;
  readonly epochAt: number;
  readonly policy: HistoryPolicy;
  readonly count: number;
  readonly digest: string;
  /** Who this update removed. */
  readonly out: readonly string[];
  /** Who besides the owner may sign the list: id → the owner's grant (form 2's, {@link Roster.grantMessageIn}). */
  readonly admins: ReadonlyMap<string, string>;
  readonly by: string;
  readonly byKey: string;
  readonly sig: string;

  constructor(
    room: string, version: number, epoch: number, epochAt: number, policy: HistoryPolicy, count: number, digest: string,
    out: readonly string[], admins: ReadonlyMap<string, string>, by: string, byKey: string, sig: string,
  ) {
    this.room = room;
    this.version = version;
    this.epoch = epoch;
    this.epochAt = epochAt;
    this.policy = policy;
    this.count = count;
    this.digest = digest;
    this.out = out;
    this.admins = admins;
    this.by = by;
    this.byKey = byKey;
    this.sig = sig;
  }

  #body(): Map<string, unknown> {
    const [h, hd] = policyWire(this.policy);
    const m = new Map<string, unknown>([
      ['rm', this.room],
      ['v', this.version],
      ['ke', this.epoch],
      ['ka', this.epochAt],
      ['h', h],
    ]);
    if (hd !== undefined) m.set('hd', hd);
    m.set('n', this.count);
    m.set('d', this.digest);
    m.set('out', [...this.out]);
    m.set('a', sortedMap(new Map(this.admins)));
    m.set('by', this.by);
    m.set('k', this.byKey);
    return m;
  }

  /** What is signed: `ghost-hangout members v1|` and the list's JSON, its signer in it. */
  signedBytes(): Uint8Array {
    return utf8(`ghost-hangout members v1|${stringify(this.#body())}`);
  }

  /** As said, ready for {@link stringify}. */
  toJson(): Map<string, unknown> {
    const b = this.#body();
    b.set('s', this.sig);
    return b;
  }

  /** Signs a list with these fields. */
  static sign(keys: Keys, f: { room: string; version: number; epoch: number; epochAt: number; policy: HistoryPolicy; members: Iterable<Member>; out: Iterable<string>; admins: ReadonlyMap<string, string> }): MemberList {
    const members = [...f.members];
    const unsigned = new MemberList(
      f.room, f.version, f.epoch, f.epochAt, f.policy, members.length, membersDigest(members), [...new Set(f.out)].sort(),
      sortedMap(new Map(f.admins)), keys.id, keys.publicHex, '',
    );
    const sig = toHex(keys.sign(unsigned.signedBytes()));
    return new MemberList(f.room, f.version, f.epoch, f.epochAt, f.policy, unsigned.count, unsigned.digest, unsigned.out, unsigned.admins, keys.id, keys.publicHex, sig);
  }

  /** A list from its JSON, read strictly: every field there and in range, nothing else. Not yet checked: {@link replaces}. */
  static fromJson(o: unknown): MemberList | null {
    if (!isObject(o)) return null;
    const known = new Set(['rm', 'v', 'ke', 'ka', 'h', 'hd', 'n', 'd', 'out', 'a', 'by', 'k', 's']);
    if (Object.keys(o).some((k) => !known.has(k))) return null;
    const version = intIn(o.v, 1, TIME_MOST);
    const epoch = intIn(o.ke, 1, VERSION_MOST);
    const epochAt = timeOf(o.ka);
    const count = intIn(o.n, 0, MEMBERS_MOST);
    if (!isHex(o.rm, 32) || version === null || epoch === null || epochAt === null || count === null) return null;
    let policy: HistoryPolicy;
    if (o.h === 'all' || o.h === 'fromJoin') {
      if (o.hd !== undefined) return null;
      policy = { kind: o.h };
    } else if (o.h === 'lastDays') {
      const days = intIn(o.hd, 1, DAYS_MOST);
      if (days === null) return null;
      policy = { kind: 'lastDays', days };
    } else return null;
    if (!isHex(o.d, 64) || !isId(o.by) || !isKey(o.k) || !isHex(o.s, 128)) return null;
    if (!Array.isArray(o.out) || o.out.length > OUT_MOST || !o.out.every(isId)) return null;
    for (let i = 1; i < o.out.length; i++) if (!(o.out[i - 1]! < o.out[i]!)) return null;
    if (!isObject(o.a) || !Object.entries(o.a).every(([k, v]) => isId(k) && isHex(v, 128))) return null;
    const admins = sortedMap(o.a as Record<string, string>);
    return new MemberList(o.rm, version, epoch, epochAt, policy, count, o.d, o.out, admins, o.by, o.k, o.s);
  }

  /** Whether `id` may sign the list: the owner (key `owner`), or an admin it names with the owner's grant. */
  mayManage(id: string, owner: string): boolean {
    if (ownerId(owner) === id) return true;
    const g = this.admins.get(id);
    return g !== undefined && byKey(owner, Roster.grantMessageIn(owner, this.room, id), g);
  }

  /**
   * Whether the list checks out by itself for the space owned by `owner` whose chat room is `room`: its signature is its
   * signer's, every grant is the owner's, and its signer is the owner or an admin it names.
   */
  signedIn(owner: string, room: string): boolean {
    if (this.room !== room || !isKey(owner)) return false;
    if (idOf(fromHex(this.byKey)) !== this.by || !byKey(this.byKey, this.signedBytes(), this.sig)) return false;
    for (const [id, g] of this.admins) if (!byKey(owner, Roster.grantMessageIn(owner, this.room, id), g)) return false;
    return this.mayManage(this.by, owner);
  }

  /**
   * Whether a reader (or the relay) holding `held` takes this list in its place, in the space owned by `owner` whose
   * chat room is `room`: it checks out ({@link signedIn}); its version is greater and its epoch no less; and where an
   * admin signed it, they are an admin of `held`, `a` is unchanged and the version is 2^31 − 1 at most (the owner may go on).
   * With nothing held, any that checks out.
   */
  replaces(held: MemberList | null, owner: string, room: string): boolean {
    if (!this.signedIn(owner, room)) return false;
    if (!held) return true;
    if (this.version <= held.version || this.epoch < held.epoch) return false;
    if (ownerId(owner) === this.by) return true;
    return held.mayManage(this.by, owner) && sameAdmins(this.admins, held.admins) && this.version <= VERSION_MOST;
  }

  /** Whether the relay lets `id` into the room: the owner, or one of `members` (this list's, checked against `d`). */
  static admits(id: string, owner: string, members: ReadonlySet<string>): boolean {
    return ownerId(owner) === id || members.has(id);
  }

  /** The list's pages for these members (sorted, {@link PAGE_MOST} a page), each `{v, d, p, m}`. */
  pages(members: Iterable<Member>): Json[] {
    const all = sortMembers(members).map(memberEntry);
    const out: Json[] = [];
    for (let i = 0; i * PAGE_MOST < all.length; i++) out.push({ v: this.version, d: this.digest, p: i, m: all.slice(i * PAGE_MOST, (i + 1) * PAGE_MOST) });
    return out;
  }

  /** How many pages it has. */
  get pageCount(): number {
    return Math.ceil(this.count / PAGE_MOST);
  }

  /**
   * The members, from all of its pages (by index); null until every one is here and they are this list's: each entry
   * whole, in order by key, each key once, as many as `n`, and their digest `d`.
   */
  membersFrom(pages: ReadonlyMap<number, unknown[]>): Member[] | null {
    const out: Member[] = [];
    for (let i = 0; i < this.pageCount; i++) {
      const p = pages.get(i);
      if (!p) return null;
      for (const e of p) {
        const m = memberOf(e);
        if (!m || (out.length && !(out[out.length - 1]!.key < m.key))) return null;
        out.push(m);
      }
    }
    return out.length === this.count && membersDigest(out) === this.digest ? out : null;
  }
}

function ownerId(owner: string): string {
  try {
    return idOf(fromHex(owner));
  } catch {
    return '';
  }
}

function byKey(key: string, message: Uint8Array, sig: string): boolean {
  try {
    return verify(fromHex(key), message, fromHex(sig));
  } catch {
    return false;
  }
}

function sameAdmins(a: ReadonlyMap<string, string>, b: ReadonlyMap<string, string>): boolean {
  return a.size === b.size && [...a].every(([k, v]) => b.get(k) === v);
}

// --- boxes, frames and invites -----------------------------------------------------------------------------------

/** The key a box for epoch `epoch` of `room` is sealed with, between `mine` and `theirs` (33 bytes). */
export function boxKey(mine: Keys, theirs: Uint8Array, room: string, epoch: number): Uint8Array {
  return derive(conversationKey(mine, theirs), `members key|${room}|${epoch}`);
}

/** Epoch `epoch`'s key and start, sealed by `issuer` for the member whose key is `member` (66 hex). Hex. */
export function sealBox(issuer: Keys, member: string, room: string, epoch: number, k: EpochKey, nonce?: Uint8Array): string {
  const clear = new Uint8Array(40);
  clear.set(k.key, 0);
  // As two halves: no BigInt, which not every engine an app runs on has.
  const dv = new DataView(clear.buffer);
  dv.setUint32(32, Math.floor(k.at / 2 ** 32));
  dv.setUint32(36, k.at >>> 0);
  const key = boxKey(issuer, fromHex(member), room, epoch);
  return toHex(nonce ? sealWithNonce(key, nonce, clear) : seal(key, clear));
}

/** What a box from `issuer` (66 hex) for `me` holds; null where it isn't one for this room and epoch. */
export function openBox(me: Keys, issuer: string, room: string, epoch: number, box: string): EpochKey | null {
  if (!isHex(box, 136) || !isKey(issuer)) return null;
  let clear: Uint8Array | null;
  try {
    clear = open(boxKey(me, fromHex(issuer), room, epoch), fromHex(box));
  } catch {
    return null;
  }
  if (!clear || clear.length !== 40) return null;
  const dv = new DataView(clear.buffer, clear.byteOffset);
  const at = dv.getUint32(32) * 2 ** 32 + dv.getUint32(36);
  return timeOf(at) === null ? null : { key: clear.slice(0, 32), at };
}

/** `clear` as said in a members-only room under `epoch`, whose key is `key`: the epoch's 4 bytes, then sealed. */
export function sealFrame(epoch: number, key: Uint8Array, clear: Uint8Array, nonce?: Uint8Array): Uint8Array {
  const head = new Uint8Array(4);
  new DataView(head.buffer).setUint32(0, epoch);
  return concat(head, nonce ? sealWithNonce(key, nonce, clear) : seal(key, clear));
}

/** The epoch a frame says it is sealed under; null where it is too short to be one. */
export function frameEpoch(payload: Uint8Array): number | null {
  if (payload.length < 4 + 12 + 16) return null;
  return new DataView(payload.buffer, payload.byteOffset).getUint32(0);
}

/** What a frame holds, opened with its epoch's key; null where it doesn't open. */
export function openFrame(key: Uint8Array, payload: Uint8Array): Uint8Array | null {
  return payload.length < 4 + 12 + 16 ? null : open(key, payload.subarray(4));
}

/** The key an invite from `mine` to `theirs` is sealed with. */
function inviteKey(mine: Keys, theirs: Uint8Array): Uint8Array {
  return derive(conversationKey(mine, theirs), 'members invite');
}

/** An invite: the inviter's key (33 bytes), then `json` sealed to `to` (66 hex). Sent to `to`'s name on the hub. */
export function sealInvite(from: Keys, to: string, json: Json): Uint8Array {
  return concat(from.public, seal(inviteKey(from, fromHex(to)), utf8(stringify(json))));
}

/** An invite's JSON and who sealed it (their key, 66 hex), where `payload` is one for `me` from `from` (a name, as the hub says). */
export function openInvite(me: Keys, from: string, payload: Uint8Array): { json: Json; by: string } | null {
  if (payload.length < 33 + 28) return null;
  const by = payload.slice(0, 33);
  if (!isKey(toHex(by)) || idOf(by) !== from) return null;
  let clear: Uint8Array | null;
  try {
    clear = open(inviteKey(me, by), payload.subarray(33));
  } catch {
    return null;
  }
  if (!clear) return null;
  try {
    const v = parse(new TextDecoder('utf-8', { fatal: true }).decode(clear));
    return isObject(v) ? { json: v, by: toHex(by) } : null;
  } catch {
    return null;
  }
}

// --- what a member holds -------------------------------------------------------------------------------------------

/**
 * What one install holds of a members-only space: the list believed, its members where all its pages have come, and the
 * epoch keys it was given. Kept between runs with {@link MembersState.toJson}: **it holds keys; keep it as safe as the
 * install's own key.**
 */
export class MembersState {
  list: MemberList | null = null;
  /** The list's members, by id, once all its pages are here and check out. */
  members: Map<string, Member> | null = null;
  keys = new Map<number, EpochKey>();
  /** Pages heard for the list held, by index. */
  #pages = new Map<number, unknown[]>();

  readonly owner: string;
  readonly room: string;

  constructor(owner: string, room: string) {
    this.owner = owner;
    this.room = room;
  }

  /** The newest epoch whose key is held; 0 where none is. */
  get newestKey(): number {
    let most = 0;
    for (const e of this.keys.keys()) if (e > most) most = e;
    return most;
  }

  /** Takes `list` where it replaces the one held. Answers whether it did. */
  takeList(list: MemberList): boolean {
    if (!list.replaces(this.list, this.owner, this.room)) return false;
    const pages = this.list?.digest === list.digest ? this.#pages : new Map<number, unknown[]>();
    const kept = this.list?.digest === list.digest ? this.members : null;
    this.list = list;
    this.#pages = pages;
    this.members = kept ?? (list.count === 0 ? new Map() : null);
    return true;
  }

  /** Takes a page of the list held. Answers whether the members are all here now (and were not before). */
  takePage(p: Json): boolean {
    const l = this.list;
    if (!l || this.members || p.v !== l.version || p.d !== l.digest || !Array.isArray(p.m)) return false;
    const i = intIn(p.p, 0, l.pageCount - 1);
    if (i === null || p.m.length > PAGE_MOST) return false;
    this.#pages.set(i, p.m);
    const ms = l.membersFrom(this.#pages);
    if (!ms) return false;
    this.members = new Map(ms.map((m) => [m.id, m]));
    this.#pages.clear();
    return true;
  }

  /** Sets the list and its members as this install signed them. */
  setOwn(list: MemberList, members: Iterable<Member>): void {
    this.list = list;
    this.members = new Map([...members].map((m) => [m.id, m]));
    this.#pages.clear();
  }

  /** Whether `id` may sign the list held (the owner, before any list). */
  mayManage(id: string): boolean {
    return this.list ? this.list.mayManage(id, this.owner) : ownerId(this.owner) === id;
  }

  /** Whether `id` is let in: the owner, or a member. Null where the members aren't all here yet. */
  admits(id: string): boolean | null {
    if (ownerId(this.owner) === id) return true;
    return this.members ? this.members.has(id) : null;
  }

  /** Every epoch whose key is held, with its start. */
  epochs(): { e: number; at: number }[] {
    return [...this.keys].map(([e, k]) => ({ e, at: k.at }));
  }

  toJson(): Json {
    return {
      l: this.list ? JSON.parse(stringify(this.list.toJson())) : null,
      m: this.members ? sortMembers(this.members.values()).map(memberEntry) : null,
      x: [...this.keys].sort(([a], [b]) => a - b).map(([e, k]) => [e, toHex(k.key), k.at]),
    };
  }

  /** What {@link toJson} wrote, for the space owned by `owner` whose chat room is `room`; what doesn't check out is left out. */
  static fromJson(j: unknown, owner: string, room: string): MembersState {
    const s = new MembersState(owner, room);
    if (!isObject(j)) return s;
    const l = MemberList.fromJson(j.l);
    if (l && s.takeList(l) && Array.isArray(j.m)) {
      const ms = j.m.map(memberOf);
      if (ms.every((m): m is Member => m !== null) && ms.length === l.count && membersDigest(ms) === l.digest) {
        s.members = new Map(ms.map((m) => [m.id, m]));
      }
    }
    for (const x of Array.isArray(j.x) ? j.x : []) {
      if (!Array.isArray(x)) continue;
      const e = intIn(x[0], 1, VERSION_MOST);
      const at = timeOf(x[2]);
      if (e !== null && isHex(x[1], 64) && at !== null) s.keys.set(e, { key: fromHex(x[1]), at });
    }
    return s;
  }
}

/** What a list's update says: the list, its pages, the boxes to hand out (`[member id, epoch, box]`), and who is new. */
export interface MembersUpdate {
  list: MemberList;
  members: Member[];
  pages: Json[];
  issuer: string;
  boxes: [string, number, string][];
  added: Member[];
  removed: string[];
  newKey: { e: number; k: EpochKey } | null;
}

/**
 * The next list, as `keys` (the owner, or an admin of the list) makes it from `state`: `add` are public keys (66 hex),
 * `remove` ids. Removing anyone starts a new epoch, adding does where the policy is `fromJoin`, and `rotate` always does.
 * The boxes are the new epoch's key for everyone (the owner too), and each newcomer's owed old epochs. Changes nothing:
 * {@link MembersState.setOwn} and the keys are the caller's to keep once said.
 */
export function planUpdate(
  state: MembersState,
  keys: Keys,
  change: { add?: string[]; remove?: string[]; policy?: HistoryPolicy; rotate?: boolean; admins?: ReadonlyMap<string, string> },
  now: number,
): MembersUpdate {
  const owner = state.owner;
  const me = keys.id;
  const isOwner = ownerId(owner) === me;
  const held = state.list;
  if (!state.mayManage(me)) throw new Error('not allowed: only the owner and the list\'s admins change who is a member');
  if (held && !state.members) throw new Error("the member list isn't all here yet: ask for it (members?) and try again");
  const members = new Map(state.members ?? []);
  const add = [...new Set(change.add ?? [])];
  const remove = [...new Set(change.remove ?? [])];
  for (const k of add) if (!isKey(k)) throw new Error(`not a public key: ${k}`);
  for (const id of remove) {
    if (!isId(id)) throw new Error(`not a name: ${id}`);
    if (id === ownerId(owner)) throw new Error('not allowed: the owner is always a member');
  }
  const out = remove.filter((id) => members.has(id));
  if (out.length > OUT_MOST) throw new Error(`at most ${OUT_MOST} are removed in one update`);
  for (const id of out) members.delete(id);
  const fresh = add.filter((k) => !members.has(idOf(fromHex(k))) && !remove.includes(idOf(fromHex(k))));
  const policy = change.policy ?? held?.policy ?? { kind: 'all' };
  const rotate = !held || out.length > 0 || change.rotate === true || (policy.kind === 'fromJoin' && fresh.length > 0);
  const epoch = rotate ? (held?.epoch ?? 0) + 1 : held!.epoch;
  if (epoch > VERSION_MOST) throw new Error("not allowed: the list's key epoch is at its ceiling");
  const newKey = rotate ? { e: epoch, k: { key: randomBytes(32), at: now } } : null;
  const epochAt = newKey ? now : held!.epochAt;
  const added: Member[] = fresh.map((key) => ({ key, id: idOf(fromHex(key)), joinEpoch: epoch, joinedAt: now }));
  for (const m of added) members.set(m.id, m);
  if (members.size > MEMBERS_MOST) throw new Error(`a list holds ${MEMBERS_MOST} members at most`);
  // Only the owner says who else may sign: an admin keeps the list's admins as held.
  let admins = held?.admins ?? new Map<string, string>();
  if (change.admins) {
    if (!isOwner) throw new Error("not allowed: only the owner says who may change the member list");
    admins = change.admins;
  }
  admins = new Map([...admins].filter(([id]) => members.has(id)));
  const version = (held?.version ?? 0) + 1;
  if (!isOwner && version > VERSION_MOST) throw new Error("not allowed: the list's version is at its ceiling: only the owner can go on");
  const list = MemberList.sign(keys, { room: state.room, version, epoch, epochAt, policy, members: members.values(), out, admins });
  // The boxes: the new key for everyone left and the owner; each newcomer's old epochs, as the policy owes them.
  const ring = new Map(state.keys);
  if (newKey) ring.set(newKey.e, newKey.k);
  const epochs = [...ring].map(([e, k]) => ({ e, at: k.at }));
  const boxes: [string, number, string][] = [];
  const box = (memberKey: string, e: number) => boxes.push([idOf(fromHex(memberKey)), e, sealBox(keys, memberKey, state.room, e, ring.get(e)!)]);
  if (newKey) {
    if (!isOwner) box(owner, newKey.e);
    for (const m of members.values()) if (m.id !== me) box(m.key, newKey.e);
  }
  for (const m of added) {
    if (m.id === me) continue;
    for (const e of owedEpochs(policy, m, epochs, admins.has(m.id))) if (!(newKey && e === newKey.e)) box(m.key, e);
  }
  return { list, members: [...members.values()], pages: list.pages(members.values()), issuer: keys.publicHex, boxes, added, removed: out, newKey };
}

/** The boxes `keys` owes `member` now, besides those in `have`, as the held list's policy says. */
export function boxesOwed(state: MembersState, keys: Keys, member: Member, have: ReadonlySet<number>): [string, number, string][] {
  const l = state.list;
  if (!l) return [];
  const isMgr = l.mayManage(member.id, state.owner);
  const out: [string, number, string][] = [];
  for (const e of owedEpochs(l.policy, member, state.epochs(), isMgr)) {
    if (have.has(e)) continue;
    out.push([member.id, e, sealBox(keys, member.key, state.room, e, state.keys.get(e)!)]);
  }
  return out;
}
