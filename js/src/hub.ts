/**
 * A connection to a relay's hub (`wss://<host>/hub`): signing in with an install's key, rooms, packets to one person
 * and to a room, presence, and the directory. The protocol is the docs' "The hub" (satellite.im/docs/developer/hub/);
 * the relay's side is `relay/lib/hub.dart`, the Rust core's `core/src/hub.rs`.
 *
 * Works wherever there is a `WebSocket`: browsers, Deno, Bun, Node 22 and later. Elsewhere pass one in
 * (`{ WebSocket: require('ws') }`).
 */
import { type Keys, concat, fromHex, toHex, utf8 } from './crypto.ts';
import { Emitter } from './emitter.ts';
import { base64 } from './space.ts';
import { trim } from './text.ts';

/** Binary frames' first byte. */
export const Kind = {
  /** A packet to one person. */
  TO_PEER: 0x01,
  /** A packet to a room. */
  TO_ROOM: 0x02,
  /** A packet to a room that the hub keeps for whoever joins later. Handed on as TO_ROOM. */
  TO_ROOM_KEPT: 0x03,
  /** A reaction in a room, 512 bytes at most. */
  TO_ROOM_REACTION: 0x04,
  /** A packet a name sent itself, with the device that sent it. */
  FROM_DEVICE: 0x07,
  /** A packet to one in a room alone. Arrives as TO_ROOM. */
  TO_ROOM_ONE: 0x09,
} as const;

/** What the hub says, as it says it. */
export type HubEvent =
  /** A sealed packet from one person. */
  | { type: 'packet'; from: string; payload: Uint8Array }
  /** A sealed packet said in a room. */
  | { type: 'roomPacket'; room: string; from: string; payload: Uint8Array }
  /** A reaction said in a room. */
  | { type: 'roomReaction'; room: string; from: string; payload: Uint8Array }
  /** A name's first device came into a room. */
  | { type: 'roomCame'; room: string; id: string }
  /** A name's last device left a room. */
  | { type: 'roomWent'; room: string; id: string }
  /** A watched name came, went, was put away or became busy. */
  | { type: 'presence'; id: string; here: boolean; at: number | null }
  /** An answer from the directory (`{"dir": …}`). */
  | { type: 'dir'; json: Record<string, unknown> }
  /** Any other text frame. */
  | { type: 'text'; json: Record<string, unknown> }
  /**
   * The connection closed: `code` is the WebSocket's close code where it said one (4409: a newer connection took its
   * place, from the same name and device, or any where the name has too many), null where this side closed it.
   */
  | { type: 'closed'; code: number | null };

/** What the hub said of itself in its hello. */
export interface HubInfo {
  /** It takes reactions (Kind.TO_ROOM_REACTION). */
  react: boolean;
  /** It takes a packet to one in a room (Kind.TO_ROOM_ONE). */
  roomOne: boolean;
  /** It sends push notifications: it takes registrations and hints (`PROTOCOL.md`, "Push"). */
  push: boolean;
  /** The sign-in bound to a host. */
  v2: boolean;
  /** Its clock and when it started, in milliseconds. */
  now: number;
  since: number;
  /** How many packets it held for this name, handed over right after signing in. */
  held: number;
}

/** A WebSocket constructor: the global one, or one passed in. */
export type WebSocketLike = new (url: string) => WebSocket;

export interface ConnectOptions {
  /** The WebSocket to use where there is no global one. */
  WebSocket?: WebSocketLike;
  /** How long to wait for the hub's hello and its answer, in milliseconds. */
  timeoutMs?: number;
  /**
   * Sign in to a hub that offers only the v1 sign-in, which names no hub: a hub answering it could sign in with the
   * answer, as this install, at any other v1 hub. Off by default: such a hub is refused.
   */
  allowV1?: boolean;
  /** Take `ws://` (no TLS) for a host that isn't this machine. Off by default. */
  allowInsecure?: boolean;
}

/** The fewest bytes a hub's number may have: with fewer, a signature over it could be used twice. */
const NONCE_LEAST = 16;

/**
 * The host a v2 sign-in names: lower case, with its port where it is not the scheme's own (`ws` 80, `wss` 443). Throws
 * where it is longer than 255 bytes.
 */
export function hostOf(url: string): string {
  const u = new URL(url);
  // URL leaves a port out where it is the scheme's own, and only there.
  const host = u.hostname.toLowerCase() + (u.port && `:${u.port}`);
  if (utf8(host).length > 255) throw new Error("a hub's host is 255 bytes at most");
  return host;
}

/** Whether `url` is on this machine (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`): where `ws://` is taken without asking. */
export function isLocal(url: string): boolean {
  const host = new URL(url).hostname.toLowerCase().replace(/\.+$/, '');
  return host === 'localhost' || host.endsWith('.localhost') || host === '[::1]' || /^127\.\d+\.\d+\.\d+$/.test(host);
}

/** What an install signs to sign in: `ghost-hub v1 ` and the hub's number, or with a host (v2) the host bound in. */
export function signInMessage(nonce: Uint8Array, host?: string | null): Uint8Array {
  if (host == null) return concat(utf8('ghost-hub v1 '), nonce);
  const h = utf8(host.toLowerCase());
  if (h.length > 255) throw new Error("a hub's host is 255 bytes at most");
  return concat(utf8('ghost-hub v2 '), Uint8Array.of(h.length), h, nonce);
}

function bytesOf(data: unknown): Uint8Array | null {
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  return null;
}

function readBinary(b: Uint8Array): HubEvent | null {
  switch (b[0]) {
    case Kind.TO_PEER:
      return b.length > 17 ? { type: 'packet', from: toHex(b.subarray(1, 17)), payload: b.slice(17) } : null;
    case Kind.FROM_DEVICE: {
      if (b.length <= 18) return null;
      const start = 18 + b[17]!;
      return b.length > start ? { type: 'packet', from: toHex(b.subarray(1, 17)), payload: b.slice(start) } : null;
    }
    case Kind.TO_ROOM:
      return b.length > 33
        ? { type: 'roomPacket', room: toHex(b.subarray(1, 17)), from: toHex(b.subarray(17, 33)), payload: b.slice(33) }
        : null;
    case Kind.TO_ROOM_REACTION:
      return b.length > 33
        ? { type: 'roomReaction', room: toHex(b.subarray(1, 17)), from: toHex(b.subarray(17, 33)), payload: b.slice(33) }
        : null;
    default:
      return null;
  }
}

function hexOrThrow(h: string, what: string): Uint8Array {
  try {
    return fromHex(h);
  } catch {
    throw new Error(`bad ${what}`);
  }
}

/** A signed-in connection to a hub. */
export class Hub {
  readonly keys: Keys;
  /** This install's name on the hub. */
  readonly id: string;
  /** Which device this connection is. */
  readonly device: string;
  /** What the hub said of itself. */
  readonly info: HubInfo;
  readonly #ws: WebSocket;
  readonly #events = new Emitter<HubEvent>();
  readonly #joins = new Map<string, (v: Record<string, unknown>) => void>();
  #seq = 1;
  #closed = false;

  private constructor(ws: WebSocket, keys: Keys, device: string, info: HubInfo) {
    this.#ws = ws;
    this.keys = keys;
    this.id = keys.id;
    this.device = device;
    this.info = info;
  }

  /**
   * Opens `url` (`wss://satellite.im/hub`, or `ws://127.0.0.1:8787/hub` for a relay of your own) and signs in as
   * `keys`, as the device `device` (64 characters at most; one name may be signed in from 8 devices at once).
   *
   * Refuses a hub that offers only the v1 sign-in (`options.allowV1` takes it), and `ws://` to another machine
   * (`options.allowInsecure`).
   */
  static async connect(url: string, keys: Keys, device: string, options: ConnectOptions = {}): Promise<Hub> {
    const WS = options.WebSocket ?? (globalThis as { WebSocket?: WebSocketLike }).WebSocket;
    if (!WS) throw new Error('no WebSocket here: pass one in ({ WebSocket })');
    const ms = options.timeoutMs ?? 10_000;
    const { protocol } = new URL(url);
    if (protocol !== 'wss:' && protocol !== 'https:' && !options.allowInsecure && !isLocal(url))
      throw new Error('ws:// (no TLS) is taken only for this machine: use wss://, or allowInsecure');
    const host = hostOf(url);
    const ws = new WS(url);
    ws.binaryType = 'arraybuffer';

    // Until signed in, text frames are read in turn; anything else waits.
    const texts: Record<string, unknown>[] = [];
    const early: MessageEvent[] = [];
    let wake: (() => void) | null = null;
    let failed: Error | null = null;
    ws.onmessage = (e: MessageEvent) => {
      if (typeof e.data === 'string') {
        try {
          texts.push(JSON.parse(e.data));
        } catch {
          return;
        }
      } else early.push(e);
      wake?.();
    };
    ws.onerror = () => {
      failed ??= new Error('could not reach the hub');
      wake?.();
    };
    ws.onclose = () => {
      failed ??= new Error('the connection closed');
      wake?.();
    };
    const nextText = () =>
      new Promise<Record<string, unknown>>((resolve, reject) => {
        const timer = setTimeout(() => {
          wake = null;
          reject(new Error('no answer in time'));
        }, ms);
        const look = () => {
          if (texts.length) {
            clearTimeout(timer);
            wake = null;
            resolve(texts.shift()!);
          } else if (failed) {
            clearTimeout(timer);
            wake = null;
            reject(failed);
          }
        };
        wake = look;
        look();
      });

    let hub: Hub;
    try {
      // The hub speaks first, with a number made for this connection.
      const hello = await nextText();
      if (typeof hello.hello !== 'string') throw new Error('no hello');
      const nonce = hexOrThrow(hello.hello, 'hello');
      if (nonce.length < NONCE_LEAST) throw new Error("the hub's number is too short to sign");
      const v2 = hello.v2 === true;
      if (!v2 && !options.allowV1)
        throw new Error(
          'the relay refused: this hub offers only the v1 sign-in, which another hub could answer as this install (allowV1 takes it)',
        );
      const sig = keys.sign(signInMessage(nonce, v2 ? host : null));
      const signIn: Record<string, unknown> = { id: keys.id, key: base64(keys.public), sig: base64(sig), device };
      if (v2) {
        signIn.v = 2;
        signIn.host = host;
      }
      ws.send(JSON.stringify(signIn));
      const answer = await nextText();
      if (answer.ok !== true) throw new Error(`the relay refused: ${typeof answer.err === 'string' ? answer.err : 'signing in'}`);
      const num = (v: unknown) => (typeof v === 'number' ? v : 0);
      hub = new Hub(ws, keys, device, {
        react: hello.react === true,
        roomOne: answer.one === true || hello.one === true,
        push: hello.push === true || answer.push === true,
        v2,
        now: num(answer.now),
        since: num(answer.since),
        held: num(answer.held),
      });
    } catch (err) {
      try {
        ws.close();
      } catch {
        // closing what never opened
      }
      throw err;
    }

    ws.onmessage = (e: MessageEvent) => hub.#read(e.data);
    ws.onerror = () => {};
    ws.onclose = (e: CloseEvent) => hub.#gone(typeof e?.code === 'number' ? e.code : null);
    // Whatever came after the answer and before the reader, in order.
    for (const t of texts) hub.#readText(t);
    for (const e of early) hub.#read(e.data);
    return hub;
  }

  /** Calls `fn` with everything the hub says from now on. Answers the function that stops it. */
  on(fn: (e: HubEvent) => void): () => void {
    return this.#events.on(fn);
  }

  /** The first thing the hub says from now on that `pick` answers something for. */
  next<R>(pick: (e: HubEvent) => R | undefined, ms?: number): Promise<R> {
    return this.#events.next(pick, ms);
  }

  /** Whether the connection is closed. */
  get closed(): boolean {
    return this.#closed;
  }

  #say(data: string | Uint8Array): void {
    if (this.#closed) throw new Error('the connection closed');
    this.#ws.send(data as never);
  }

  /** Sends any JSON frame as it is: for the parts of the protocol this library has no method for yet. */
  sendJson(v: Record<string, unknown>): void {
    this.#say(JSON.stringify(v));
  }

  /**
   * Joins `room` (32 hex digits) with `token` (64 hex digits): the first to join sets the token. `readOnly` is a
   * read-only room's `ro` ({@link ReadOnlyRoom.joinJson}). Answers the names of the others in it.
   */
  async join(room: string, token: string, readOnly?: Record<string, unknown> | null, ms = 15_000): Promise<string[]> {
    const a = await this.joinRoom(room, token, readOnly ? { ro: readOnly } : {}, ms);
    return Array.isArray(a.members) ? a.members.filter((m): m is string => typeof m === 'string') : [];
  }

  /**
   * Joins `room` with `token` and `fields` beside them in the join (`ro`, `mo`), and answers the hub's whole answer.
   * Throws where the hub refuses.
   */
  async joinRoom(room: string, token: string, fields: Record<string, unknown> = {}, ms = 15_000): Promise<Record<string, unknown>> {
    const answer = new Promise<Record<string, unknown>>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#joins.delete(room);
        reject(new Error('no answer in time'));
      }, ms);
      this.#joins.set(room, (v) => {
        clearTimeout(timer);
        resolve(v);
      });
    });
    this.sendJson({ join: room, token, ...fields });
    const a = await answer;
    if (a.ok !== true) throw new Error(`the relay refused: ${typeof a.err === 'string' ? a.err : 'join'}`);
    return a;
  }

  /** Leaves `room`. */
  leave(room: string): void {
    this.sendJson({ leave: room });
  }

  /**
   * Says `payload` (already sealed) to everyone else in `room`; with `keep` the hub also keeps it for whoever joins
   * later (300 frames, 7 days or more as the relay is set).
   */
  sendRoom(room: string, payload: Uint8Array, keep = false): void {
    this.#say(concat(Uint8Array.of(keep ? Kind.TO_ROOM_KEPT : Kind.TO_ROOM), hexOrThrow(room, 'room'), payload));
  }

  /** Says `payload` in `room` to the devices of `to` alone, where the hub takes that; to everyone otherwise. */
  sendRoomTo(room: string, to: string, payload: Uint8Array): void {
    if (!this.info.roomOne) return this.sendRoom(room, payload, false);
    this.#say(concat(Uint8Array.of(Kind.TO_ROOM_ONE), hexOrThrow(room, 'room'), hexOrThrow(to, 'name'), payload));
  }

  /** A reaction in `room`: 512 bytes at most, kept, and the one thing a reader in a read-only room may say to all. */
  sendReaction(room: string, payload: Uint8Array): void {
    const k = this.info.react ? Kind.TO_ROOM_REACTION : Kind.TO_ROOM_KEPT;
    this.#say(concat(Uint8Array.of(k), hexOrThrow(room, 'room'), payload));
  }

  /** A packet (already sealed) to every device of the name `to`; held for them while they are away. Answers its number. */
  sendTo(to: string, payload: Uint8Array): number {
    const seq = this.#seq;
    this.#seq = (this.#seq + 1) >>> 0;
    const n = new Uint8Array(4);
    new DataView(n.buffer).setUint32(0, seq);
    this.#say(concat(Uint8Array.of(Kind.TO_PEER), n, hexOrThrow(to, 'name'), payload));
    return seq;
  }

  /** Asks to be told when these names come and go (500 at most for a connection). */
  watch(ids: string[]): void {
    this.sendJson({ watch: ids });
  }

  /** Who holds a username: their name and public key (base64), or null. */
  async whois(username: string): Promise<{ id: string; key: string } | null> {
    const name = trim(username).replace(/^@+/, '').toLowerCase();
    const answer = this.next<Record<string, unknown>>((e) => {
      if (e.type === 'closed') throw new Error('the connection closed');
      if (e.type !== 'dir') return undefined;
      if (e.json.dir === 'whois' && e.json.name === name) return e.json;
      if (e.json.dir === 'err' && e.json.about === 'whois')
        throw new Error(`the relay refused: ${typeof e.json.err === 'string' ? e.json.err : 'whois'}`);
      return undefined;
    });
    this.sendJson({ dir: 'whois', name });
    const a = await answer;
    if (a.none === true) return null;
    return { id: String(a.id ?? ''), key: String(a.key ?? '') };
  }

  /** Closes the connection. */
  close(): void {
    if (this.#closed) return;
    try {
      this.#ws.close();
    } finally {
      this.#gone(null);
    }
  }

  #gone(code: number | null): void {
    if (this.#closed) return;
    this.#closed = true;
    for (const [room, done] of this.#joins) done({ room, ok: false, err: 'the connection closed' });
    this.#joins.clear();
    this.#events.emit({ type: 'closed', code });
  }

  #read(data: unknown): void {
    if (typeof data === 'string') {
      try {
        this.#readText(JSON.parse(data));
      } catch {
        // not JSON: nothing the hub says
      }
      return;
    }
    const b = bytesOf(data);
    if (!b) return;
    const e = readBinary(b);
    if (e) this.#events.emit(e);
  }

  #readText(v: Record<string, unknown>): void {
    if (!v || typeof v !== 'object') return;
    const room = typeof v.room === 'string' ? v.room : null;
    if (room) {
      if ('ok' in v) {
        const done = this.#joins.get(room);
        if (done) {
          this.#joins.delete(room);
          done(v);
        }
        return;
      }
      if (typeof v.came === 'string') return this.#events.emit({ type: 'roomCame', room, id: v.came });
      if (typeof v.went === 'string') return this.#events.emit({ type: 'roomWent', room, id: v.went });
    }
    if ('dir' in v) return this.#events.emit({ type: 'dir', json: v });
    if (typeof v.came === 'string') return this.#events.emit({ type: 'presence', id: v.came, here: true, at: null });
    if (typeof v.went === 'string')
      return this.#events.emit({ type: 'presence', id: v.went, here: false, at: typeof v.at === 'number' ? v.at : null });
    this.#events.emit({ type: 'text', json: v });
  }
}
