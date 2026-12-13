// A relay in memory for the tests (../../PROTOCOL.md, "Members-only spaces: the hub"): rooms, kept packets, packets to a
// name held while they are away, push registrations, and, with `checks`, the admission check the real relay is to build,
// channels of members-only groups among it.
import { type HubEvent, type Keys, MemberList, channelRoom, membersRoom, parse, stringify } from '../src/index.ts';
import type { Hub } from '../src/hub.ts';

export const tick = () => new Promise((r) => setTimeout(r, 0));
export async function settle(n = 20) {
  for (let i = 0; i < n; i++) await tick();
}

type Frame = { room: string; from: string; payload: Uint8Array };

/** A relay in memory: rooms, kept packets, packets to a name held while they are away; with `checks`, the admission check. */
export class Relay {
  rooms = new Map<string, Set<FakeHub>>();
  kept = new Map<string, Frame[]>();
  held = new Map<string, { from: string; payload: Uint8Array }[]>();
  online = new Set<FakeHub>();
  /** Every packet said in a room, as said. */
  frames: Frame[] = [];
  /** Push registrations by scope, and every hint handed in: its scope, its sealed `h`, and who it would wake. */
  regs = new Map<string, Set<string>>();
  hints: { scope: string; h: string; to: string[] }[] = [];
  /** The admission check (PROTOCOL.md, "the hub"): members-only rooms, their owners and lists. */
  mo = new Map<string, { owner: string; list: MemberList | null; members: Set<string> | null; pending: MemberList | null; pages: Map<number, unknown[]> }>();
  readonly checks: boolean;
  constructor(checks = false) {
    this.checks = checks;
  }

  hub(keys: Keys): FakeHub {
    const h = new FakeHub(this, keys);
    this.online.add(h);
    for (const p of this.held.get(h.id) ?? []) queueMicrotask(() => h.emit({ type: 'packet', ...p }));
    this.held.delete(h.id);
    return h;
  }

  /** Channel rooms of members-only groups: the group's room. */
  channels = new Map<string, string>();

  admits(room: string, id: string): boolean {
    const r = this.mo.get(this.channels.get(room) ?? room);
    if (!this.checks || !r) return true;
    return MemberList.admits(id, r.owner, r.members ?? new Set());
  }

  /** A list or a page given to the hub. */
  told(from: FakeHub, v: Record<string, unknown>) {
    const room = v.members as string;
    const r = this.mo.get(room);
    if (!this.checks || !r || !from.rooms.has(room)) return;
    if (v.l !== undefined) {
      const l = MemberList.fromJson(parse(stringify(v.l)));
      if (l && l.replaces(r.list, r.owner, room)) {
        r.pending = l;
        r.pages = new Map();
        if (l.count === 0) this.adopt(room);
      }
    } else if (r.pending && typeof v.p === 'object') {
      const p = v.p as Record<string, unknown>;
      if (p.d !== r.pending.digest || !Array.isArray(p.m)) return;
      r.pages.set(p.p as number, p.m);
      if (r.pending.membersFrom(r.pages)) this.adopt(room);
    }
  }

  adopt(room: string) {
    const r = this.mo.get(room)!;
    const ms = r.pending!.membersFrom(r.pages) ?? [];
    r.list = r.pending;
    r.members = new Set(ms.map((m) => m.id));
    r.pending = null;
    // Out of the group's room and every one of its channels.
    const rooms = [room, ...[...this.channels].filter(([, g]) => g === room).map(([c]) => c)];
    for (const at of rooms) {
      for (const h of [...(this.rooms.get(at) ?? [])]) {
        if (MemberList.admits(h.id, r.owner, r.members)) continue;
        this.rooms.get(at)!.delete(h);
        h.rooms.delete(at);
        queueMicrotask(() => h.emit({ type: 'text', json: { room: at, out: 'members' } }));
      }
    }
  }
}

export class FakeHub {
  readonly id: string;
  readonly info = { react: true, roomOne: true, v2: true, now: 0, since: 0, held: 0, push: true };
  closed = false;
  rooms = new Set<string>();
  #fns = new Set<(e: HubEvent) => void>();
  readonly relay: Relay;
  readonly keys: Keys;
  constructor(relay: Relay, keys: Keys) {
    this.relay = relay;
    this.keys = keys;
    this.id = keys.id;
  }
  emit(e: HubEvent) {
    for (const f of [...this.#fns]) f(e);
  }
  on(fn: (e: HubEvent) => void) {
    this.#fns.add(fn);
    return () => this.#fns.delete(fn);
  }
  next<R>(pick: (e: HubEvent) => R | undefined): Promise<R> {
    return new Promise((resolve, reject) => {
      const off = this.on((e) => {
        try {
          const r = pick(e);
          if (r !== undefined) {
            off();
            resolve(r);
          }
        } catch (err) {
          off();
          reject(err);
        }
      });
    });
  }
  async join(room: string, token: string) {
    await this.joinRoom(room, token);
    return [];
  }
  async joinRoom(room: string, _token: string, fields: Record<string, unknown> = {}) {
    const r = this.relay;
    const mo = fields.mo as { base: string; owner: string; g?: string; c?: string } | undefined;
    if (r.checks && mo) {
      // A channel of a members-only group: its room made from the group's, admitted by the group's list (rule 6).
      const group = membersRoom(mo.base, mo.owner);
      if (mo.g !== undefined || mo.c !== undefined) {
        if (mo.g !== group || typeof mo.c !== 'string' || channelRoom(group, mo.c) !== room) throw new Error('the relay refused: not that room');
        r.channels.set(room, group);
      } else if (group !== room) throw new Error('the relay refused: not that room');
      if (!r.mo.has(group)) r.mo.set(group, { owner: mo.owner, list: null, members: null, pending: null, pages: new Map() });
      if (!r.admits(room, this.id)) throw new Error('the relay refused: not a member');
    }
    if (!r.rooms.has(room)) r.rooms.set(room, new Set());
    r.rooms.get(room)!.add(this);
    this.rooms.add(room);
    for (const k of r.kept.get(room) ?? []) queueMicrotask(() => this.emit({ type: 'roomPacket', ...k }));
    return { room, ok: true, members: [], ...(r.checks && mo ? { mo: true } : {}) };
  }
  leave(room: string) {
    this.relay.rooms.get(room)?.delete(this);
    this.rooms.delete(room);
  }
  #out(room: string, payload: Uint8Array, keep: boolean, to: string | null) {
    const r = this.relay;
    if (!this.rooms.has(room) || !r.admits(room, this.id)) return;
    const f = { room, from: this.id, payload: Uint8Array.from(payload) };
    r.frames.push(f);
    if (keep) {
      const k = r.kept.get(room) ?? [];
      k.push(f);
      r.kept.set(room, k.slice(-300));
    }
    for (const h of r.rooms.get(room) ?? []) {
      if (h === this || (to && h.id !== to)) continue;
      queueMicrotask(() => h.emit({ type: 'roomPacket', ...f }));
    }
  }
  sendRoom(room: string, payload: Uint8Array, keep = false) {
    this.#out(room, payload, keep, null);
  }
  sendRoomTo(room: string, to: string, payload: Uint8Array) {
    this.#out(room, payload, false, to);
  }
  sendTo(to: string, payload: Uint8Array) {
    const there = [...this.relay.online].filter((h) => h.id === to && !h.closed);
    if (!there.length) {
      const l = this.relay.held.get(to) ?? [];
      l.push({ from: this.id, payload: Uint8Array.from(payload) });
      this.relay.held.set(to, l);
    }
    for (const h of there) queueMicrotask(() => h.emit({ type: 'packet', from: this.id, payload: Uint8Array.from(payload) }));
    return 0;
  }
  sendJson(v: Record<string, unknown>) {
    if (typeof v.members === 'string') this.relay.told(this, v);
    if (typeof v.push === 'string') {
      const r = this.relay;
      const scope = String(v.s ?? '');
      if (v.push === 'reg') r.regs.set(scope, (r.regs.get(scope) ?? new Set()).add(this.id));
      if (v.push === 'unreg') r.regs.get(scope)?.delete(this.id);
      if (v.push === 'hint') r.hints.push({ scope, h: String(v.h), to: [...(r.regs.get(scope) ?? [])].filter((x) => x !== this.id) });
      queueMicrotask(() => this.emit({ type: 'text', json: { push: 'ok', about: v.push, s: v.s } }));
    }
  }
  close() {
    this.closed = true;
    this.relay.online.delete(this);
    for (const r of this.rooms) this.relay.rooms.get(r)?.delete(this);
  }
}
export const asHub = (h: FakeHub) => h as unknown as Hub;

