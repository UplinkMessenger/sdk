/**
 * A space's roles, signed by its owner or an admin (`lib/voice/roles.dart`, `core/src/roster.rs`): who may write,
 * moderate, remove and ban. Every device enforces what the roster says of what it hears, since the relay checks none
 * of it; a roster is believed only where its signature checks out and its signer may manage the space.
 */
import { type Keys, fromHex, idOf, toHex, utf8, verify } from './crypto.ts';
import { isObject, sortedMap, stringify } from './json.ts';
import type { SpaceKind } from './space.ts';
import { VERSION_MOST, intIn, isHex, isId, isIndex, sameEverywhere } from './text.ts';

/** What a role lets someone do. The order is the app's, and is the order a role's list is written in. */
export const PERMS = [
  'speak',
  'video',
  'chat',
  'invite',
  'muteOthers',
  'removeMembers',
  'ban',
  'manageMessages',
  'uploadFiles',
  'manageFiles',
  // Writes under a post, in its thread, without starting one: a feed where leaders post and everyone comments. Send
  // messages (chat) covers it, so a role with chat need not name it; new permissions go at the end.
  'comment',
] as const;

export type Perm = (typeof PERMS)[number];

export function isPerm(s: string): s is Perm {
  return (PERMS as readonly string[]).includes(s);
}

/** The permissions a space of `kind` has. */
export function permsOf(kind: SpaceKind): Set<Perm> {
  return new Set(PERMS.filter((p) => kind === 'files' || (p !== 'uploadFiles' && p !== 'manageFiles')));
}

/** What writing takes: comment in a thread, chat anywhere else. */
export function permToWrite(inThread: boolean): Perm {
  return inThread ? 'comment' : 'chat';
}

/** A role. */
export class Role {
  static readonly ADMIN = 'admin';
  static readonly MODERATOR = 'moderator';
  static readonly MEMBER = 'member';

  id: string;
  name: string;
  perms: Set<Perm>;
  /** Permissions from a newer build, kept as they came. */
  extra: string[];
  /** Higher outranks lower. */
  rank: number;
  /** `#rrggbb`. */
  color: string | null;
  /** Anything else a newer build wrote, kept so its signature still checks out. */
  rest: Map<string, unknown>;

  constructor(init: {
    id: string;
    name: string;
    rank: number;
    perms: Iterable<Perm>;
    extra?: string[];
    color?: string | null;
    rest?: Map<string, unknown>;
  }) {
    this.id = init.id;
    this.name = init.name;
    this.rank = init.rank;
    this.perms = new Set(init.perms);
    this.extra = init.extra ?? [];
    this.color = init.color ?? null;
    this.rest = init.rest ?? new Map();
  }

  /** Admin, Moderator and Member, as a new space has them. */
  static defaultsFor(kind: SpaceKind): Role[] {
    const files = kind === 'files';
    const moderator: Perm[] = ['speak', 'video', 'chat', 'invite', 'muteOthers', 'removeMembers', 'manageMessages'];
    const member: Perm[] = ['speak', 'video', 'chat', 'invite'];
    if (files) {
      moderator.push('uploadFiles', 'manageFiles');
      member.push('uploadFiles');
    }
    return [
      // Send messages covers comment, so the admins' role doesn't name it: a new space's roster reads as it did.
      new Role({ id: Role.ADMIN, name: 'Admin', rank: 30, perms: [...permsOf(kind)].filter((p) => p !== 'comment') }),
      new Role({ id: Role.MODERATOR, name: 'Moderator', rank: 20, perms: moderator }),
      new Role({ id: Role.MEMBER, name: 'Member', rank: 10, perms: member }),
    ];
  }

  /** As written into a roster: unknown fields first, then id, name, permissions in the app's order, rank, colour. */
  toJson(): Map<string, unknown> {
    const m = new Map<string, unknown>();
    for (const [k, v] of this.rest) if (v !== null && v !== undefined) m.set(k, v);
    m.delete('id');
    m.delete('n');
    m.delete('p');
    m.delete('r');
    m.delete('c');
    m.set('id', this.id);
    m.set('n', this.name);
    m.set('p', [...PERMS.filter((p) => this.perms.has(p)), ...this.extra]);
    m.set('r', this.rank);
    if (this.color) m.set('c', this.color);
    return m;
  }

  /** A role from its JSON; null where it isn't a whole one, its rank an integer of 32 bits. */
  static fromJson(o: unknown): Role | null {
    if (!isObject(o)) return null;
    const rank = intIn(o.r, -2_147_483_648, 2_147_483_647);
    if (typeof o.id !== 'string' || typeof o.n !== 'string' || rank === null || !Array.isArray(o.p)) return null;
    if (!o.p.every((p) => typeof p === 'string')) return null;
    const names = o.p as string[];
    const c = typeof o.c === 'string' && /^#[0-9a-fA-F]{6}$/.test(o.c) ? o.c.toLowerCase() : null;
    const rest = new Map<string, unknown>();
    for (const [k, v] of Object.entries(o)) if (!['id', 'n', 'p', 'r', 'c'].includes(k)) rest.set(k, v);
    // What a newer build wrote is signed with the rest, so it is read only where every library writes it alike.
    for (const [k, v] of rest) if (isIndex(k) || !sameEverywhere(v)) return null;
    return new Role({
      id: o.id,
      name: o.n,
      rank,
      perms: names.filter(isPerm),
      extra: names.filter((p) => !isPerm(p)),
      color: c,
      rest,
    });
  }

  /** For `JSON.stringify`. */
  toJSON(): Record<string, unknown> {
    return JSON.parse(stringify(this.toJson()));
  }

  clone(): Role {
    return new Role({ ...this, perms: new Set(this.perms), extra: [...this.extra], rest: new Map(this.rest) });
  }
}

/** A space's roster: its roles, who holds which, who is banned or muted, and the signature that makes it believed. */
export class Roster {
  /** The owner's public key (33 bytes as hex); empty for a space with no owner. */
  owner: string;
  /** Only a higher version replaces one held. */
  version: number;
  roles: Role[];
  /** Name → role id. */
  assigned: Map<string, string>;
  /** Name → the owner's signature naming them admin (128 hex). */
  adminGrants: Map<string, string>;
  banned: Set<string>;
  /**
   * Those banned by a signed `ban` packet that counts (`PROTOCOL.md`, "Moderation"), as the chat holding this roster
   * found them: banned as those in {@link Roster.banned} are. Never signed or written: not part of the roster.
   */
  alsoBanned: Set<string> = new Set();
  muted: Set<string>;
  /** The role of anyone not assigned one. */
  newcomer: string;
  by: string | null;
  byKey: string | null;
  sig: string | null;
  /**
   * The space's chat room, in a roster of form 2 (`PROTOCOL.md`): what binds it, and its grants, to one space. Null in
   * form 1, the app's, which any space of the same owner would believe.
   */
  room: string | null;
  /** Form 2's epoch: only the owner starts one, and a roster of a later epoch replaces any of an earlier one. */
  epoch: number;
  /** The owner's signature over the epoch (128 hex), where the epoch is above 0. */
  epochSig: string | null;

  constructor(init: {
    owner: string;
    version?: number;
    roles?: Role[];
    assigned?: Map<string, string>;
    adminGrants?: Map<string, string>;
    banned?: Iterable<string>;
    muted?: Iterable<string>;
    newcomer?: string;
    by?: string | null;
    byKey?: string | null;
    sig?: string | null;
    room?: string | null;
    epoch?: number;
    epochSig?: string | null;
  }) {
    this.owner = init.owner;
    this.version = init.version ?? 0;
    this.roles = init.roles ?? [];
    this.assigned = init.assigned ?? new Map();
    this.adminGrants = init.adminGrants ?? new Map();
    this.banned = new Set(init.banned ?? []);
    this.muted = new Set(init.muted ?? []);
    this.newcomer = init.newcomer ?? Role.MEMBER;
    this.by = init.by ?? null;
    this.byKey = init.byKey ?? null;
    this.sig = init.sig ?? null;
    this.room = init.room ?? null;
    this.epoch = init.epoch ?? 0;
    this.epochSig = init.epochSig ?? null;
  }

  /** A new space's roster in form 1: the default roles, nobody assigned. */
  static first(owner: string, kind: SpaceKind): Roster {
    return new Roster({ owner, roles: Role.defaultsFor(kind) });
  }

  /**
   * A new space's roster in form 2, bound to its chat `room`: what every library writes from now on. Its moderators may
   * ban too (a `ban` packet, as they can't sign the roster: `PROTOCOL.md`, "Moderation"); a roster that names no roles
   * still reads as {@link Role.defaultsFor}.
   */
  static firstIn(owner: string, kind: SpaceKind, room: string): Roster {
    const roles = Role.defaultsFor(kind);
    const mod = roles.find((r) => r.id === Role.MODERATOR)!;
    mod.perms.add('ban');
    return new Roster({ owner, roles, room });
  }

  #ownerId(): string {
    try {
      return idOf(fromHex(this.owner));
    } catch {
      return '';
    }
  }

  get hasOwner(): boolean {
    return this.owner !== '';
  }

  isOwner(id: string): boolean {
    return this.hasOwner && id === this.#ownerId();
  }

  #roles(): Role[] {
    return this.roles.length ? this.roles : Role.defaultsFor('voice');
  }

  roleById(id: string): Role | null {
    return this.#roles().find((r) => r.id === id) ?? null;
  }

  /** The message an owner signs to name `id` an admin, in form 1 (good in every space of the owner's). */
  static grantMessage(owner: string, id: string): Uint8Array {
    return utf8(`ghost-hangout admin|${owner}|${id}`);
  }

  /** The message an owner signs to name `id` an admin of the space whose chat room is `room` (form 2). */
  static grantMessageIn(owner: string, room: string, id: string): Uint8Array {
    return utf8(`ghost-hangout admin v2|${owner}|${room}|${id}`);
  }

  /** The message an owner signs to start epoch `epoch` of the roster of the space whose chat room is `room`. */
  static epochMessage(owner: string, room: string, epoch: number): Uint8Array {
    return utf8(`ghost-hangout epoch v2|${owner}|${room}|${epoch}`);
  }

  #grantBytes(id: string): Uint8Array {
    return this.room === null ? Roster.grantMessage(this.owner, id) : Roster.grantMessageIn(this.owner, this.room, id);
  }

  #byOwner(sig: string, message: Uint8Array): boolean {
    try {
      return verify(fromHex(this.owner), message, fromHex(sig));
    } catch {
      return false;
    }
  }

  #granted(id: string): boolean {
    const g = this.adminGrants.get(id);
    return g !== undefined && this.hasOwner && this.#byOwner(g, this.#grantBytes(id));
  }

  /** The role `id` holds. */
  roleOf(id: string): Role {
    const defaults = Role.defaultsFor('voice');
    if (this.isOwner(id)) return this.roleById(Role.ADMIN) ?? defaults[0]!;
    let named = this.assigned.get(id) ?? this.newcomer;
    if (named === Role.ADMIN && !this.#granted(id)) {
      named = this.newcomer === Role.ADMIN ? Role.MEMBER : this.newcomer;
    }
    return this.roleById(named) ?? this.roleById(Role.MEMBER) ?? defaults[2]!;
  }

  /** Whether `id` is banned: in the roster, or by a `ban` packet ({@link Roster.alsoBanned}). Never the owner. */
  isBanned(id: string): boolean {
    return !this.isOwner(id) && (this.banned.has(id) || this.alsoBanned.has(id));
  }

  /** Whether `id` may do `p`. */
  can(id: string, p: Perm): boolean {
    if (this.isOwner(id)) return true;
    if (this.isBanned(id)) return false;
    if (p === 'speak' && this.muted.has(id)) return false;
    const perms = this.hasOwner ? this.roleOf(id).perms : Role.defaultsFor('voice')[2]!.perms;
    // Whoever may send messages may comment.
    return perms.has(p) || (p === 'comment' && perms.has('chat'));
  }

  /** Whether `id` may change the roster: the owner, or an admin who isn't banned. */
  canManage(id: string): boolean {
    return this.isOwner(id) || (this.hasOwner && !this.isBanned(id) && this.roleOf(id).id === Role.ADMIN);
  }

  /** Whether `actor` is above `target`. */
  outranks(actor: string, target: string): boolean {
    if (actor === target || this.isOwner(target)) return false;
    if (this.isOwner(actor)) return true;
    return this.roleOf(actor).rank > this.roleOf(target).rank;
  }

  #body(): Map<string, unknown> {
    const m = new Map<string, unknown>([
      ['o', this.owner],
      ['v', this.version],
      ['roles', this.roles.map((r) => r.toJson())],
      ['a', sortedMap(this.assigned)],
      ['g', sortedMap(this.adminGrants)],
      ['b', [...this.banned].sort()],
      ['m', [...this.muted].sort()],
      ['n', this.newcomer],
    ]);
    if (this.room !== null) {
      m.set('rm', this.room);
      m.set('sv', 2);
      m.set('e', this.epoch);
      if (this.epoch > 0) m.set('es', this.epochSig);
    }
    return m;
  }

  /**
   * What is signed: `ghost-hangout roster|` (form 1) or `ghost-hangout roster v2|` (form 2) and the roster as JSON, its
   * signer in it.
   */
  signedBytes(): Uint8Array {
    const b = this.#body();
    b.set('by', this.by);
    b.set('k', this.byKey);
    return utf8(`ghost-hangout roster${this.room === null ? '' : ' v2'}|${stringify(b)}`);
  }

  /** As said in a space's chat, ready for {@link stringify} (or `JSON.parse(stringify(…))` for a plain object). */
  toJson(): Map<string, unknown> {
    const b = this.#body();
    b.set('by', this.by);
    b.set('k', this.byKey);
    b.set('s', this.sig);
    return b;
  }

  /** For `JSON.stringify`: the same object, in the same order, as a plain object. */
  toJSON(): Record<string, unknown> {
    return JSON.parse(stringify(this.toJson()));
  }

  /**
   * A roster from its JSON, read strictly (`PROTOCOL.md`): every id 32 lowercase hex digits, every number an integer in
   * its range, every role whole. Null for anything else. From JSON text, read it with {@link parse}: `JSON.parse` can't
   * tell `1.0` from `1`.
   */
  static fromJson(o: unknown): Roster | null {
    if (!isObject(o)) return null;
    const version = intIn(o.v, 0, VERSION_MOST);
    if (version === null || !(o.o === '' || isHex(o.o, 66))) return null;
    const ids = (v: unknown = {}): Map<string, string> | null =>
      isObject(v) && Object.entries(v).every(([k, x]) => isId(k) && typeof x === 'string')
        ? new Map(Object.entries(v) as [string, string][])
        : null;
    const set = (v: unknown = []): string[] | null => (Array.isArray(v) && v.every(isId) ? v : null);
    const assigned = ids(o.a);
    const adminGrants = ids(o.g);
    const banned = set(o.b);
    const muted = set(o.m);
    if (!assigned || !adminGrants || !banned || !muted) return null;
    const roles: Role[] = [];
    if (o.roles !== undefined) {
      if (!Array.isArray(o.roles)) return null;
      for (const j of o.roles) {
        const r = Role.fromJson(j);
        if (!r) return null;
        roles.push(r);
      }
    }
    const { n: newcomer = Role.MEMBER, by = null, k: byKey = null, s: sig = null } = o;
    const said = (v: unknown): v is string | null => v === null || typeof v === 'string';
    if (typeof newcomer !== 'string' || !said(by) || !said(byKey) || !said(sig)) return null;
    // Form 2 says so with `sv`; form 1 has none of its fields.
    let room: string | null = null;
    let epoch = 0;
    let epochSig: string | null = null;
    if (o.sv === undefined) {
      if (o.rm !== undefined || o.e !== undefined || o.es !== undefined) return null;
    } else {
      const e = intIn(o.e, 0, VERSION_MOST);
      if (o.sv !== 2 || !isHex(o.rm, 32) || e === null) return null;
      if (e > 0) {
        if (!isHex(o.es, 128)) return null;
        epochSig = o.es;
      } else if (o.es !== undefined) return null;
      room = o.rm;
      epoch = e;
    }
    return new Roster({ owner: o.o, version, roles, assigned, adminGrants, banned, muted, newcomer, by, byKey, sig, room, epoch, epochSig });
  }

  /**
   * Whether this roster, in form 1, is to be believed for a space owned by `owner`. A roster of form 2 is believed only
   * in its space: {@link Roster.trustedIn}.
   */
  trustedFor(owner: string): boolean {
    return this.room === null && this.#believed(owner);
  }

  /**
   * Whether this roster is to be believed in the space owned by `owner` whose chat room is `room`: form 1 as {@link
   * Roster.trustedFor}, form 2 only where it names this room and its epoch is the owner's.
   */
  trustedIn(owner: string, room: string): boolean {
    if (this.room === null) return this.#believed(owner);
    if (this.room !== room) return false;
    const epochOk =
      this.epochSig === null
        ? this.epoch === 0
        : this.epoch > 0 && this.#byOwner(this.epochSig, Roster.epochMessage(this.owner, room, this.epoch));
    return epochOk && this.#believed(owner);
  }

  #believed(owner: string): boolean {
    if (!owner || this.owner !== owner) return false;
    if (intIn(this.version, 0, VERSION_MOST) === null || intIn(this.epoch, 0, VERSION_MOST) === null) return false;
    if (!this.by || !this.byKey || !this.sig) return false;
    let k: Uint8Array, s: Uint8Array;
    try {
      k = fromHex(this.byKey);
      s = fromHex(this.sig);
    } catch {
      return false;
    }
    if (idOf(k) !== this.by || !verify(k, this.signedBytes(), s) || !this.canManage(this.by)) return false;
    for (const [id, r] of this.assigned) if (r === Role.ADMIN && !this.#granted(id)) return false;
    const oid = this.#ownerId();
    if (this.banned.has(oid) || this.muted.has(oid)) return false;
    return this.roleById(Role.ADMIN) !== null && this.roleById(this.newcomer) !== null && this.newcomer !== Role.ADMIN;
  }

  clone(): Roster {
    const r = new Roster({
      ...this,
      roles: this.roles.map((r) => r.clone()),
      assigned: new Map(this.assigned),
      adminGrants: new Map(this.adminGrants),
      banned: new Set(this.banned),
      muted: new Set(this.muted),
    });
    r.alsoBanned = new Set(this.alsoBanned);
    return r;
  }

  /**
   * Whether this roster replaces `held`: its epoch and then its version are greater, and it is not form 1 where a signed
   * roster of form 2 is held. Both are taken to be believed already.
   */
  newerThan(held: Roster): boolean {
    if (held.room !== null && held.sig !== null && this.room === null) return false;
    return this.epoch > held.epoch || (this.epoch === held.epoch && this.version > held.version);
  }

  /**
   * Whether a reader who holds `held` takes this roster in its place (both believed): where it is newer ({@link
   * Roster.newerThan}) and, within one epoch of form 2, where `held` lets its signer change the roster. An admin's
   * grant from the owner doesn't end, so without this one the owner removed could put themselves back.
   *
   * The owner signs one roster an epoch, its first ({@link Roster.nextBy}), and only the owner says who may change it: so
   * in an epoch an admin's that lets someone new change it, or lifts the owner's ban on an admin, isn't taken, and the
   * owner's own takes the place, whatever its version, of an admin's it couldn't have led to.
   */
  replaces(held: Roster): boolean {
    if (!this.by || !held.by || this.room === null || held.room === null || this.epoch !== held.epoch) return this.newerThan(held);
    if (this.version > held.version) return this.isOwner(this.by) || (held.canManage(this.by) && this.#managersWithin(held));
    return this.isOwner(this.by) && !this.isOwner(held.by) && !(this.canManage(held.by) && held.#managersWithin(this));
  }

  /** Whether everyone who may change this roster may change `other`. */
  #managersWithin(other: Roster): boolean {
    return [...this.assigned.keys()].every((id) => !this.canManage(id) || other.canManage(id));
  }

  /**
   * The next version, unsigned: change what you like, then {@link Roster.signedBy}. Stays at {@link VERSION_MOST} there:
   * {@link Roster.nextBy} says whether going on is allowed. Not for an owner to sign in form 2: an owner's roster starts
   * an epoch ({@link Roster.nextBy}), and of two the owner signed in one epoch either may be put back for the other.
   */
  next(): Roster {
    const n = this.clone();
    n.version = Math.min(this.version + 1, VERSION_MOST);
    n.by = n.byKey = n.sig = null;
    return n;
  }

  /**
   * The next roster as `signer` (an id) may make it. In form 2 the owner always starts a new epoch, so the owner's
   * roster replaces whatever an admin signed before it, at any version; an admin can't go past the ceiling. Throws where
   * `signer` can't go on.
   */
  nextBy(signer: string): Roster {
    if (this.room !== null && this.isOwner(signer)) {
      if (this.epoch >= VERSION_MOST) throw new Error("not allowed: the roster's epoch is at its ceiling");
      const n = this.next();
      n.epoch = this.epoch + 1;
      n.epochSig = null;
      n.version = this.version >= VERSION_MOST ? 1 : this.version + 1;
      return n;
    }
    if (this.version >= VERSION_MOST)
      throw new Error("not allowed: the roster's version is at its ceiling: only the owner can go on");
    return this.next();
  }

  /** This roster signed by `keys`; in form 2, signed by the owner, its epoch signed too. */
  signedBy(keys: Keys): Roster {
    const r = this.clone();
    r.by = keys.id;
    r.byKey = keys.publicHex;
    if (r.room !== null && r.byKey === r.owner)
      r.epochSig = r.epoch > 0 ? toHex(keys.sign(Roster.epochMessage(r.owner, r.room, r.epoch))) : null;
    r.sig = null;
    r.sig = toHex(keys.sign(r.signedBytes()));
    return r;
  }

  /** Names `id` an admin: only the owner can. */
  grantAdmin(owner: Keys, id: string): void {
    this.adminGrants.set(id, toHex(owner.sign(this.#grantBytes(id))));
    this.assigned.set(id, Role.ADMIN);
  }

  /** Takes the admin's role from `id`, where they have it, and the owner's grant with it. */
  dropAdmin(id: string): void {
    if (this.assigned.get(id) === Role.ADMIN) this.assigned.delete(id);
    this.adminGrants.delete(id);
  }
}
