/**
 * A members-only space run from a backend: a platform's server, in Node (22 or later, or with `ws` passed in) or any
 * other runtime with a WebSocket, no browser. It signs in as the owner's key (or an admin's the owner named), opens the
 * space's chat, and keeps who is a member.
 *
 * ```ts
 * const admin = await MembersAdmin.open({ url: 'wss://satellite.im/hub', keys: ownerKeys, space, state: await load() });
 * admin.addMembers([alicePublicKey, bobPublicKey]); // one signed update; each gets an invite
 * admin.removeMember(bobId);                       // a new epoch: Bob reads nothing said from now on
 * admin.setHistoryPolicy({ lastDays: 30 });
 * setInterval(() => admin.tick(), 60 * 60 * 1000); // for lastDays: a new epoch each day
 * await save(admin.state());                       // after every change: it holds the space's keys
 * ```
 *
 * Nothing here is Node's own, so it can stay in `src` and run anywhere the rest does.
 */
import { type ConnectOptions, Hub } from './hub.ts';
import type { Keys } from './crypto.ts';
import { SpaceChat } from './chat.ts';
import { DAY_MS, type HistoryPolicy, type Member, type MemberList, MembersState } from './members.ts';
import type { Space } from './space.ts';

export class MembersAdmin {
  readonly hub: Hub;
  readonly chat: SpaceChat;

  private constructor(hub: Hub, chat: SpaceChat) {
    this.hub = hub;
    this.chat = chat;
    // Whoever is banned, by the roster or by a moderator's `ban` packet, is taken off the list: a host or a moderator
    // who may ban but may not change the list bans, and the backend that may takes their keys away.
    chat.on((e) => {
      if (e.type === 'roster' || e.type === 'banned' || e.type === 'members') this.#removeBanned();
    });
    this.#removeBanned();
  }

  /** Takes everyone banned here off the member list, in one update. */
  #removeBanned(): void {
    const members = this.chat.members;
    if (!members) return;
    const on = new Set(members.map((m) => m.id));
    const out = this.chat.banned.filter((id) => on.has(id));
    if (!out.length) return;
    try {
      this.chat.removeMembers(out);
    } catch {
      // Not the list's owner or one of its admins: nothing to do here.
    }
  }

  /**
   * Signs in to `url` as `keys` and opens `space` (members-only), from `state` where one was kept ({@link state}).
   * `device` names this connection (`backend` by default). Or pass `hub`, one already signed in as `keys`.
   */
  static async open(o: { url?: string; hub?: Hub; keys: Keys; space: Space; state?: unknown; name?: string; device?: string; connect?: ConnectOptions }): Promise<MembersAdmin> {
    if (!o.space.membersOnly) throw new Error('not a members-only space');
    if (!o.hub && !o.url) throw new Error('a hub to sign in to (url), or one signed in (hub)');
    const hub = o.hub ?? (await Hub.connect(o.url!, o.keys, o.device ?? 'backend', o.connect));
    try {
      const members = o.state instanceof MembersState ? o.state : MembersState.fromJson(o.state ?? null, o.space.owner, o.space.chatRoom);
      const chat = await SpaceChat.open(hub, o.space, o.name ?? 'Admin', { members });
      return new MembersAdmin(hub, chat);
    } catch (err) {
      if (!o.hub) hub.close();
      throw err;
    }
  }

  /** Lets in the one whose public key (66 hex) this is, and sends them an invite. */
  addMember(key: string): MemberList {
    return this.chat.addMember(key);
  }

  /** Lets in all of these (public keys), as one signed update. */
  addMembers(keys: string[]): MemberList {
    return this.chat.addMembers(keys);
  }

  /** Puts `id` out: a new epoch starts, whose key they aren't given. */
  removeMember(id: string): MemberList {
    return this.chat.removeMember(id);
  }

  /** Puts all of these (ids) out, as one signed update and one new epoch. */
  removeMembers(ids: string[]): MemberList {
    return this.chat.removeMembers(ids);
  }

  /** The members, or null where the whole list isn't here yet. */
  members(): Member[] | null {
    return this.chat.members;
  }

  /** Sets which old epochs a newcomer is given from now on. */
  setHistoryPolicy(policy: HistoryPolicy | 'all' | 'fromJoin' | { lastDays: number }): MemberList {
    return this.chat.setHistoryPolicy(policy);
  }

  /** Starts a new epoch now. */
  rotate(): MemberList {
    return this.chat.rotateKeys();
  }

  /**
   * Starts a new epoch where the policy is `lastDays` and the current one began `every` (a day) or more ago, so that a
   * newcomer's window is that wide at most. Answers whether it did. Call it every hour or so.
   */
  tick(now = Date.now(), every = DAY_MS): boolean {
    const l = this.chat.memberList;
    if (!l || l.policy.kind !== 'lastDays' || now - l.epochAt < every) return false;
    this.chat.rotateKeys();
    return true;
  }

  /** What to keep between runs and pass back as `state`: the list and the keys. Keep it as safe as the key itself. */
  state(): Record<string, unknown> {
    return this.chat.membersState!.toJson();
  }

  close(): void {
    this.chat.close();
    this.hub.close();
  }
}
