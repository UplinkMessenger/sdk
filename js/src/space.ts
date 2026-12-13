/**
 * A space: 32 random bytes, its seed, and everything made from it (`lib/voice/voice.dart`, `VoiceChannel`). The
 * room's name on the hub, the token that lets one in and the key everything in it is sealed with are each derived from
 * the seed under a label of its own, so whoever holds a space's link holds all three and the relay holds none.
 */
import { type Keys, derive, fromHex, idOf, randomBytes, sha256, toHex, utf8, concat } from './crypto.ts';
import { isObject, sortedMap, stringify } from './json.ts';
import { membersBase, membersRoom } from './members.ts';
import { channelRoom, channelSeed, isChannelId } from './groups.ts';

/** What a space is for: `voice` (chat and voice), `text` (a chat), `files` (files with a chat), `open` (a call you walk around in). */
export type SpaceKind = 'voice' | 'text' | 'files' | 'open';

const KINDS: readonly SpaceKind[] = ['voice', 'text', 'files', 'open'];

/** A kind from its word; voice for anything else, as the app reads it. */
export function spaceKindOf(wire: string): SpaceKind {
  return (KINDS as readonly string[]).includes(wire) ? (wire as SpaceKind) : 'voice';
}

/** Where links are opened: Uplink's site. */
export const SITE = 'https://satellite.im';

/** Base64url without padding, of bytes. */
export function base64url(b: Uint8Array): string {
  let s = '';
  for (const x of b) s += String.fromCharCode(x);
  return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** Bytes from base64url without padding; null where it isn't. */
export function fromBase64url(s: string): Uint8Array | null {
  if (!/^[A-Za-z0-9_-]*$/.test(s) || s.length % 4 === 1) return null;
  try {
    const bin = atob(s.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (s.length % 4)) % 4));
    return Uint8Array.from(bin, (c) => c.charCodeAt(0));
  } catch {
    return null;
  }
}

/** Standard base64, of bytes. */
export function base64(b: Uint8Array): string {
  let s = '';
  for (const x of b) s += String.fromCharCode(x);
  return btoa(s);
}

const LINK = /^([0-9a-f]{64})(?:\.([A-Za-z0-9_-]*))?(?:\.(0[23][0-9a-f]{64}))?(?:\.(voice|text|files|open))?$/;

/** A space. */
export class Space {
  /** 32 bytes as 64 lowercase hex digits: everything else comes from it. */
  readonly seed: string;
  /** What it is called. */
  readonly name: string;
  /**
   * The public key (33 bytes as hex) of whoever made it: its owner, whose signed roster decides its roles. Empty for a
   * space with no owner, where everyone is a member.
   */
  readonly owner: string;
  /** What it is for. */
  readonly kind: SpaceKind;
  /** The relay it lives on, where its link names one (`…@relay.example.com`); null for Uplink's own. */
  readonly relay: string | null;
  /**
   * Whether only those on its signed member list may read it (`members.ts`): it has no link, people are let in by their
   * public key, and what is said is sealed with keys that change when anyone is removed.
   */
  readonly membersOnly: boolean;
  /**
   * Where this space is a channel of a group ({@link Space.channel}): the group's chat room, the base of a members-only
   * group's room, and the channel's id. Null for any other space.
   */
  readonly channelOf: { group: string; base: string | null; id: string } | null;

  constructor(init: {
    seed: string;
    name: string;
    owner?: string;
    kind?: SpaceKind;
    relay?: string | null;
    membersOnly?: boolean;
    channelOf?: { group: string; base: string | null; id: string } | null;
  }) {
    if (!/^[0-9a-f]{64}$/.test(init.seed)) throw new Error('a seed is 64 lowercase hex digits');
    this.seed = init.seed;
    this.name = init.name;
    this.owner = init.owner ?? '';
    this.kind = init.kind ?? 'voice';
    this.relay = init.relay ?? null;
    this.membersOnly = init.membersOnly === true;
    this.channelOf = init.channelOf ?? null;
    if (this.membersOnly && !/^0[23][0-9a-f]{64}$/.test(this.owner)) throw new Error('a members-only space has an owner');
  }

  /**
   * A new members-only texting space owned by `owner`: no link opens it; its owner (or an admin) lets people in by
   * their public key ({@link SpaceChat.addMembers}).
   */
  static createMembersOnly(name: string, owner: Keys): Space {
    return new Space({ seed: toHex(randomBytes(32)), name, owner: owner.publicHex, kind: 'text', membersOnly: true });
  }

  /**
   * Channel `id` of this space as a group (`PROTOCOL.md`, "Groups and channels"), called `name`: its seed is made from
   * this one, its room from this space's chat room, and its roster is this space's. A channel of a members-only group is
   * members-only, with the group's list.
   */
  static channel(group: Space, id: string, name = id): Space {
    if (!isChannelId(id)) throw new Error('not a channel id: 1 to 32 of a-z, 0-9, _ and -');
    if (group.channelOf) throw new Error('a channel has no channels');
    return new Space({
      seed: channelSeed(group.seed, id),
      name,
      owner: group.owner,
      kind: 'text',
      relay: group.relay,
      membersOnly: group.membersOnly,
      channelOf: { group: group.chatRoom, base: group.membersOnly ? membersBase(group.seed) : null, id },
    });
  }

  /** What an invite says of the space: `{s, n, o, kd, rl?, mo}`. */
  toInviteJson(): Record<string, unknown> {
    if (this.channelOf) throw new Error('a channel is not invited to: invite to its group');
    const j: Record<string, unknown> = { s: this.seed, n: this.name, o: this.owner, kd: this.kind };
    if (this.relay) j.rl = this.relay;
    j.mo = this.membersOnly;
    return j;
  }

  /** The space an invite says; null where it isn't one. */
  static fromInviteJson(j: unknown): Space | null {
    if (!isObject(j) || typeof j.s !== 'string' || typeof j.n !== 'string' || typeof j.o !== 'string' || typeof j.kd !== 'string') return null;
    if (j.rl !== undefined && typeof j.rl !== 'string') return null;
    try {
      return new Space({ seed: j.s, name: j.n, owner: j.o, kind: spaceKindOf(j.kd), relay: (j.rl as string | undefined) ?? null, membersOnly: j.mo === true });
    } catch {
      return null;
    }
  }

  /**
   * A new space called `name`, owned by `owner` where one is given (a platform's key, say: its owner decides who may
   * write, moderate and ban). A texting space, as a platform's chat is.
   */
  static create(name: string, owner?: Keys | null): Space {
    return new Space({ seed: toHex(randomBytes(32)), name, owner: owner?.publicHex ?? '', kind: 'text' });
  }

  /** The same space with another kind. */
  withKind(kind: SpaceKind): Space {
    return new Space({ ...this.#fields(), kind });
  }

  /** The same space on another relay (its host, as a link names it). */
  onRelay(host: string): Space {
    return new Space({ ...this.#fields(), relay: host.toLowerCase() });
  }

  #fields() {
    return { seed: this.seed, name: this.name, owner: this.owner, kind: this.kind, relay: this.relay, membersOnly: this.membersOnly, channelOf: this.channelOf };
  }

  #hexOf(label: string, first = 32): string {
    return toHex(derive(fromHex(this.seed), label).slice(0, first));
  }

  /** The call's room on the hub (16 bytes as hex). */
  get room(): string {
    return this.#hexOf('voice room', 16);
  }

  /** The call room's token (32 bytes as hex). */
  get token(): string {
    return this.#hexOf('voice token');
  }

  /** The key everything said in the space is sealed with (32 bytes). */
  get key(): Uint8Array {
    return derive(fromHex(this.seed), 'voice key');
  }

  /**
   * The space's chat room: a room of its own beside the call's, which anyone looking at the space is in. In a
   * members-only space it is bound to the owner ({@link membersRoom}), so nobody else can open it first on the hub.
   */
  get chatRoom(): string {
    if (this.channelOf) return channelRoom(this.channelOf.group, this.channelOf.id);
    return this.membersOnly ? membersRoom(membersBase(this.seed), this.owner) : this.#hexOf('hangout room', 16);
  }

  /** What a members-only room is made from, which the hub is told on joining it (`mo`); null in any other space. */
  get membersJoin(): { base: string; owner: string; g?: string; c?: string } | null {
    if (!this.membersOnly) return null;
    const ch = this.channelOf;
    return ch ? { base: ch.base!, owner: this.owner, g: ch.group, c: ch.id } : { base: membersBase(this.seed), owner: this.owner };
  }

  /** The chat room the space's roster is bound to: a channel's group's, any other space's own. */
  get rosterRoom(): string {
    return this.channelOf?.group ?? this.chatRoom;
  }

  /** The chat room's token. */
  get chatToken(): string {
    return this.#hexOf('hangout token');
  }

  /** The owner's name on the hub, where the space has an owner. */
  get ownerId(): string | null {
    if (!this.owner) return null;
    try {
      return idOf(fromHex(this.owner));
    } catch {
      return null;
    }
  }

  /**
   * A link anyone can open to join: in a browser at satellite.im/join, or in the app. The seed is after the `#`, which
   * a browser never sends to a server.
   */
  get link(): string {
    if (this.channelOf) throw new Error('a channel has no link: share its group');
    if (this.membersOnly) throw new Error('a members-only space has no link: its owner lets people in by their public key');
    let out = `${SITE}/join/#${this.seed}.${base64url(utf8(this.name))}`;
    if (this.owner) out += `.${this.owner}`;
    if (this.kind !== 'voice') out += `.${this.kind}`;
    if (this.relay) out += `@${this.relay}`;
    return out;
  }

  /** The space a link is (or just the part after its `#`). Throws where it isn't one. */
  static fromLink(link: string): Space {
    let relay: string | null = null;
    const at = link.lastIndexOf('@');
    const hashAt = link.indexOf('#');
    if (at >= 0 && (hashAt < 0 || at > hashAt)) {
      relay = link.slice(at + 1).toLowerCase();
      link = link.slice(0, at);
    }
    const h = link.indexOf('#');
    const hash = h >= 0 ? link.slice(h + 1) : link;
    const m = LINK.exec(hash);
    if (!m) throw new Error('not a space link');
    let name = 'Space';
    const raw = m[2] != null ? fromBase64url(m[2]) : null;
    if (raw) {
      try {
        const n = new TextDecoder('utf-8', { fatal: true }).decode(raw);
        if (n) name = n;
      } catch {
        // not UTF-8: the app's default name
      }
    }
    return new Space({ seed: m[1]!, name, owner: m[3] ?? '', kind: spaceKindOf(m[4] ?? 'voice'), relay });
  }

  /**
   * The space's room on the relay where only its owner and the admins the owner named may post: the relay itself keeps
   * everyone else from writing. Its name is bound to the owner's key, so nobody else can open it first.
   */
  readOnlyRoom(): ReadOnlyRoom | null {
    let owner: Uint8Array;
    try {
      owner = fromHex(this.owner);
    } catch {
      return null;
    }
    if (owner.length !== 33) return null;
    const base = derive(fromHex(this.seed), 'read-only room').slice(0, 16);
    const room = toHex(sha256(concat(utf8('ghost-ro|'), base, owner)).slice(0, 16));
    return new ReadOnlyRoom(room, toHex(base), this.owner);
  }

  equals(other: Space): boolean {
    return (
      this.seed === other.seed &&
      this.name === other.name &&
      this.owner === other.owner &&
      this.kind === other.kind &&
      this.relay === other.relay &&
      this.membersOnly === other.membersOnly &&
      this.channelOf?.group === other.channelOf?.group &&
      this.channelOf?.id === other.channelOf?.id
    );
  }
}

/** A read-only room ({@link Space.readOnlyRoom}). */
export class ReadOnlyRoom {
  readonly room: string;
  readonly base: string;
  readonly owner: string;
  grantsVersion = 0;
  /** Admin id → the owner's signature (128 hex) over `ghost-circle admin|<owner hex>|<id>`, sorted by id. */
  grants: Map<string, string> = new Map();
  grantsSig: string | null = null;

  constructor(room: string, base: string, owner: string) {
    this.room = room;
    this.base = base;
    this.owner = owner;
  }

  /** Names `adminId` an admin who may post, signed by `owner` (whose key must be this room's). */
  grant(owner: Keys, adminId: string): void {
    if (owner.publicHex !== this.owner) throw new Error('only the owner names admins');
    const sig = owner.sign(`ghost-circle admin|${this.owner}|${adminId}`);
    this.grants = sortedMap(new Map([...this.grants, [adminId, toHex(sig)]]));
    this.grantsVersion += 1;
    const g = stringify(this.grants);
    this.grantsSig = toHex(owner.sign(`ghost-circle grants|${this.owner}|${this.grantsVersion}|${g}`));
  }

  /** What a join says of it (the `ro` of {@link Hub.join}). */
  joinJson(): Record<string, unknown> {
    const v: Record<string, unknown> = {
      base: this.base,
      owner: this.owner,
      gv: this.grantsVersion,
      g: Object.fromEntries(this.grants),
    };
    if (this.grantsSig) v.gs = this.grantsSig;
    return v;
  }
}
