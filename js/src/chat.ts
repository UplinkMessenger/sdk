/**
 * A space's chat (`lib/voice/hangout.dart`, `HangoutRoom`; `core/src/chat.rs`): its room on the hub, sealed with the
 * space's key, where messages, edits, deletions, the roster and moderation are said. Each packet is JSON with its kind
 * in `t`.
 *
 * Who wrote what: a message, an edit, a deletion and a kick are signed by whoever says them (`PROTOCOL.md`, and
 * {@link signPacket} here), so neither the relay nor another member can say one in someone's name. What an app that
 * doesn't sign yet writes is read as before: its writer is the one the hub says sent it.
 *
 * History: the hub keeps the newest kept packets of a room (a message, an edit, a deletion, the roster) for whoever
 * joins later; coming in, a device also asks (`sync?`) for what it missed, and the one there with the lowest name
 * answers (`hist`), so one copy comes back, not one from each. A signed message in an answer is read by its own
 * signature; an unsigned one only as the answerer's own.
 */
import { type Keys, fromHex, idOf, open as openSealed, randomBytes, seal, toHex, utf8 } from './crypto.ts';
import { openSigned, signPacket } from './signed.ts';
import { type Embed, type EmbedInput, EMBEDS_MOST, checkEmbed, embedFallback, embedJson, embedOf, embedsOf } from './embed.ts';
import { Emitter } from './emitter.ts';
import type { Hub, HubEvent } from './hub.ts';
import { isObject, parse, stringify } from './json.ts';
import { Refused } from './refused.ts';
import { permToWrite, Role, Roster } from './roster.ts';
import { Space } from './space.ts';
import {
  AHEAD_MOST_MS, MESSAGE_DEPTH_MOST, NAME_MOST, VERSION_MOST, WORDS_MOST, cut, depth, first, intIn, isFormat, isHex, isId, timeOf,
  trim,
} from './text.ts';
import {
  type AutomodRules, type AutomodVerdict, AUTOMOD_DEFAULT, automodCheck, automodCheckName, automodStandIn,
} from './automod.ts';
import { AutomodApproval, SpaceAutomod } from './automod_signed.ts';
import {
  BanBook, type BanSwitch, HideBook, type HideSwitch, MODERATOR_CATEGORY, NOTE_MOST, REASON_MOST, REPORTS_KEPT_MOST,
  REPORTS_PER_MINUTE, REPORT_KEYS_MOST, REPORT_REASONS, type Report, type ReportKeys, ReportKeysBook, type ReportReason,
  type ReportTarget, TIMED_OUT_ASIDE_MOST, TIMEOUT_FOREVER, type Timeout, TimeoutBook, type Evidence, evidenceOf,
  mayBanBy, mayDeleteBy, mayHideBy, mayRemoveBy, maySetReportKeysBy, maySetRoleBy, mayTimeoutBy, openReport, reasonOf, reportDedupeKey,
  reportKeysOf, sealReport, verifyEvidence,
} from './moderation.ts';
import {
  type HistoryPolicy, type Member, type MembersUpdate, BOXES_AT_ONCE, INVITE_BOXES_MOST, MemberList, MembersState,
  boxesOwed, frameEpoch, historyPolicy, owedEpochs, openBox, openFrame, openInvite, planUpdate, sealFrame, sealInvite,
} from './members.ts';
import { type PushRegistration, PushKeys, askRelay, hintFor, hintFrame, isLeader, parentOf, regFrame, sealHint, unregFrame } from './push.ts';
import {
  type CommentSwitch, type PinList, PINS_MOST, PinBook, SwitchBook, commentsOpenAt, isMessageId, mayPin, mayTurnComments, pinIdsOf,
} from './pins.ts';
import {
  type Channel, type ChannelInput, type GroupList, type GroupProfile, type GroupProfileInput, type HeldProfile, channelEpochKey,
  channelJson, channelsOf, checkChannels, isChannelId, newerSigned, profileJson, profileOf, versionOf,
} from './groups.ts';

/** The most messages kept here and handed to someone catching up. */
export const KEEP = 5000;
const ANSWER_MOST = 1000;
/** The most moderators' approvals kept of one message, and handed on in one packet (each about 360 bytes as said). */
const SIGNERS_MOST = 8;
const APPROVALS_AT_ONCE = 100;
/** The most bytes in a message as said, to go in one of the hub's packets (64 KB, sealed) and one lot of a history. */
export const MESSAGE_MOST = 48_000;
/**
 * A history's entry for a signed message carries the message's own fields too, for readers that don't know signed
 * packets, where it stays under this many bytes.
 */
const BOTH_MOST = 24_000;
/** The most bytes in one entry of a history: with more it fits no packet, and the hub closes whoever sends it. */
const ENTRY_MOST = 64_000;
/** The most messages waiting for the post their thread hangs from. */
const WAITING_MOST = 1000;
/** The most comments kept aside while comments on their post are off. */
const CLOSED_MOST = 1000;
/** Pin lists and comment switches handed on in one packet with a history. */
const MARKS_AT_ONCE = 100;
/**
 * How deep comments nest: a post is 0, a comment on it 1, a reply to the comment 2, a reply to that 3. A message one
 * deeper is refused at the writer and dropped by readers.
 */
export const THREAD_DEPTH_MOST = 3;
/** The most deleted messages kept as a placeholder for the replies under them. */
const GONE_MOST = KEEP;
/** The most characters (Unicode scalar values) in a reaction's emoji. */
export const EMOJI_MOST = 16;
/** The most emoji one person has on one message. */
export const REACTIONS_PER_PERSON = 20;
/** The most reactions kept, the oldest heard going first. */
const REACTIONS_MOST = 50_000;
const REACTIONS_AT_ONCE = 100;
/** The most people held as here. */
export const PRESENT_MOST = 1000;
/**
 * How often one asker's catching up is answered: this many times in this many milliseconds (a device coming back after
 * a dropped connection asks again).
 */
const ANSWERS_MOST = 3;
const ANSWERS_IN = 30_000;

type Json = Record<string, unknown>;

/**
 * What is said in a members-only room under the seed's key (epoch 0), about the list: the list, its pages, key boxes, and
 * asking for either. Nothing else is read there, and none of these anywhere else.
 */
const MEMBER_KINDS = new Set(['members', 'mpage', 'mkeys', 'mkeys?', 'members?']);
/** The most packets kept for an epoch whose key hasn't come; how long between asking for keys or the list again. */
const STALLED_MOST = 1000;
const ASK_AGAIN_MS = 10_000;

/** An invite to a members-only space ({@link SpaceChat.readInvite}): open it with `SpaceChat.open(hub, space, name, { members })`. */
export interface Invite {
  space: Space;
  /** Who invited: their name and key. */
  from: string;
  fromKey: string;
  /** The list and the keys it gave: pass it to {@link SpaceChat.open}, and keep it ({@link MembersState.toJson}). */
  members: MembersState;
}

// Signed packets live in signed.ts, so push.ts can sign hints without importing the chat.
export { signedMessage, signPacket, openSigned } from './signed.ts';

/** The JSON object `text` is; null where it is not one. */
function objectOf(text: string): Json | null {
  try {
    const v = parse(text);
    return isObject(v) ? v : null;
  } catch {
    return null;
  }
}

/** A message in a space's chat. */
export interface Message {
  /** 16 hex digits, made by its writer. */
  id: string;
  /** Its writer's name on the hub, as the hub said it. */
  from: string;
  /** The name its writer wrote under. */
  name: string;
  /** The words. */
  text: string;
  /** When it was written, in milliseconds since 1970. */
  at: number;
  /** When it was last edited. */
  edited: number | null;
  /** The message it replies to. */
  replyTo: string | null;
  /** The thread it is in: the id of the post the thread hangs from, at every depth. */
  thread: string | null;
  /**
   * What it answers in its thread: the post for a comment, the comment or reply for a reply (`pa` on the wire, where
   * that isn't the post). Null for a post.
   */
  parent: string | null;
  /**
   * How deep it is: 0 a post, 1 a comment, 2 a reply, 3 a reply to a reply ({@link THREAD_DEPTH_MOST}). Set by the
   * chat that takes it; read alone, a reply is taken to be 2.
   */
  depth: number;
  /** Its cards ({@link Embed}): what an app built on Uplink put in it. */
  embeds: Embed[];
  /** A post sent with comments off (`nc`): comments under it aren't taken until its writer or a moderator turns them on. */
  noComments?: boolean;
  /**
   * Everything it said, for what this library doesn't read yet (files, stickers, polls…). A whole number written `1.0`
   * is a `Number` object in it ({@link parse}).
   */
  raw: Json;
  /**
   * Where the automod held or blocked it ({@link SpaceChat.held}): why. On this install's own message, held: the others
   * see it only once a moderator lets it through.
   */
  automod?: AutomodVerdict;
  /**
   * Whether its writer signed it: `from` is then the name of the key that signed, whatever the relay said. Where false,
   * `from` is only who the relay (or, in a history, a manager of the space) says wrote it.
   */
  signed: boolean;
  /** The signed packet it came in, to hand on in a history. */
  packet: string | null;
  /** Its latest signed edit's packet, handed on after it. */
  editPacket: string | null;
  /**
   * On this install's own message, where a moderator hid it for review ({@link SpaceChat.hide}): who, and when. The
   * others see it only once it is shown again.
   */
  hidden?: { by: string; at: number };
}

/** The first ten of `list` that are strings (looked at by `of`), trimmed: a poll's answers, the files' names. */
function tenOf(list: unknown, of: (x: unknown) => unknown): string[] {
  return (Array.isArray(list) ? list.slice(0, 10) : []).map(of).filter((x) => typeof x === 'string').map(trim);
}

/**
 * What the automod reads of a message: its words, its poll's answers, its files' names, and of each card the title (else
 * its kind, as that is shown then), the words, the footer, the facts and the buttons' labels. What is empty is left out, one
 * to a line. An approval is of exactly this (`automod/README.md`), so every library and the app build it alike.
 */
export function automodText(m: Message): string {
  const raw = isObject(m.raw) ? m.raw : {};
  return [
    m.text,
    ...tenOf(isObject(raw.pl) ? raw.pl.o : null, (x) => x),
    ...tenOf(raw.a, (x) => (isObject(x) ? x.n : null)),
    ...m.embeds.flatMap((e) => [
      e.title || e.kind, e.description, e.footer,
      ...e.fields.map((f) => (f.name ? `${f.name} ${f.value}` : f.value)),
      ...e.actions.map((a) => a.label),
    ]),
  ].filter((x) => x !== '').join('\n');
}

/** A message as said in the room: who wrote it is not in it, since the hub says who sent it. */
export function messageJson(m: Message): Json {
  const j: Json = { id: m.id, x: m.text, at: m.at, n: m.name };
  if (m.embeds?.length) {
    j.x = embedFallback(m.text, m.embeds);
    j.w = m.text;
    j.em = m.embeds.map(embedJson);
  }
  if (m.edited != null) j.ed = m.edited;
  if (m.replyTo != null) j.rp = { id: m.replyTo };
  if (m.thread != null) j.th = m.thread;
  if (m.thread != null && m.parent != null && m.parent !== m.thread) j.pa = m.parent;
  if (m.thread == null && m.noComments === true) j.nc = true;
  return j;
}

/** Whether a message holds more than words (files, a sticker, a poll): its words are then in `w`, not `x`. */
const hasExtras = (j: Json): boolean => 'a' in j || 'st' in j || 'pl' in j;

/** A message from what `from` said; null where it is not one. From JSON text, read it with {@link parse}. */
export function messageOf(j: unknown, from: string): Message | null {
  if (!isObject(j) || depth(j) > MESSAGE_DEPTH_MOST) return null;
  const { id, x } = j;
  const at = timeOf(j.at);
  if (typeof id !== 'string' || typeof x !== 'string' || at === null) return null;
  const embeds = embedsOf(j.em);
  const extras = hasExtras(j) || embeds.length > 0;
  const text = trim(extras ? (typeof j.w === 'string' ? j.w : '') : x);
  if (!text && !extras) return null;
  const thread = threadIdOf(j.th, id);
  // `pa` is read as `th` is, and only beside one: anything else is no `pa`, and a comment answers its post.
  const pa = thread === null ? null : threadIdOf(j.pa, id);
  const parent = thread === null ? null : (pa ?? thread);
  return {
    id,
    from,
    name: typeof j.n === 'string' ? cut(j.n, NAME_MOST) : '',
    text: first(text, WORDS_MOST),
    at,
    edited: timeOf(j.ed),
    replyTo: isObject(j.rp) && typeof j.rp.id === 'string' ? j.rp.id : null,
    thread,
    parent,
    depth: thread === null ? 0 : parent === thread ? 1 : 2,
    embeds,
    ...(thread === null && j.nc === true ? { noComments: true } : {}),
    raw: j,
    signed: false,
    packet: null,
    editPacket: null,
  };
}

/** A thread's id (`th`, `pa`): 1 to 64 characters, not the message's own; else null. */
function threadIdOf(v: unknown, id: string): string | null {
  return typeof v === 'string' && v && first(v, 64) === v && v !== id ? v : null;
}

const sizeOf = (j: Json): number => utf8(stringify(j)).length;

/**
 * What a history says of `m`: a signed message by its packet (and its latest signed edit after it), with its own fields
 * beside the packet where that stays small, for readers that don't know signed packets.
 */
function stored(m: Message): Json[] {
  let j: Json = { ...(isObject(m.raw) ? m.raw : messageJson(m)), f: m.from };
  if (m.edited !== null) {
    // The words as they stand now: what a reader that knows no packets shows.
    j.x = messageJson(m).x;
    // A message with files, a sticker, a poll or cards has its words in `w` ({@link messageOf}).
    if (hasExtras(j) || 'em' in j) j.w = m.text;
    j.ed = m.edited;
  }
  if (m.packet === null) return [j];
  for (const k of ['k', 't', 'sg']) delete j[k];
  j.p = m.packet;
  if (sizeOf(j) > BOTH_MOST) j = { f: m.from, p: m.packet };
  return m.editPacket === null ? [j] : [j, { f: m.from, p: m.editPacket }];
}

/**
 * Whether a message's words can be edited: words only, never a poll, a sticker, a plugin's note or a voice message. Only
 * its writer edits it.
 */
export function editable(m: Message): boolean {
  return !['pl', 'st', 'pn'].some((k) => k in m.raw) && m.raw.vo !== 1;
}

/** A post or a comment and the replies under it ({@link SpaceChat.tree}), oldest first. */
export interface ThreadNode {
  id: string;
  /** 0 a post, to {@link THREAD_DEPTH_MOST}. */
  depth: number;
  /** Null where it was deleted and replies stay under it: shown as a placeholder. */
  message: Message | null;
  children: ThreadNode[];
}

/** The reactions with one emoji on a message ({@link SpaceChat.reactions}). */
export interface ReactionCount {
  emoji: string;
  count: number;
  /** Who reacted, first first. */
  by: string[];
  /** Whether this install is among them. */
  mine: boolean;
}

/** One person's latest reaction with one emoji on one message, as signed: `on` false where they took it back. */
interface Reaction {
  id: string;
  by: string;
  emoji: string;
  on: boolean;
  at: number;
  packet: string;
}

/** A deleted message kept as a placeholder, for the replies under it. */
interface Gone {
  id: string;
  thread: string | null;
  parent: string | null;
  depth: number;
  at: number;
}

/**
 * Whether `e` is a reaction's emoji: 1 to {@link EMOJI_MOST} characters, trimmed, with no white space, control or format
 * characters but those emoji are made of (U+200D, and the tags U+E0020–U+E007F of a flag).
 */
export function isEmoji(e: unknown): e is string {
  if (typeof e !== 'string' || !e) return false;
  const cs = Array.from(e);
  if (cs.length > EMOJI_MOST) return false;
  return cs.every((c) => {
    const n = c.codePointAt(0)!;
    if (n === 0x200d || (n >= 0xe0020 && n <= 0xe007f)) return true;
    return n >= 0x20 && !(n >= 0x7f && n < 0xa0) && !isFormat(c) && trim(c) === c;
  });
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

/** Someone in the space's chat. */
export interface Person {
  id: string;
  name: string;
  username: string | null;
}

/** What happens in a space's chat. */
export type ChatEvent =
  /** A message, new or caught up on. */
  | { type: 'message'; message: Message }
  /**
   * A message was edited; `from` is its writer. Whoever keeps messages of their own changes theirs only where the writer
   * is the same: an id says nothing of who it belongs to.
   */
  | { type: 'edited'; id: string; from: string; text: string }
  /** A message was taken away; `from` is its writer, as for `edited`. */
  | { type: 'deleted'; id: string; from: string }
  /** Someone said who they are. */
  | { type: 'hello'; person: Person }
  /** Someone left. */
  | { type: 'left'; id: string }
  /** Someone started or stopped typing. */
  | { type: 'typing'; id: string; on: boolean }
  /** A newer roster was taken. */
  | { type: 'roster'; roster: Roster }
  /** The automod held or blocked a message ({@link SpaceChat.held}); a moderator may let it through. */
  | { type: 'held'; message: Message; verdict: AutomodVerdict }
  /** A moderator let a held message through: a `message` event follows. */
  | { type: 'released'; id: string; by: string }
  /** Someone reacted to a message with `emoji` (`on`), or took their reaction back. */
  | { type: 'reaction'; id: string; from: string; emoji: string; on: boolean }
  /** The space's automod rules changed. */
  | { type: 'automod'; rules: AutomodRules }
  /** The pinned messages changed: their ids, pinned message #1 first ({@link SpaceChat.pins}). */
  | { type: 'pins'; ids: string[] }
  /** Comments on post `id` were turned on or off ({@link SpaceChat.commentsOpen}). */
  | { type: 'comments'; id: string; open: boolean }
  /** A group's channels changed ({@link SpaceChat.channels}). */
  | { type: 'channels'; channels: Channel[] }
  /** A group's profile changed ({@link SpaceChat.profile}). */
  | { type: 'profile'; profile: GroupProfile }
  /** This install was put out of the space. */
  | { type: 'removed'; banned: boolean }
  /**
   * A moderator hid message `id` (by `from`) for review, or showed it again (`on` false). For everyone but its writer a
   * `held` or `released` event comes with it.
   */
  | { type: 'hidden'; id: string; from: string; on: boolean; by: string }
  /** `member`'s timeout changed: until when they are timed out now (null: they aren't), everywhere or in `channel`. */
  | { type: 'timeout'; member: string; until: number | null; channel: string | null }
  /** `member` was banned by a `ban` packet, or the ban was lifted (`on` false). A roster's bans come in `roster`. */
  | { type: 'banned'; member: string; on: boolean }
  /** A report reached this install, one of the keys reports go to ({@link SpaceChat.reportKeys}). */
  | { type: 'report'; report: Report }
  /** A members-only space's member list changed ({@link SpaceChat.memberList}). */
  | { type: 'members'; list: MemberList }
  /**
   * A members-only space's push keys changed ({@link SpaceChat.pushKeys}): its members' key turned, or the first came.
   * An app that keeps them for a background push handler ({@link PushKeys.toJSON}) keeps these now. Never said in a
   * space that isn't members-only, nor at open.
   */
  | { type: 'pushKeys'; keys: PushKeys }
  /** The relay connection closed (`code` as the hub's {@link HubEvent} said it). */
  | { type: 'closed'; code: number | null };

/** What `marks` hands on: pin lists, comment switches, a group's channels and its profile. */
const MARK_KINDS = new Set(['pins', 'cmts', 'group', 'gprof', 'hide', 'tmo', 'ban', 'rkeys']);

/** Why a message a moderator hid is held. */
const HIDDEN_VERDICT: AutomodVerdict = { action: 'hold', severity: 0, reasons: [{ category: MODERATOR_CATEGORY, severity: 0, match: '' }] };
const s0 = (l: { by: string }[]) => l[l.length - 1]?.by ?? '';

const order = (a: Message, b: Message) => a.at - b.at || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);

/**
 * Whether `by` may take `m` away: its writer, the owner, or one above them with the right to manage messages. The app
 * signs no deletion yet, so an unsigned one, whose sender is only the relay's word, counts of a signed message too, but
 * never from its writer, and never of one by whoever runs the chat ({@link runsChat}).
 */
function mayDelete(r: Roster, by: string, signed: boolean, m: Message): boolean {
  if (by === m.from) return signed || !m.signed;
  return above(r, by, m.from) && (signed || !m.signed || !runsChat(r, m.from));
}

/** Whether `by` may take away what `writer` wrote: the owner, or one above them with the right to manage messages. */
function above(r: Roster, by: string, writer: string): boolean {
  return r.isOwner(by) || (r.can(by, 'manageMessages') && r.outranks(by, writer));
}

/** The owner, and who isn't banned and may manage messages, changes the roster or ranks with a moderator or above. */
function runsChat(r: Roster, id: string): boolean {
  return r.isOwner(id) || (!r.isBanned(id) && (r.can(id, 'manageMessages') || r.canManage(id) || r.roleOf(id).rank >= 20));
}

/** A reaction's place: one for each message, writer and emoji. */
const reactionKey = (id: string, by: string, emoji: string): string => `${id}\n${by}\n${emoji}`;

/** A space's chat, open: joined on the hub, hearing and saying. */
export class SpaceChat {
  readonly hub: Hub;
  readonly space: Space;
  readonly room: string;
  #name: string;
  #roster: Roster;
  /** Oldest first, by when written and then id. */
  #messages: Message[] = [];
  #byId = new Map<string, Message>();
  #present = new Map<string, Person>();
  /** Messages in a thread whose parent (post, comment or reply) isn't shown yet, by that parent's id. */
  #waiting = new Map<string, Message[]>();
  /** Deleted messages with replies under them, kept as placeholders, by id. */
  #gone = new Map<string, Gone>();
  /** Reactions by message, writer and emoji ({@link reactionKey}), the one heard longest ago first. */
  #reactions = new Map<string, Reaction>();
  /** The keys of {@link #reactions} by message. */
  #reactionsOf = new Map<string, Set<string>>();
  #waitingCount = 0;
  /** Pin lists heard, each signer's newest ({@link PinBook}). */
  #pinBook = new PinBook();
  /** The pins last told of, to tell only of a change. */
  #pinsSaid: string[] = [];
  /** Comment switches heard, each post's and signer's newest. */
  #switches = new SwitchBook();
  /** Comments not taken while comments on their post are off, by id, the one set aside longest ago first. */
  #closed = new Map<string, Message>();
  /** When each asker's catching up was last answered. */
  #answered = new Map<string, number[]>();
  /** The space's automod rules as signed; null: none yet, so the default's. */
  #automod: SpaceAutomod | null = null;
  /** The rules let go when a roster no longer let their signer set them: what an admin sets next goes on from them. */
  #automodGone: SpaceAutomod | null = null;
  #refused = new Refused();
  /** Messages the automod held or blocked, by id, until a moderator lets them through or takes them away. */
  #held = new Map<string, { message: Message; verdict: AutomodVerdict }>();
  /** Approvals heard, by message id: a message may come after its approval, and newcomers are handed them. */
  #approvals = new Map<string, Map<string, AutomodApproval>>();
  /** Rules signed by someone the roster doesn't trust yet (an admin whose roster hasn't come): tried again with each. */
  #waitingAutomod = new Map<string, SpaceAutomod>();
  #events = new Emitter<ChatEvent>();
  #off: () => void;
  /** A members-only space's list and keys (`members.ts`); null in any other space. */
  #members: MembersState | null = null;
  /** Whether the hub said it lets only members in (`mo: true` in its answer to the join). */
  #relayChecks = false;
  /** Packets under an epoch whose key isn't here yet, to read once it is. */
  #stalled: { from: string; payload: Uint8Array }[] = [];
  /** When each asker's asking for keys or the list was last answered: apart from catching up. */
  #answeredMembers = new Map<string, number[]>();
  /** When keys and the list were last asked for. */
  #askedAt = { keys: -Infinity, list: -Infinity };
  /** In a channel, its group's chat, which holds the roster, the list of channels and the members (shared). */
  #group: SpaceChat | null = null;
  /** In a group, the chats of its channels open from it, to hand the roster and keys to. */
  #channelChats = new Set<SpaceChat>();
  /** In a group, the list of channels held, and its profile. */
  #groupList: GroupList | null = null;
  #profile: HeldProfile | null = null;
  /** Hide switches on this room's messages; and, in the group (or a space with no channels), timeouts, bans and where reports go. */
  #hides = new HideBook();
  #timeouts = new TimeoutBook();
  #bans = new BanBook();
  #reportKeysBook = new ReportKeysBook();
  /** Messages kept aside because their writer was timed out when they wrote them. */
  #timedAside = new Map<string, Message>();
  /** When this install sent its latest reports; and the reports that reached it, one for each reporter and target. */
  #reportsSent: number[] = [];
  #reportsHeard = new Map<string, Report>();

  private constructor(hub: Hub, space: Space, name: string) {
    this.hub = hub;
    this.space = space;
    this.room = space.chatRoom;
    this.#name = name;
    this.#roster = space.owner ? Roster.firstIn(space.owner, space.kind, space.rosterRoom) : Roster.first('', space.kind);
    // Listen before joining: the room's kept packets come right after the join's answer.
    this.#off = hub.on((e) => this.#hubSaid(e));
  }

  /**
   * Joins `space`'s chat on `hub`, as `name`, and asks for what was missed. `options.roster` is a roster held from
   * before (kept from a `roster` event, say), believed where it is signed for the space's owner: the hub keeps only a
   * room's newest packets, so a roster said long ago may no longer be among them. `options.messages` are those of a chat
   * of this space held before ({@link SpaceChat.messages}, over a reconnect): they are held from the start, so each id
   * stays its first writer's, and what was edited or deleted meanwhile is heard for them.
   */
  static async open(hub: Hub, space: Space, name: string, options: { roster?: Roster | null; messages?: readonly Message[]; members?: MembersState | unknown } = {}): Promise<SpaceChat> {
    if (space.channelOf) throw new Error("a channel is opened from its group's chat: group.openChannel(id)");
    return SpaceChat.#start(new SpaceChat(hub, space, name), options, null);
  }

  static async #start(
    chat: SpaceChat,
    options: { roster?: Roster | null; messages?: readonly Message[]; members?: MembersState | unknown },
    group: SpaceChat | null,
  ): Promise<SpaceChat> {
    const { hub, space } = chat;
    const held = group ? group.#roster : options.roster;
    if (held && held.replaces(chat.#roster) && held.trustedIn(space.owner, space.rosterRoom)) chat.#roster = held.clone();
    for (const m of options.messages ?? []) chat.#add({ ...m });
    const mo = space.membersJoin;
    if (group) {
      // The group's members and keys, shared: one list and one update cover every channel.
      chat.#group = group;
      chat.#members = group.#members;
      group.#channelChats.add(chat);
    } else if (mo) {
      const st = options.members;
      chat.#members = st instanceof MembersState ? st : MembersState.fromJson(st ?? null, space.owner, chat.room);
    }
    // Pushes are told of from here on, when they change: the keys held at open are the app's to keep as it opens.
    if (chat.#members) chat.#pushScope = chat.pushKeys.scope;
    try {
      if (mo) chat.#relayChecks = (await hub.joinRoom(chat.room, space.chatToken, { mo })).mo === true;
      else await hub.join(chat.room, space.chatToken);
    } catch (err) {
      chat.#off();
      if (group) group.#channelChats.delete(chat);
      throw err;
    }
    chat.#greet(null, true);
    chat.#askSync();
    if (chat.#members && !group) chat.#askMembers();
    return chat;
  }

  /** Calls `fn` with everything that happens from now on. Answers the function that stops it. */
  on(fn: (e: ChatEvent) => void): () => void {
    return this.#events.on(fn);
  }

  /** The first thing that happens from now on that `pick` answers something for. */
  next<R>(pick: (e: ChatEvent) => R | undefined, ms?: number): Promise<R> {
    return this.#events.next(pick, ms);
  }

  /** The messages held, oldest first. */
  get messages(): Message[] {
    return [...this.#messages];
  }

  /** Who has said they are here. */
  get people(): Person[] {
    return [...this.#present.values()];
  }

  /** The roster believed now. */
  get roster(): Roster {
    return this.#roster.clone();
  }

  /** The name this install writes under. */
  get name(): string {
    return this.#name;
  }

  /** Writes under `name` from now on, and tells everyone here. */
  rename(name: string): void {
    this.#name = cut(name, NAME_MOST);
    this.#greet(null, false);
  }

  // --- the automod (automod/README.md) ----------------------------------------------------------------------------

  /** The space's automod rules: as its owner or an admin set them, else the default (on, standard). */
  get automod(): AutomodRules {
    return this.#automod?.rules ?? AUTOMOD_DEFAULT;
  }

  /** The messages the automod held or blocked, oldest first, with why: for a moderator to let through or take away. */
  get held(): { message: Message; verdict: AutomodVerdict }[] {
    return [...this.#held.values()].sort((a, b) => order(a.message, b.message));
  }

  /** Whether this install may review what the automod holds: the owner, and whoever may manage messages. */
  get mayReview(): boolean {
    return this.#exempt(this.#me);
  }

  /** Sets the space's automod rules for everyone in it, signed. Only the owner and admins can. */
  setAutomod(rules: AutomodRules): void {
    if (!this.#roster.canManage(this.#me)) throw new Error('not allowed: only the owner and admins set the automod');
    const next = SpaceAutomod.next(this.room, rules, this.#automod ?? this.#automodGone, this.#roster.isOwner(this.#me), this.hub.keys, Date.now());
    this.#say({ t: 'automod', a: next.toJson() }, true, null);
    this.#takeAutomod(next);
  }

  /** Lets a held or blocked message through, for everyone: the owner, or one who manages messages above its writer. */
  approve(id: string): void {
    const h = this.#held.get(id);
    if (!h) throw new Error('no such held message');
    if (!this.mayApprove(id)) throw new Error("not allowed: you can't let their messages through");
    // Hidden by a moderator: shown again first, so the approval lets it through.
    if (this.#hiddenBy(h.message)) this.#sayHide(h.message, false);
    if (!this.#held.has(id)) return;
    const a = AutomodApproval.sign(this.room, id, h.message.edited ?? 0, automodText(h.message), this.hub.keys);
    this.#say({ t: 'amok', a: a.toJson() }, true, null);
    this.#takeApproval(a);
  }

  /** Whether this install may let held message `id` through: the owner, or one who manages messages above its writer. */
  mayApprove(id: string): boolean {
    const h = this.#held.get(id);
    return h !== undefined && (this.#roster.isOwner(this.#me) || (this.#roster.can(this.#me, 'manageMessages') && this.#roster.outranks(this.#me, h.message.from)));
  }

  /** Takes held message `id` away, for everyone: {@link SpaceChat.delete} of a held message. */
  reject(id: string): void {
    if (!this.#held.has(id)) throw new Error('no such held message');
    this.delete(id);
  }

  /** How many messages are held for review here: for a badge. */
  get heldCount(): number {
    return this.#held.size;
  }

  /** Whose messages the automod doesn't look at: the owner's, and those of whoever may manage messages. */
  #exempt(id: string): boolean {
    return this.#roster.isOwner(id) || this.#roster.can(id, 'manageMessages');
  }

  /** `name` as others are shown it: a stand-in where the automod finds it unfit. */
  #shownName(id: string, name: string): string {
    return id === this.#me || this.#exempt(id) || automodCheckName(name, this.automod).ok ? name : automodStandIn(id);
  }

  /** Shows `msg`, or holds it for review where the automod says so. */
  #consider(msg: Message): void {
    msg.name = this.#shownName(msg.from, msg.name);
    const verdict = this.#verdict(msg);
    if (verdict) this.#hold(msg, verdict);
    else this.#show(msg);
  }

  #hold(message: Message, verdict: AutomodVerdict): void {
    message.automod = verdict;
    this.#held.set(message.id, { message, verdict });
    // The newest kept, as many as the chat keeps.
    while (this.#held.size > KEEP) this.#held.delete(this.#held.keys().next().value!);
    this.#events.emit({ type: 'held', message, verdict });
  }

  /** Puts `message` in the timeline, and the comments that were waiting for it, each looked at in turn. */
  #show(message: Message): void {
    if (!this.#add(message)) return;
    this.#events.emit({ type: 'message', message });
    this.#unwait(message.id);
  }

  /** Takes again what waited for `id`, now shown: each is looked at as if it came now. */
  #unwait(id: string): void {
    const lot = this.#waiting.get(id) ?? [];
    this.#waiting.delete(id);
    this.#waitingCount -= lot.length;
    // Another's may have come under its id while it waited: #take passes over it.
    for (const c of lot) this.#take(c);
  }

  /** Why `msg` is held or blocked; null where it is shown (its writer's own, a moderator's, let through, or fine). */
  #verdict(msg: Message): AutomodVerdict | null {
    if (msg.from === this.#me) return null;
    // Hidden by a moderator: held, whoever wrote it, until it is shown again.
    if (this.#hiddenBy(msg)) return HIDDEN_VERDICT;
    if (this.#exempt(msg.from)) return null;
    if (this.#letThrough(msg)) return null;
    const v = automodCheck(automodText(msg), this.automod);
    return v.action === 'allow' ? null : v;
  }

  /** Whether a moderator let `msg` through as it stands, words and all, who may under the roster held now. */
  #letThrough(msg: Message): boolean {
    const all = this.#approvals.get(msg.id);
    if (!all) return false;
    const text = automodText(msg);
    for (const a of all.values()) if (a.covers(msg.edited ?? 0, text) && a.countsFor(msg.from, this.#roster)) return true;
    return false;
  }

  #release(id: string, by: string): void {
    const h = this.#held.get(id);
    if (!h) return;
    this.#held.delete(id);
    delete h.message.automod;
    this.#events.emit({ type: 'released', id, by });
    this.#show(h.message);
  }

  /**
   * Keeps an approval: one for each signer of a message (their newest), a few signers a message. Where the message is
   * here, only one that counts for its writer is kept, so nobody can stand in a moderator's way by approving first;
   * nor one of other words under the same id and time.
   */
  #takeApproval(a: AutomodApproval): void {
    const m = this.#byId.get(a.id) ?? this.#held.get(a.id)?.message;
    if (m && !a.countsFor(m.from, this.#roster)) return;
    if (m && a.edited === (m.edited ?? 0) && !a.covers(a.edited, automodText(m))) return;
    const bySigner = this.#approvals.get(a.id) ?? new Map<string, AutomodApproval>();
    const had = bySigner.get(a.by);
    if (had && (had.edited > a.edited || (had.edited === a.edited && had.words === a.words))) return;
    bySigner.delete(a.by);
    bySigner.set(a.by, a);
    while (bySigner.size > SIGNERS_MOST) bySigner.delete(bySigner.keys().next().value!);
    this.#approvals.delete(a.id);
    this.#approvals.set(a.id, bySigner);
    while (this.#approvals.size > KEEP) this.#approvals.delete(this.#approvals.keys().next().value!);
    const h = this.#held.get(a.id);
    if (h && this.#verdict(h.message) === null) this.#release(a.id, a.by);
    // This install's own, held as it went: no longer marked, and told so.
    const own = this.#byId.get(a.id);
    if (own && own.from === this.#me && own.automod && this.#letThrough(own)) {
      delete own.automod;
      this.#events.emit({ type: 'released', id: a.id, by: a.by });
    }
  }

  /** What is held, looked at again: a new roster may make its writer, or whoever let it through, a moderator. */
  #lookAgain(by: string): void {
    for (const [id, h] of [...this.#held]) {
      const v = this.#verdict(h.message);
      if (v === null) this.#release(id, by);
      else h.verdict = h.message.automod = v;
    }
  }

  #takeAutomod(a: SpaceAutomod): void {
    this.#automod = a;
    this.#automodGone = null;
    for (const [by, w] of [...this.#waitingAutomod]) if (!w.newerThan(a)) this.#waitingAutomod.delete(by);
    this.#events.emit({ type: 'automod', rules: a.rules });
    // What the new rules let through is shown now.
    this.#lookAgain(a.by);
  }

  get #me(): string {
    return this.hub.id;
  }

  // --- pushes (push.ts, PROTOCOL.md "Push") -----------------------------------------------------------------------

  /**
   * The key this space's pushes are named and sealed with ({@link PushKeys.of}): the space's key. A space whose members'
   * key turns when someone is put out (members-only spaces) names that one here, so the removed are left registered
   * where nobody hints any more.
   */
  #pushKey(): Uint8Array {
    // In a members-only space, the newest epoch's key held: a removed member is never given the next.
    const st = this.#members;
    const k = st ? this.#epochKey(st.newestKey) : null;
    return k ? k.key : this.space.key;
  }

  /** This device's push registration and the scope it was made in, to make again when a members-only key turns. */
  #pushReg: { reg: PushRegistration; scope: string } | null = null;

  /**
   * In a members-only space, the scope of the push keys last told of (a `pushKeys` event), whether or not this device
   * registered; null in any other space, which never tells of them.
   */
  #pushScope: string | null = null;

  /**
   * Where a members-only space's key turned: tells of the new push keys (a `pushKeys` event) and, where this device
   * registered for the space's pushes, registers it in the new scope, out of the old.
   */
  #followPushKey(): void {
    const keys = this.pushKeys;
    if (this.#pushScope !== null && this.#pushScope !== keys.scope) {
      this.#pushScope = keys.scope;
      this.#events.emit({ type: 'pushKeys', keys });
    }
    const was = this.#pushReg;
    if (!was || !this.hub.info?.push) return;
    if (keys.scope === was.scope) return;
    try {
      this.hub.sendJson(unregFrame(was.scope));
      this.hub.sendJson(regFrame(keys, was.reg, this.#me));
      this.#pushReg = { reg: was.reg, scope: keys.scope };
    } catch {
      // closed: registered again on the next turn
    }
  }

  /** What this space's pushes are named and sealed with: for opening a pushed hint ({@link openHint}). */
  get pushKeys(): PushKeys {
    return PushKeys.of(this.#pushKey());
  }

  /**
   * Registers this device for the space's pushes, and waits for the relay to take it. Throws where the relay sends no
   * pushes or refuses. Register again whenever the token changes.
   */
  async registerPush(reg: PushRegistration): Promise<void> {
    const keys = this.pushKeys;
    await askRelay(this.hub, regFrame(keys, reg, this.#me));
    this.#pushReg = { reg, scope: keys.scope };
  }

  /** Takes this device off the space's pushes. {@link unregisterAllPush} takes it off every space's, for signing out. */
  async unregisterPush(): Promise<void> {
    this.#pushReg = null;
    await askRelay(this.hub, unregFrame(this.pushKeys.scope));
  }

  /** Hands the relay the hint for `m`, just sent, where the relay takes hints and `m` may wake anyone. Never throws. */
  #hint(m: Message): void {
    if (!this.hub.info?.push) return;
    try {
      const parent = parentOf(m);
      const writer = parent === null ? null : (this.#byId.get(parent) ?? this.#held.get(parent)?.message)?.from ?? null;
      const hint = hintFor(m, this.#me, this.#roster, writer);
      if (!hint) return;
      const keys = this.pushKeys;
      this.hub.sendJson(hintFrame(keys, hint, sealHint(keys, this.hub.keys, hint)));
    } catch {
      // A hint that doesn't go never fails the send.
    }
  }

  #hubSaid(e: HubEvent): void {
    switch (e.type) {
      case 'roomPacket':
        if (e.room === this.room) this.#heard(e.from, e.payload);
        break;
      case 'roomWent':
        if (e.room === this.room) {
          this.#present.delete(e.id);
          this.#events.emit({ type: 'left', id: e.id });
        }
        break;
      case 'roomCame':
        // A newcomer is told who is here: once, to them alone.
        if (e.room === this.room) this.#greet(e.id, false);
        break;
      case 'closed':
        this.#events.emit({ type: 'closed', code: e.code });
        this.#off();
        break;
      case 'packet': {
        // A report sealed to this install, about this room.
        const r = openReport(this.hub.keys, e.from, e.payload);
        if (r && r.room === this.room) this.#takeReport(r);
        break;
      }
      case 'text':
        // The hub put this install out of a members-only room: it is no longer on the list.
        if (this.#members && e.json.room === this.room && e.json.out === 'members') this.#removedFromList();
        break;
    }
  }

  #add(m: Message): boolean {
    if (this.#byId.has(m.id)) return false;
    this.#byId.set(m.id, m);
    // Shown again (let through after an edit held it, or said again after its deletion): no longer a placeholder.
    this.#gone.delete(m.id);
    // Mostly at the end: find the place from the back.
    let i = this.#messages.length;
    while (i > 0 && order(this.#messages[i - 1]!, m) > 0) i--;
    this.#messages.splice(i, 0, m);
    while (this.#messages.length > KEEP) this.#byId.delete(this.#messages.shift()!.id);
    return true;
  }

  /**
   * Takes `m`, heard or handed on, where the roster lets its writer write it and its thread's post is held (kept for
   * later where the post isn't shown yet): shown, or held for review.
   */
  #take(m: Message): void {
    if (this.#byId.has(m.id) || this.#held.has(m.id) || m.at > Date.now() + AHEAD_MOST_MS) return;
    // Written while its writer was timed out: kept aside, looked at again when their timeouts change.
    if (this.#timedOutAt(m.from, m.at)) return this.#asideTimedOut(m);
    if (m.thread === null) {
      m.depth = 0;
      if (this.#mayPost(m.from)) this.#consider(m);
      return;
    }
    const parentId = m.parent ?? m.thread;
    const shown = this.#byId.get(parentId) ?? this.#gone.get(parentId);
    const parent = shown ?? this.#held.get(parentId)?.message;
    // Under a message of the same post, at most THREAD_DEPTH_MOST deep: a comment under its post, a reply under a
    // comment or reply of the post `th` names.
    if (parent && ((parent.thread ?? parent.id) !== m.thread || parent.depth >= THREAD_DEPTH_MOST)) return;
    if (shown) {
      m.depth = shown.depth + 1;
      if (!this.#roster.can(m.from, 'comment')) return;
      // Written while comments on its post were off: kept aside, and taken if they are turned on.
      const post = this.#byId.get(m.thread);
      if (post && !this.#openAt(post, m.at)) return this.#setAside(m);
      this.#consider(m);
      return;
    }
    // What it answers isn't here yet, or the automod holds it: it waits.
    this.#wait(parentId, m);
  }

  #wait(parentId: string, m: Message): void {
    const lot = this.#waiting.get(parentId);
    if (this.#waitingCount < WAITING_MOST && !lot?.some((w) => w.id === m.id)) {
      this.#waitingCount++;
      if (lot) lot.push(m);
      else this.#waiting.set(parentId, [m]);
    }
  }

  #say(what: Json, keep: boolean, to: string | null): void {
    this.#sayText(stringify(what), keep, to, MEMBER_KINDS.has(what.t as string));
  }

  /** Signs `fields` as a packet of `kind` and says it. Answers the packet's text, to hand on in a history. */
  #saySigned(kind: string, fields: Json, keep: boolean): string {
    const packet = signPacket(this.hub.keys, this.room, kind, fields);
    this.#sayText(packet, keep, null);
    return packet;
  }

  #sayText(text: string, keep: boolean, to: string | null, aboutMembers = false): void {
    const sealed = this.#members ? this.#sealFrame(utf8(text), aboutMembers) : seal(this.space.key, utf8(text));
    if (to && !keep) this.hub.sendRoomTo(this.room, to, sealed);
    else this.hub.sendRoom(this.room, sealed, keep);
  }

  #greet(to: string | null, ask: boolean): void {
    const hi: Json = { t: 'hi', n: this.#name, a: false };
    if (ask) hi.q = true;
    try {
      this.#say(hi, false, to);
    } catch {
      // closed: nothing to greet
    }
  }

  #askSync(): void {
    const since = this.#messages.at(-1)?.at ?? 0;
    try {
      this.#say({ t: 'sync?', since, v: this.#roster.version, e: this.#roster.epoch, av: 0, pv: 0, amv: this.#automod?.version ?? 0, ame: this.#automod?.epoch ?? 0 }, false, null);
    } catch {
      // closed
    }
  }

  /**
   * Writes `text` in the chat. Answers the message as sent. `options.thread` is what it answers: a post (a comment), a
   * comment or a reply (a reply under it), down to {@link THREAD_DEPTH_MOST}. `options.embeds` are cards under the
   * words ({@link EmbedInput}); with them `text` may be empty. A card a reader would leave off is refused, as is a
   * message too big for one of the hub's packets. `options.comments` false sends a post with comments off; a comment
   * under a post whose comments are off is refused.
   */
  async send(text: string, options: { replyTo?: string; thread?: string; embeds?: EmbedInput[]; comments?: boolean } = {}): Promise<Message> {
    const t = trim(text);
    const given = options.embeds ?? [];
    if (!t && !given.length) throw new Error('nothing to send');
    if (given.length > EMBEDS_MOST) throw new Error(`a message has ${EMBEDS_MOST} embeds at most`);
    given.forEach(checkEmbed);
    // As every reader will read them: trimmed and cut.
    const embeds = given.map((e) => embedOf(embedJson(e))).filter((e): e is Embed => e !== null);
    let thread: string | null = null;
    let deep = 0;
    if (options.thread != null) {
      const under = this.#byId.get(options.thread) ?? this.#held.get(options.thread)?.message ?? this.#gone.get(options.thread);
      if (under && under.depth >= THREAD_DEPTH_MOST) throw new Error(`too deep: replies nest ${THREAD_DEPTH_MOST} levels at most`);
      // Not here: a comment on it, as ever.
      thread = under?.thread ?? options.thread;
      deep = under ? under.depth + 1 : 1;
    }
    if (!this.#roster.can(this.#me, permToWrite(options.thread != null)))
      throw new Error(
        this.#roster.can(this.#me, 'comment')
          ? "not allowed: this space's roles let you comment, not post"
          : "not allowed: this space's roles don't let you write",
      );
    if (thread === null && !this.#mayPost(this.#me))
      throw new Error('not allowed: only hosts of the group post in this channel');
    if (thread !== null && !this.commentsOpen(thread)) throw new Error('not allowed: comments are turned off on this post');
    this.#mustNotBeTimedOut();
    const draft: Message = { id: '', from: this.#me, name: this.#name, text: first(t, WORDS_MOST), at: 0, edited: null, replyTo: null, thread: null, parent: null, depth: 0, embeds, raw: {}, signed: true, packet: null, editPacket: null };
    // What the automod would block isn't sent at all; what it would hold goes, and waits for a moderator.
    const verdict = this.#exempt(this.#me) ? null : automodCheck(automodText(draft), this.automod);
    if (verdict?.action === 'block') throw new Error(`blocked by the automod: ${verdict.reasons[0]!.category}`);
    const m: Message = {
      id: toHex(randomBytes(8)),
      from: this.#me,
      name: cut(this.#name, NAME_MOST),
      text: first(t, WORDS_MOST),
      // A comment is never stamped before a switch it has seen: readers judge it by the switches no later than its time,
      // and a switch may be stamped ahead of this clock (a post's time + 1, or a faster clock).
      at: Math.max(Date.now(), ...(thread === null ? [] : this.#switches.of(thread).map((s) => s.at))),
      edited: null,
      replyTo: options.replyTo ?? null,
      thread,
      parent: options.thread ?? null,
      depth: deep,
      embeds,
      ...(thread === null && options.comments === false ? { noComments: true } : {}),
      raw: {},
      signed: true,
      packet: null,
      editPacket: null,
    };
    const fields = messageJson(m);
    if (sizeOf(fields) > MESSAGE_MOST) throw new Error(`too big: a message is ${MESSAGE_MOST} bytes at most`);
    // With its signer's key, which nests nothing.
    if (depth(fields) > MESSAGE_DEPTH_MOST)
      throw new Error(`too deep: a message nests ${MESSAGE_DEPTH_MOST} objects and lists at most`);
    if (verdict?.action === 'hold') m.automod = verdict;
    m.packet = this.#saySigned('msg', fields, true);
    m.raw = { ...fields, k: this.hub.keys.publicHex };
    // Pushes: not of what the automod holds, which nobody sees yet.
    if (!m.automod) this.#hint(m);
    this.#take(m);
    return m;
  }

  // --- groups and channels (groups.ts) -----------------------------------------------------------------------------

  /** A group's channels, by place and then id: as its owner listed them. Empty in a space that lists none. */
  get channels(): Channel[] {
    return this.#group ? [] : (this.#groupList?.channels.map((c) => ({ ...c })) ?? []);
  }

  /** In a channel, its group's chat; null in any other. */
  get group(): SpaceChat | null {
    return this.#group;
  }

  /** In a channel, the channel as its group's list says it now (null where the list no longer names it); null in any other. */
  get channel(): Channel | null {
    const ch = this.space.channelOf;
    const list = this.#group ? this.#group.#groupList : null;
    const c = ch && list?.channels.find((x) => x.id === ch.id);
    return c ? { ...c } : null;
  }

  /** Whether `id` may post here: one who may chat, and in a channel for posts, one who hosts the group. */
  #mayPost(id: string): boolean {
    if (!this.#roster.can(id, 'chat')) return false;
    const c = this.channel;
    return !c || c.kind === 'chat' || isLeader(this.#roster, id);
  }

  /**
   * Sets the group's whole list of channels, signed: only its owner can. A channel's room is made from its id, so an id
   * names the same channel for good; its name, kind, place and the rest can change.
   */
  setChannels(channels: ChannelInput[]): Channel[] {
    if (this.#group) throw new Error('a channel has no channels: set them on its group');
    if (!this.#roster.isOwner(this.#me)) throw new Error("not allowed: only the owner sets a group's channels");
    checkChannels(channels);
    const v = (this.#groupList?.v ?? 0) + 1;
    const at = Math.max(Date.now(), (this.#groupList?.at ?? 0) + 1);
    const packet = this.#saySigned('group', { v, ch: channels.map(channelJson), at }, true);
    this.#takeGroupList({ v, at, channels: channelsOf(JSON.parse(packet).ch)!, packet });
    return this.channels;
  }

  /**
   * Opens channel `id` of this group, as this install (and under its name): it shares the group's roster and, in a
   * members-only group, its member list and keys. Closed with the group, or on its own.
   */
  async openChannel(id: string): Promise<SpaceChat> {
    if (this.#group) throw new Error('a channel has no channels: open them from its group');
    const c = this.#groupList?.channels.find((x) => x.id === id);
    if (!c) throw new Error(`no such channel: ${id}`);
    return SpaceChat.#start(new SpaceChat(this.hub, Space.channel(this.space, id, c.name), this.#name), {}, this);
  }

  /** A group's profile: what is shown of it to anyone. Null where its owner has set none. */
  get profile(): GroupProfile | null {
    const p = this.#profile?.profile;
    return p ? structuredClone(p) : null;
  }

  /**
   * The signed packet of the group's profile, to hand to anyone who isn't a member (a directory, a page to join from):
   * {@link openGroupProfile} checks it with the group's chat room and its owner's key.
   */
  get profilePacket(): string | null {
    return this.#profile?.packet ?? null;
  }

  /** Sets the group's profile, signed, in place of the last: only its owner can. Fields left out are none. */
  setProfile(p: GroupProfileInput): GroupProfile {
    if (this.#group) throw new Error("a channel's profile is its group's");
    if (!this.#roster.isOwner(this.#me)) throw new Error("not allowed: only the owner sets a group's profile");
    const v = (this.#profile?.v ?? 0) + 1;
    const at = Math.max(Date.now(), (this.#profile?.at ?? 0) + 1);
    const fields = { v, ...profileJson(p), at };
    const packet = this.#saySigned('gprof', fields, true);
    this.#takeProfile({ v, at, profile: profileOf(fields), packet });
    return this.profile!;
  }

  #takeGroupList(l: GroupList): void {
    if (!newerSigned(l, this.#groupList)) return;
    const was = new Map([...this.#channelChats].map((c) => [c, c.channel] as const));
    this.#groupList = l;
    this.#events.emit({ type: 'channels', channels: this.channels });
    // A channel whose comments were turned off or on: every post in it looked at again.
    for (const [c, before] of was) {
      const off = before?.noComments === true;
      if ((c.channel?.noComments === true) === off) continue;
      for (const post of c.#messages.filter((x) => x.thread === null)) {
        const open = commentsOpenAt(post, c.#switches.of(post.id), c.#roster, Number.MAX_SAFE_INTEGER, off);
        c.#lookAgainUnder(post.id, open);
      }
    }
  }

  #takeProfile(p: HeldProfile): void {
    if (!newerSigned(p, this.#profile)) return;
    this.#profile = p;
    this.#events.emit({ type: 'profile', profile: this.profile! });
  }

  // --- threads ------------------------------------------------------------------------------------------------------

  /**
   * The post `id` (or a comment or reply) and everything under it, oldest first at each level by when written and then
   * id, as in every library. A deleted message with replies under it is a node with no message; one with none is left
   * out. Null where `id` isn't here.
   */
  tree(id: string): ThreadNode | null {
    const under = new Map<string, { id: string; at: number; message: Message | null; depth: number }[]>();
    const put = (parent: string | null, n: { id: string; at: number; message: Message | null; depth: number }) => {
      if (parent === null) return;
      const lot = under.get(parent);
      if (lot) lot.push(n);
      else under.set(parent, [n]);
    };
    for (const m of this.#messages) put(m.parent, { id: m.id, at: m.at, message: m, depth: m.depth });
    for (const g of this.#gone.values()) put(g.parent, { id: g.id, at: g.at, message: null, depth: g.depth });
    const node = (n: { id: string; message: Message | null; depth: number }, seen: number): ThreadNode | null => {
      const lot = (under.get(n.id) ?? []).sort((a, b) => a.at - b.at || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
      // No deeper than a thread goes, whatever was kept.
      const children = seen >= THREAD_DEPTH_MOST ? [] : lot.map((c) => node(c, seen + 1)).filter((c): c is ThreadNode => c !== null);
      return n.message === null && !children.length ? null : { id: n.id, depth: n.depth, message: n.message, children };
    };
    const m = this.#byId.get(id);
    const g = this.#gone.get(id);
    if (m) return node({ id, message: m, depth: m.depth }, m.depth);
    return g ? node({ id, message: null, depth: g.depth }, g.depth) : null;
  }

  /** The messages shown right under `id` (a post, comment or reply), oldest first. */
  children(id: string): Message[] {
    return this.#messages.filter((m) => m.parent === id);
  }

  /** How many messages are shown right under `id`. Where `id` was deleted and this isn't 0, show a placeholder. */
  childCount(id: string): number {
    let n = 0;
    for (const m of this.#messages) if (m.parent === id) n++;
    return n;
  }

  /** How many messages are shown under `id`, at every depth. */
  replyCount(id: string): number {
    let n = 0;
    const count = (t: ThreadNode) => t.children.forEach((c) => (c.message && n++, count(c)));
    const t = this.tree(id);
    if (t) count(t);
    return n;
  }

  // --- reactions -----------------------------------------------------------------------------------------------------

  /** The reactions on message `id`: each emoji, most first, then the one first used first. */
  reactions(id: string): ReactionCount[] {
    const by = new Map<string, Reaction[]>();
    for (const k of this.#reactionsOf.get(id) ?? []) {
      const r = this.#reactions.get(k)!;
      if (!r.on || this.#roster.isBanned(r.by)) continue;
      const lot = by.get(r.emoji);
      if (lot) lot.push(r);
      else by.set(r.emoji, [r]);
    }
    const early = (a: Reaction, b: Reaction) => a.at - b.at || (a.by < b.by ? -1 : a.by > b.by ? 1 : 0);
    return [...by.entries()]
      .map(([emoji, lot]) => ({ emoji, lot: lot.sort(early) }))
      .sort((a, b) => b.lot.length - a.lot.length || a.lot[0]!.at - b.lot[0]!.at || byScalars(a.emoji, b.emoji))
      .map(({ emoji, lot }) => ({ emoji, count: lot.length, by: lot.map((r) => r.by), mine: lot.some((r) => r.by === this.#me) }));
  }

  /** Reacts to message `id` (a post, comment or reply) with `emoji`, signed; once a person an emoji. */
  react(id: string, emoji: string): void {
    this.#react(id, emoji, true);
  }

  /** Takes back this install's reaction with `emoji` on message `id`. */
  unreact(id: string, emoji: string): void {
    this.#react(id, emoji, false);
  }

  #react(id: string, emoji: string, on: boolean): void {
    if (!isEmoji(emoji)) throw new Error(`not a reaction: an emoji is 1 to ${EMOJI_MOST} characters, with no spaces`);
    if (!this.#byId.has(id) && !this.#held.has(id)) throw new Error('no such message');
    if (!this.#roster.can(this.#me, 'comment')) throw new Error("not allowed: this space's roles don't let you react");
    this.#mustNotBeTimedOut();
    const had = this.#reactions.get(reactionKey(id, this.#me, emoji));
    if ((had?.on ?? false) === on) return;
    if (on && this.#reactedWith(id, this.#me) >= REACTIONS_PER_PERSON)
      throw new Error(`too many: ${REACTIONS_PER_PERSON} reactions on a message at most`);
    // Later than the last, or no reader would take it.
    const at = Math.max(Date.now(), had ? had.at + 1 : 0);
    const packet = this.#saySigned('react', { id, e: emoji, on, at }, true);
    this.#takeReaction({ id, by: this.#me, emoji, on, at, packet });
  }

  /** How many emoji `by` has on message `id`. */
  #reactedWith(id: string, by: string): number {
    let n = 0;
    for (const k of this.#reactionsOf.get(id) ?? []) {
      const r = this.#reactions.get(k)!;
      if (r.by === by && r.on) n++;
    }
    return n;
  }

  /**
   * Keeps a signed reaction where it is the newest of its writer's with its emoji on its message (of two as new, the
   * packet that sorts last), and its writer may comment. It may come before its message, so it is kept for it.
   */
  #takeReaction(r: Reaction): void {
    if (!this.#roster.can(r.by, 'comment') || this.#timedOutAt(r.by, r.at)) return;
    const key = reactionKey(r.id, r.by, r.emoji);
    const had = this.#reactions.get(key);
    if (had && (had.at > r.at || (had.at === r.at && had.packet >= r.packet))) return;
    if (r.on && !had?.on && this.#reactedWith(r.id, r.by) >= REACTIONS_PER_PERSON) return;
    this.#reactions.delete(key);
    this.#reactions.set(key, r);
    const of = this.#reactionsOf.get(r.id) ?? new Set<string>();
    of.add(key);
    this.#reactionsOf.set(r.id, of);
    while (this.#reactions.size > REACTIONS_MOST) {
      const [k, old] = this.#reactions.entries().next().value!;
      this.#reactions.delete(k);
      const lot = this.#reactionsOf.get(old.id);
      lot?.delete(k);
      if (lot && !lot.size) this.#reactionsOf.delete(old.id);
    }
    if ((had?.on ?? false) !== r.on) this.#events.emit({ type: 'reaction', id: r.id, from: r.by, emoji: r.emoji, on: r.on });
  }

  // --- pinned messages and comments turned off (pins.ts) -------------------------------------------------------------

  /** The ids of the pinned messages, pinned message #1 first: the newest list from someone who may pin. */
  get pins(): string[] {
    return [...(this.#pinBook.current(this.#roster)?.ids ?? [])];
  }

  /** The pinned messages held here, in order: an id whose message isn't held (yet) is left out. */
  get pinned(): Message[] {
    return this.pins.map((id) => this.#byId.get(id)).filter((m): m is Message => m !== undefined);
  }

  /** Whether this install may pin: the owner, or someone who may manage messages. */
  get mayPin(): boolean {
    return mayPin(this.#roster, this.#me);
  }

  /** Pins message `id` as pinned message #1; the rest move down, the last going past {@link PINS_MOST}. */
  pin(id: string): void {
    if (!this.#byId.has(id)) throw new Error('no such message');
    this.setPins([id, ...this.pins.filter((x) => x !== id)].slice(0, PINS_MOST));
  }

  /** Unpins message `id`. */
  unpin(id: string): void {
    this.setPins(this.pins.filter((x) => x !== id));
  }

  /** Sets the whole list of pinned messages, #1 first, signed: {@link PINS_MOST} at most, each once. */
  setPins(ids: string[]): void {
    if (!this.mayPin) throw new Error('not allowed: only the owner and those who manage messages pin');
    const list = pinIdsOf(ids);
    if (!list) throw new Error(`not a pin list: ${PINS_MOST} message ids at most, each once`);
    // Later than the list that counts, or no reader would take it in its place.
    const held = this.#pinBook.current(this.#roster);
    const at = Math.max(Date.now(), held ? held.at + 1 : 0);
    const packet = this.#saySigned('pins', { ids: list, at }, true);
    this.#takePins({ by: this.#me, ids: list, at, packet });
  }

  #takePins(l: PinList): void {
    if (this.#pinBook.take(l, this.#roster)) this.#pinsMayHaveChanged();
  }

  #pinsMayHaveChanged(): void {
    const now = this.pins;
    if (now.length === this.#pinsSaid.length && now.every((id, i) => id === this.#pinsSaid[i])) return;
    this.#pinsSaid = now;
    this.#events.emit({ type: 'pins', ids: [...now] });
  }

  /** Whether comments on post `id` are on, by the newest switch that counts. True for a post not held. */
  commentsOpen(id: string): boolean {
    const post = this.#byId.get(id);
    return !post || this.#openAt(post, Number.MAX_SAFE_INTEGER);
  }

  /** Whether this install may turn comments on post `id` on or off: its writer, the owner, or a moderator above them. */
  mayTurnComments(id: string): boolean {
    const post = this.#byId.get(id);
    return post !== undefined && post.thread === null && mayTurnComments(this.#roster, this.#me, post.from);
  }

  /** Turns comments on post `id` on (`open`) or off, for everyone, signed. */
  setComments(id: string, open: boolean): void {
    const post = this.#byId.get(id);
    if (!post || post.thread !== null) throw new Error('no such post');
    if (!mayTurnComments(this.#roster, this.#me, post.from))
      throw new Error("not allowed: only its writer and those above them who manage messages turn a post's comments on or off");
    // Later than every switch on it, so this one is the newest.
    let at = Math.max(Date.now(), post.noComments ? post.at + 1 : 0);
    for (const s of this.#switches.of(id)) at = Math.max(at, s.at + 1);
    // And later than every comment shown under it: one as late would be judged by this switch, and turned away.
    for (const m of this.#messages) if (m.thread === id) at = Math.max(at, m.at + 1);
    const packet = this.#saySigned('cmts', { id, on: open, at }, true);
    this.#takeSwitch({ id, by: this.#me, on: open, at, packet });
  }

  #openAt(post: Message, at: number): boolean {
    return commentsOpenAt(post, this.#switches.of(post.id), this.#roster, at, this.channel?.noComments === true);
  }

  #takeSwitch(s: CommentSwitch): void {
    const was = this.commentsOpen(s.id);
    if (!this.#switches.take(s)) return;
    this.#lookAgainUnder(s.id, was);
  }

  /** Keeps aside a comment written while comments on its post were off. */
  #setAside(m: Message): void {
    this.#closed.delete(m.id);
    this.#closed.set(m.id, m);
    while (this.#closed.size > CLOSED_MOST) this.#closed.delete(this.#closed.keys().next().value!);
  }

  /**
   * Looks again at what is under post `id` after its switches or the roster changed: what is now closed is taken out of
   * sight (deepest and latest first, so no placeholder is left), and what is now open is taken again. Tells of a change
   * from `was`.
   */
  #lookAgainUnder(id: string, was: boolean): void {
    const post = this.#byId.get(id);
    if (!post) return;
    const under = [...this.#messages, ...[...this.#held.values()].map((h) => h.message)];
    const shut = under.filter((x) => x.thread === id && !this.#openAt(post, x.at)).sort((a, b) => b.depth - a.depth || order(b, a));
    for (const x of shut) {
      this.#drop(x.id);
      delete x.automod;
      this.#setAside(x);
    }
    const back = [...this.#closed.values()].filter((x) => x.thread === id && this.#openAt(post, x.at)).sort((a, b) => a.depth - b.depth || order(a, b));
    for (const x of back) {
      this.#closed.delete(x.id);
      this.#take(x);
    }
    const open = this.commentsOpen(id);
    if (open !== was) this.#events.emit({ type: 'comments', id, open });
  }

  /** Edits one of this install's own messages. */
  edit(id: string, text: string): void {
    const m = this.#byId.get(id);
    if (!m) throw new Error('no such message');
    if (m.from !== this.#me) throw new Error('not allowed: only its writer edits a message');
    if (!editable(m)) throw new Error("not allowed: only a message's words can be edited");
    this.#mustNotBeTimedOut();
    const x = cut(text, WORDS_MOST);
    // Changed into what the automod would block: not changed. Into what it would hold: changed, and held elsewhere.
    const verdict = this.#exempt(this.#me) ? null : automodCheck(automodText({ ...m, text: x }), this.automod);
    if (verdict?.action === 'block') throw new Error(`blocked by the automod: ${verdict.reasons[0]!.category}`);
    // Later than the last edit, or no reader would take it.
    const at = Math.max(Date.now(), m.edited === null ? 0 : m.edited + 1);
    m.editPacket = this.#saySigned('edit', { id, x, ed: at }, true);
    if (verdict?.action === 'hold') m.automod = verdict;
    else delete m.automod;
    m.text = x;
    m.edited = at;
  }

  /** Takes a message away: one's own, or anyone's below one with the right to manage messages. */
  delete(id: string): void {
    const m = this.#byId.get(id) ?? this.#held.get(id)?.message;
    if (m && !this.mayDelete(id)) throw new Error("not allowed: you can't delete that message");
    this.#saySigned('del', { id }, true);
    this.#drop(id);
  }

  /** Says this install is typing, or stopped. */
  typing(on: boolean): void {
    this.#say({ t: 'typing', on }, false, null);
  }

  /**
   * Signs and says a new roster, made by `change` from the one held. Only the owner and admins can; the owner's always
   * replaces whatever an admin signed before it (it starts a new epoch: {@link Roster.nextBy}).
   */
  updateRoster(change: (r: Roster) => void): Roster {
    // A channel's roster is its group's: changed there, and handed to every channel open from it.
    if (this.#group) return this.#group.updateRoster(change);
    if (!this.#roster.canManage(this.#me)) throw new Error('not allowed: only the owner and admins change the roles');
    const n = this.#roster.nextBy(this.#me);
    const { epoch, version } = n;
    change(n);
    n.epoch = epoch;
    n.version = version;
    const signed = n.signedBy(this.hub.keys);
    if (!signed.trustedIn(this.space.owner, this.space.rosterRoom) || !signed.replaces(this.#roster))
      throw new Error('not allowed: that roster would not be believed');
    this.#say({ t: 'roster', r: signed.toJson() }, true, null);
    this.#takeRoster(signed);
    return signed;
  }

  /**
   * Bans `id` for good and puts them out now. An admin is one no longer, also once the ban is lifted. Where this install
   * may change the roster the ban is written in it; where not (a moderator), it goes as a signed `ban` packet, which
   * every library takes as the roster's own. Answers whether they are off the member list now (null in a space that
   * has none): a ban takes them off it only where this install may change it, or a backend that may does
   * ({@link MembersAdmin}).
   */
  ban(id: string, options: { reason?: string } = {}): { removedFromList: boolean | null } {
    if (!this.mayBan(id)) throw new Error("not allowed: you can't ban them");
    if (this.#roster.canManage(this.#me))
      this.updateRoster((r) => {
        r.banned.add(id);
        r.dropAdmin(id);
      });
    else this.#sayBan(id, true, options.reason ?? null);
    this.#saySigned('kick', { to: id }, false);
    return { removedFromList: this.#offTheList(id) };
  }

  /** Takes `id` off the member list where this install may; answers whether they are off it now (null: no list). */
  #offTheList(id: string): boolean | null {
    const st = this.#members;
    if (!st) return null;
    if (!st.members?.has(id)) return st.members !== null;
    if (!st.mayManage(this.#me)) return false;
    this.removeMembers([id]);
    return true;
  }

  /**
   * Lets `id` back in, as an admin only where the owner lifts a ban that left them one. A ban in the roster is lifted by
   * those who may change it; a `ban` packet's, by anyone who may ban them.
   */
  unban(id: string): void {
    const root = this.#root;
    const byPacket = root.#bans.current(root.#roster, id) !== null;
    if (this.#roster.canManage(this.#me)) {
      this.updateRoster((r) => {
        r.banned.delete(id);
        if (!r.isOwner(this.#me)) r.dropAdmin(id);
      });
      if (byPacket) this.#sayBan(id, false, null);
      return;
    }
    if (this.#roster.banned.has(id) || !byPacket || !mayBanBy(this.#roster, this.#me, id))
      throw new Error("not allowed: you can't lift that ban");
    this.#sayBan(id, false, null);
  }

  /**
   * Mutes `id` in the space's calls, for everyone (`on` false lifts it). Written in the roster: the owner and admins.
   * It mutes calls only: {@link SpaceChat.timeout} stops someone writing.
   */
  mute(id: string, on = true): void {
    if (!this.#roster.can(this.#me, 'muteOthers') || !this.#roster.outranks(this.#me, id))
      throw new Error("not allowed: you can't mute them");
    this.updateRoster((r) => (on ? r.muted.add(id) : r.muted.delete(id)));
  }

  /**
   * Says the roster held again, kept, so the hub keeps it among the room's newest packets for whoever joins later. The
   * hub keeps only so many (300 by default); in a busy space a keeper says it again now and then. It is the same signed
   * roster, so nobody holding it changes anything. Does nothing where no one has signed one yet.
   */
  announceRoster(): void {
    if (this.#group) return this.#group.announceRoster();
    if (this.#roster.sig == null) return;
    this.#say({ t: 'roster', r: this.#roster.toJson() }, true, null);
  }

  /** Gives `id` a role (`moderator`, `member`, or one of the space's own). Admin is {@link SpaceChat.grantAdmin}. */
  setRole(id: string, role: string): void {
    if (!this.maySetRole(id, role)) throw new Error("not allowed: you can't give them that role");
    if (role === Role.ADMIN) return this.grantAdmin(id);
    this.updateRoster((r) => {
      r.assigned.set(id, role);
      r.adminGrants.delete(id);
    });
  }

  /** Names `id` an admin: only the owner can. */
  grantAdmin(id: string): void {
    if (!this.#roster.isOwner(this.hub.keys.id)) throw new Error('not allowed: only the owner names admins');
    this.updateRoster((r) => r.grantAdmin(this.hub.keys, id));
  }

  // --- moderation (moderation.ts) -------------------------------------------------------------------------------------

  /** The group this is a channel of, or this chat: where timeouts, bans and where reports go are said. */
  get #root(): SpaceChat {
    return this.#group ?? this;
  }

  /** The role `memberId` holds, by the roster held: for a badge. */
  roleOf(memberId: string): Role {
    return this.#roster.roleOf(memberId);
  }

  /** Whether this install may delete message `id`: its own, or the owner, or one who manages messages above its writer. */
  mayDelete(id: string): boolean {
    const m = this.#byId.get(id) ?? this.#held.get(id)?.message;
    return m !== undefined && mayDeleteBy(this.#roster, this.#me, m.from);
  }

  /** Whether this install may hide message `id` for review: as {@link SpaceChat.mayDelete}, never its own. */
  mayHide(id: string): boolean {
    const m = this.#byId.get(id) ?? this.#held.get(id)?.message;
    return m !== undefined && mayHideBy(this.#roster, this.#me, m.from);
  }

  /** Whether this install may time `memberId` out: the owner, or one above them who may mute others. */
  mayTimeout(memberId: string): boolean {
    return mayTimeoutBy(this.#roster, this.#me, memberId);
  }

  /**
   * Whether this install may put `memberId` out ({@link SpaceChat.kick}): one above them who may remove members, and in
   * a members-only space one who may change the member list too.
   */
  mayRemove(memberId: string): boolean {
    if (!mayRemoveBy(this.#roster, this.#me, memberId)) return false;
    return !this.#members || this.#members.mayManage(this.#me);
  }

  /** Whether this install may ban `memberId`: the owner, or one above them who may ban. */
  mayBan(memberId: string): boolean {
    return mayBanBy(this.#roster, this.#me, memberId) && (this.#roster.isOwner(this.#me) || !this.#roster.isBanned(this.#me));
  }

  /**
   * Whether this install may give `memberId` role `role` ({@link SpaceChat.setRole}): the owner, or an admin; admin only
   * the owner gives. Nobody changes the owner's.
   */
  maySetRole(memberId: string, role: string): boolean {
    return maySetRoleBy(this.#roster, this.#me, memberId, role);
  }

  /** The roles this install may give `memberId`, highest first. */
  assignableRoles(memberId: string): Role[] {
    const all = this.#roster.roles.length ? this.#roster.roles : Role.defaultsFor(this.space.kind);
    return all.filter((x) => this.maySetRole(memberId, x.id)).sort((a, b) => b.rank - a.rank).map((x) => x.clone());
  }

  /**
   * Puts `memberId` out now; they may be invited again, or ask again. In a space open to anyone with its link they are put
   * out of the room; in a members-only space they are taken off the member list too, so only the owner and the list's
   * admins may. Answers whether they are off the list (false in a space with none).
   */
  kick(memberId: string): { removedFromList: boolean } {
    if (!mayRemoveBy(this.#roster, this.#me, memberId)) throw new Error("not allowed: you can't remove them");
    if (this.#members && !this.#members.mayManage(this.#me))
      throw new Error('not allowed: only the owner and the list\'s admins remove members');
    const off = this.#offTheList(memberId);
    this.#saySigned('kick', { to: memberId }, false);
    return { removedFromList: off === true };
  }

  /** Everyone banned here: by the roster, and by `ban` packets that count. */
  get banned(): string[] {
    return [...new Set([...this.#roster.banned, ...this.#roster.alsoBanned])].sort();
  }

  /** Hides message `id` for review, for everyone but its writer, until it is shown again ({@link SpaceChat.unhide}). */
  hide(id: string): void {
    const m = this.#byId.get(id) ?? this.#held.get(id)?.message;
    if (!m) throw new Error('no such message');
    if (!mayHideBy(this.#roster, this.#me, m.from)) throw new Error("not allowed: you can't hide that message");
    this.#sayHide(m, true);
  }

  /** Shows message `id` again after {@link SpaceChat.hide}. The automod may still hold it. */
  unhide(id: string): void {
    const m = this.#byId.get(id) ?? this.#held.get(id)?.message;
    if (!m) throw new Error('no such message');
    if (!mayHideBy(this.#roster, this.#me, m.from)) throw new Error("not allowed: you can't hide that message");
    this.#sayHide(m, false);
  }

  #sayHide(m: Message, on: boolean): void {
    // Later than every switch on it, so this one is the newest.
    let at = Date.now();
    for (const s of this.#hides.of(m.id)) at = Math.max(at, s.at + 1);
    const packet = this.#saySigned('hide', { id: m.id, on, at }, true);
    this.#takeHide({ id: m.id, by: this.#me, on, at, packet });
  }

  /** The switch that hides `m` now, where one does. */
  #hiddenBy(m: Message): HideSwitch | null {
    const s = this.#hides.current(this.#roster, m.id, m.from);
    return s?.on ? s : null;
  }

  #takeHide(s: HideSwitch): void {
    if (this.#hides.take(s)) this.#lookAgainHidden(s.id);
  }

  /** Looks again at whether message `id` is hidden: taken out of sight (what is under it waiting for it), or shown again. */
  #lookAgainHidden(id: string): void {
    const shown = this.#byId.get(id);
    const held = this.#held.get(id);
    const m = shown ?? held?.message;
    if (!m) return;
    const h = this.#hiddenBy(m);
    if (m.from === this.#me) {
      // The writer's own: still shown to them, marked.
      const was = m.hidden !== undefined;
      if (h) m.hidden = { by: h.by, at: h.at };
      else delete m.hidden;
      if (was !== (h !== null)) this.#events.emit({ type: 'hidden', id, from: m.from, on: h !== null, by: h?.by ?? s0(this.#hides.of(id)) });
      return;
    }
    if (shown && h) {
      // Replies under it wait for it, as under a held message: deepest first, so no placeholder is left.
      const under = this.#messages.filter((x) => this.#hangsFrom(x, id)).sort((a, b) => b.depth - a.depth || order(b, a));
      for (const x of under) {
        this.#drop(x.id);
        this.#wait(x.parent ?? x.thread!, x);
      }
      this.#drop(id);
      this.#hold(m, HIDDEN_VERDICT);
      this.#events.emit({ type: 'hidden', id, from: m.from, on: true, by: h.by });
    } else if (held) {
      const was = held.verdict === HIDDEN_VERDICT;
      const v = this.#verdict(m);
      if (v === null) this.#release(id, h?.by ?? s0(this.#hides.of(id)));
      else held.verdict = m.automod = v;
      if (was !== (h !== null)) this.#events.emit({ type: 'hidden', id, from: m.from, on: h !== null, by: h?.by ?? s0(this.#hides.of(id)) });
    }
  }

  /** Whether `x` is under message `id` in its thread, at any depth. */
  #hangsFrom(x: Message, id: string): boolean {
    let p: string | null = x.parent ?? x.thread;
    for (let i = 0; p !== null && i <= THREAD_DEPTH_MOST; i++) {
      if (p === id) return true;
      const up: { parent: string | null; thread: string | null } | undefined = this.#byId.get(p) ?? this.#gone.get(p);
      p = up ? (up.parent ?? up.thread) : null;
    }
    return false;
  }

  /**
   * Times `memberId` out until `until` (milliseconds since 1970, or {@link TIMEOUT_FOREVER}): what they write, react or
   * edit from now until then isn't taken, everywhere in the group or in one `channel` of it. In a channel, said through
   * its group. Only the owner, and those above them who may mute others, can.
   */
  timeout(memberId: string, options: { until: number; channel?: string; reason?: string }): void {
    if (!this.mayTimeout(memberId)) throw new Error("not allowed: you can't time them out");
    this.#sayTimeout(memberId, options.until, options.channel ?? null, options.reason ?? null);
  }

  /** Ends `memberId`'s timeout, everywhere or in `channel`. What they wrote while it lasted stays out. */
  endTimeout(memberId: string, options: { channel?: string } = {}): void {
    if (!this.mayTimeout(memberId)) throw new Error("not allowed: you can't time them out");
    this.#sayTimeout(memberId, 0, options.channel ?? null, null);
  }

  /**
   * `memberId`'s timeout now, where they have one: until when, and who said it. In `channel` (in a channel chat, its
   * own by default), one of the whole group or of that channel.
   */
  timedOut(memberId: string, channel?: string): { until: number; by: string } | null {
    const ch = channel ?? this.space.channelOf?.id ?? null;
    const t = this.#root.#timeouts.at(this.#roster, memberId, ch, Date.now());
    return t ? { until: t.until, by: t.by } : null;
  }

  #sayTimeout(to: string, until: number, ch: string | null, reason: string | null): void {
    const root = this.#root;
    if (ch !== null && !root.#groupList?.channels.some((c) => c.id === ch)) throw new Error('no such channel');
    const newest = root.#timeouts.newest(to, ch);
    const at = Math.max(Date.now(), newest ? newest.at + 1 : 0);
    if (until !== 0 && (!Number.isSafeInteger(until) || until <= at)) throw new Error('not a timeout: it ends after it starts');
    const rs = reasonOf(reason);
    // `mb`, not `to`: a packet with a `to` is for that one reader alone.
    const fields: Json = { mb: to, u: until, at };
    if (ch !== null) fields.ch = ch;
    if (rs !== null) fields.rs = rs;
    const packet = root.#saySigned('tmo', fields, true);
    root.#takeTimeout({ to, ch, until, at, by: this.#me, reason: rs, packet });
  }

  /** The timeout that held `who` at time `at` here, where one did. */
  #timedOutAt(who: string, at: number): Timeout | null {
    return this.#root.#timeouts.at(this.#roster, who, this.space.channelOf?.id ?? null, at);
  }

  #mustNotBeTimedOut(): void {
    const t = this.#timedOutAt(this.#me, Date.now());
    if (!t) return;
    const until = t.until >= TIMEOUT_FOREVER || t.until > 8.64e15 ? 'it is lifted' : new Date(t.until).toISOString();
    throw new Error(`not allowed: you are timed out until ${until}`);
  }

  /** In the group: keeps timeout `t`, and looks again at what its member wrote, here and in every channel open. */
  #takeTimeout(t: Timeout): void {
    if (!this.#timeouts.take(t)) return;
    for (const c of [this, ...this.#channelChats]) {
      c.#lookAgainTimedOut(t.to);
      const ch = c.space.channelOf?.id ?? null;
      if (t.ch !== null && t.ch !== ch) continue;
      const now = this.#timeouts.at(c.#roster, t.to, ch, Date.now());
      c.#events.emit({ type: 'timeout', member: t.to, until: now?.until ?? null, channel: ch });
    }
  }

  #asideTimedOut(m: Message): void {
    this.#timedAside.delete(m.id);
    this.#timedAside.set(m.id, m);
    while (this.#timedAside.size > TIMED_OUT_ASIDE_MOST) this.#timedAside.delete(this.#timedAside.keys().next().value!);
  }

  /** Takes out of sight what `to` wrote while timed out, deepest and latest first, and takes again what no timeout holds now. */
  #lookAgainTimedOut(to: string): void {
    const all = [...this.#messages, ...[...this.#held.values()].map((h) => h.message)];
    const out = all.filter((x) => x.from === to && this.#timedOutAt(to, x.at)).sort((a, b) => b.depth - a.depth || order(b, a));
    for (const x of out) {
      this.#drop(x.id);
      delete x.automod;
      this.#asideTimedOut(x);
    }
    const back = [...this.#timedAside.values()].filter((x) => x.from === to && !this.#timedOutAt(to, x.at)).sort((a, b) => a.depth - b.depth || order(a, b));
    for (const x of back) {
      this.#timedAside.delete(x.id);
      this.#take(x);
    }
  }

  #sayBan(to: string, on: boolean, reason: string | null): void {
    const root = this.#root;
    const newest = root.#bans.newest(to);
    const at = Math.max(Date.now(), newest ? newest.at + 1 : 0);
    const rs = reasonOf(reason);
    const fields: Json = { mb: to, on, at };
    if (rs !== null) fields.rs = rs;
    const packet = root.#saySigned('ban', fields, true);
    root.#takeBan({ to, on, at, by: this.#me, reason: rs, packet });
  }

  /** In the group: keeps `ban` packet `b`, and bans by it whoever it bans now. */
  #takeBan(b: BanSwitch): void {
    if (this.#bans.take(b)) this.#applyBans();
  }

  /** In the group: who the `ban` packets ban by the roster held, here and in every channel open. */
  #applyBans(): void {
    const now = this.#bans.banned(this.#roster);
    const was = this.#roster.alsoBanned;
    for (const c of [this, ...this.#channelChats]) c.#roster.alsoBanned = new Set(now);
    for (const id of now) if (!was.has(id)) this.#events.emit({ type: 'banned', member: id, on: true });
    for (const id of was) if (!now.has(id)) this.#events.emit({ type: 'banned', member: id, on: false });
  }

  /**
   * The keys (66 hex) reports here go to: the newest list the owner or an admin said ({@link SpaceChat.setReportKeys}),
   * else the owner's key. Empty in a space with no owner.
   */
  get reportKeys(): string[] {
    const root = this.#root;
    const l = root.#reportKeysBook.current(root.#roster);
    return l ? [...l.keys] : this.space.owner ? [this.space.owner] : [];
  }

  /** Says, signed, where reports here go: {@link REPORT_KEYS_MOST} keys at most. Only the owner and admins can. */
  setReportKeys(keys: string[]): void {
    const root = this.#root;
    if (!maySetReportKeysBy(this.#roster, this.#me)) throw new Error('not allowed: only the owner and admins say where reports go');
    const list = reportKeysOf(keys);
    if (!list) throw new Error(`not a list of report keys: ${REPORT_KEYS_MOST} public keys at most, each once`);
    const held = root.#reportKeysBook.current(root.#roster);
    const at = Math.max(Date.now(), held ? held.at + 1 : 0);
    const packet = root.#saySigned('rkeys', { ks: list, at }, true);
    root.#reportKeysBook.take({ keys: list, at, by: this.#me, packet });
  }

  /**
   * Reports a message or a member to those reports here go to ({@link SpaceChat.reportKeys}), sealed to each, so nobody
   * else reads it. A message's report carries what it said, signed by its writer ({@link SpaceChat.reportEvidence}).
   * {@link REPORTS_PER_MINUTE} a minute at most.
   */
  async report(target: ReportTarget, options: { reason: ReportReason; note?: string }): Promise<void> {
    const keys = this.reportKeys.filter((k) => k !== this.hub.keys.publicHex);
    if (!keys.length) throw new Error('no one takes reports here');
    if (!(REPORT_REASONS as readonly string[]).includes(options.reason)) throw new Error(`not a reason: one of ${REPORT_REASONS.join(', ')}`);
    let ev: string | null = null;
    let tg: Json;
    if ('message' in target) {
      const m = this.#byId.get(target.message) ?? this.#held.get(target.message)?.message;
      if (!m) throw new Error('no such message');
      ev = evidenceOf(m);
      tg = { m: target.message };
    } else {
      if (!isId(target.member)) throw new Error('no such member');
      tg = { u: target.member };
    }
    const now = Date.now();
    this.#reportsSent = this.#reportsSent.filter((t) => now - t < 60_000);
    if (this.#reportsSent.length >= REPORTS_PER_MINUTE) throw new Error('too many reports');
    this.#reportsSent.push(now);
    const json: Json = { t: 'report', rm: this.room };
    if (this.space.channelOf) json.ch = this.space.channelOf.id;
    json.tg = tg;
    json.r = options.reason;
    const nt = reasonOf(options.note, NOTE_MOST);
    if (nt !== null) json.nt = nt;
    if (ev !== null) json.ev = ev;
    json.at = now;
    for (const k of keys) this.hub.sendTo(idOf(fromHex(k)), sealReport(this.hub.keys, k, json));
  }

  /** What message `id` said, signed by its writer: its packet and latest edit, as a report carries it. Null where unsigned or not held. */
  reportEvidence(id: string): string | null {
    const m = this.#byId.get(id) ?? this.#held.get(id)?.message;
    return m ? evidenceOf(m) : null;
  }

  /** Checks a report's evidence for room `room`: who wrote the message, its id and its words. Null where it doesn't check out. */
  static verifyEvidence(text: string, room: string): Evidence | null {
    return verifyEvidence(text, room);
  }

  /** The reports that reached this install about this room, newest first: one for each reporter and target. */
  get reports(): Report[] {
    return [...this.#reportsHeard.values()].sort((a, b) => b.at - a.at);
  }

  #takeReport(r: Report): void {
    const key = reportDedupeKey(r);
    if (this.#reportsHeard.has(key)) return;
    this.#reportsHeard.set(key, r);
    while (this.#reportsHeard.size > REPORTS_KEPT_MOST) this.#reportsHeard.delete(this.#reportsHeard.keys().next().value!);
    this.#events.emit({ type: 'report', report: r });
  }

  /** The report in a packet the hub handed `keys` from `from` (a `packet` {@link HubEvent}); null where it isn't one. */
  static readReport(keys: Keys, from: string, payload: Uint8Array): Report | null {
    return openReport(keys, from, payload);
  }

  /**
   * Calls `fn` with every report `hub` hands over from now on, whichever room it is about: for a backend that takes the
   * reports of many spaces. One for each reporter, room and target. Answers the function that stops it.
   */
  static onReport(hub: Hub, fn: (report: Report) => void): () => void {
    const seen = new Set<string>();
    return hub.on((e) => {
      if (e.type !== 'packet') return;
      const r = openReport(hub.keys, e.from, e.payload);
      if (!r) return;
      const key = reportDedupeKey(r);
      if (seen.has(key)) return;
      seen.add(key);
      if (seen.size > REPORTS_KEPT_MOST) seen.delete(seen.values().next().value!);
      fn(r);
    });
  }

  /**
   * `memberId`'s messages held here, newest first: `limit` at most (50), with what is held for review where
   * `includeHeld`, and in a group, across the group's room and its channels open here where `acrossChannels`. Only
   * what this device holds: the hub keeps a room's newest packets.
   */
  messagesBy(memberId: string, options: { limit?: number; includeHeld?: boolean; acrossChannels?: boolean } = {}): Message[] {
    const { limit = 50, includeHeld = false, acrossChannels = false } = options;
    const root = this.#root;
    const chats = acrossChannels ? [root, ...root.#channelChats] : [this];
    const out: Message[] = [];
    for (const c of chats) {
      for (const m of c.#messages) if (m.from === memberId) out.push(m);
      if (includeHeld) for (const h of c.#held.values()) if (h.message.from === memberId) out.push(h.message);
    }
    return out.sort((a, b) => order(b, a)).slice(0, Math.max(0, limit));
  }

  // --- members-only spaces (members.ts) ------------------------------------------------------------------------------

  /** Whether the hub said it lets only the list's members into this room (a relay that checks, `PROTOCOL.md`). */
  get relayChecksMembers(): boolean {
    return this.#relayChecks;
  }

  /** The member list believed, in a members-only space; null in any other, or before one has come. */
  get memberList(): MemberList | null {
    return this.#members?.list ?? null;
  }

  /** The members, where the whole list is here; null otherwise. The owner is a member whether listed or not. */
  get members(): Member[] | null {
    const ms = this.#members?.members;
    return ms ? [...ms.values()] : null;
  }

  /**
   * What this install holds of a members-only space, to keep between runs and pass back to {@link SpaceChat.open} as
   * `members`. **It holds the space's keys: keep it as safe as the install's own key.** Null in any other space.
   */
  get membersState(): MembersState | null {
    return this.#members;
  }

  /** Lets in those whose public keys (66 hex) these are, as one signed update, and sends each an invite. */
  addMembers(keys: string[]): MemberList {
    return this.#updateMembers({ add: keys }).list;
  }

  /** Lets in the one whose public key (66 hex) this is, and sends them an invite. */
  addMember(key: string): MemberList {
    return this.addMembers([key]);
  }

  /** Puts these (ids) out, as one signed update, and starts a new epoch whose key only those left are given. */
  removeMembers(ids: string[]): MemberList {
    return this.#updateMembers({ remove: ids }).list;
  }

  /** Puts `id` out of a members-only space for good: they read nothing said from now on. */
  removeMember(id: string): MemberList {
    return this.removeMembers([id]);
  }

  /** Sets which old epochs whoever joins from now on is given: `'all'`, `'fromJoin'` or `{ lastDays: n }`. */
  setHistoryPolicy(policy: HistoryPolicy | 'all' | 'fromJoin' | { lastDays: number }): MemberList {
    return this.#updateMembers({ policy: historyPolicy(policy) }).list;
  }

  /** Starts a new epoch, its key given to every member (for `lastDays`, done on a schedule: {@link MembersAdmin.tick}). */
  rotateKeys(): MemberList {
    return this.#updateMembers({ rotate: true }).list;
  }

  #mustBeMembersOnly(): MembersState {
    if (!this.#members) throw new Error('not a members-only space');
    return this.#members;
  }

  /** Signs and says the next list, its pages and boxes, tells the hub, and sends newcomers their invites. */
  #updateMembers(change: { add?: string[]; remove?: string[]; policy?: HistoryPolicy; rotate?: boolean }): MembersUpdate {
    if (this.#group) return this.#group.#updateMembers(change);
    const st = this.#mustBeMembersOnly();
    const r = this.#roster;
    // The owner names the list's admins: the roster's, who are members.
    const admins = r.isOwner(this.#me) && r.room !== null ? new Map([...r.adminGrants].filter(([id]) => r.canManage(id))) : undefined;
    const u = planUpdate(st, this.hub.keys, { ...change, admins }, Date.now());
    if (u.newKey) st.keys.set(u.newKey.e, u.newKey.k);
    st.setOwn(u.list, u.members);
    this.#sayList(u.list, u.pages, null);
    this.#sayBoxes(u.issuer, u.boxes, null);
    for (const m of u.added) this.#invite(m, u);
    if (u.newKey) {
      this.#followPushKey();
      for (const c of this.#channelChats) c.#followPushKey();
    }
    this.#events.emit({ type: 'members', list: u.list });
    return u;
  }

  /** Says the list (kept, so whoever joins later has it) and its pages, and gives both to a hub that checks. */
  #sayList(list: MemberList, pages: Json[], to: string | null): void {
    const l = JSON.parse(stringify(list.toJson()));
    this.#say(to ? { t: 'members', to, l } : { t: 'members', l }, to === null, to);
    for (const p of pages) this.#say({ t: 'mpage', ...(to ? { to } : {}), ...p }, false, to);
    if (to === null && this.#relayChecks) {
      this.hub.sendJson({ members: this.room, l });
      for (const p of pages) this.hub.sendJson({ members: this.room, p });
    }
  }

  /** Says boxes, a lot at a time: kept where there are few, so a member who was away has them. */
  #sayBoxes(issuer: string, boxes: [string, number, string][], to: string | null): void {
    const lots = Math.ceil(boxes.length / BOXES_AT_ONCE);
    for (let i = 0; i < lots; i++) {
      const x = boxes.slice(i * BOXES_AT_ONCE, (i + 1) * BOXES_AT_ONCE);
      this.#say(to ? { t: 'mkeys', to, k: issuer, x } : { t: 'mkeys', k: issuer, x }, to === null && lots <= 2, to);
    }
  }

  /** An invite to `m`'s name on the hub: the space, the list, and their newest boxes; the rest they ask for. */
  #invite(m: Member, u: MembersUpdate): void {
    const x = u.boxes.filter(([id]) => id === m.id).sort((a, b) => b[1] - a[1]).slice(0, INVITE_BOXES_MOST).map(([, e, b]) => [e, b]);
    const json = { t: 'invite', sp: this.space.toInviteJson(), l: JSON.parse(stringify(u.list.toJson())), x };
    this.hub.sendTo(m.id, sealInvite(this.hub.keys, m.key, json));
  }

  /**
   * The invite in a packet the hub handed `keys` from `from` (a `packet` {@link HubEvent}); null where it isn't one, or
   * doesn't check out: its list signed for its space, by whoever sealed it, who may sign the list.
   */
  static readInvite(keys: Keys, from: string, payload: Uint8Array): Invite | null {
    const o = openInvite(keys, from, payload);
    if (!o || o.json.t !== 'invite') return null;
    const space = Space.fromInviteJson(o.json.sp);
    const list = MemberList.fromJson(o.json.l);
    if (!space?.membersOnly || !list) return null;
    const st = new MembersState(space.owner, space.chatRoom);
    if (!st.takeList(list) || !list.mayManage(from, space.owner)) return null;
    for (const x of Array.isArray(o.json.x) ? o.json.x : []) {
      if (!Array.isArray(x)) continue;
      const e = intIn(x[0], 1, VERSION_MOST);
      const k = e === null || typeof x[1] !== 'string' ? null : openBox(keys, o.by, space.chatRoom, e, x[1]);
      if (k) st.keys.set(e!, k);
    }
    return { space, from, fromKey: o.by, members: st };
  }

  /** Calls `fn` with every invite `hub` hands over from now on. Answers the function that stops it. */
  static onInvite(hub: Hub, fn: (invite: Invite) => void): () => void {
    return hub.on((e) => {
      if (e.type !== 'packet') return;
      const i = SpaceChat.readInvite(hub.keys, e.from, e.payload);
      if (i) fn(i);
    });
  }

  /** `clear` sealed for a members-only room: about the list under the seed's key, anything else under the newest epoch held. */
  #sealFrame(clear: Uint8Array, aboutMembers: boolean): Uint8Array {
    if (aboutMembers) return sealFrame(0, this.space.key, clear);
    const st = this.#members!;
    const e = st.newestKey;
    if (e === 0) throw new Error("not allowed: this install holds no key of this members-only space yet");
    // A list naming a newer epoch has come, its key not yet: what is said now would be read by whoever it removed.
    if (st.list && e < st.list.epoch) throw new Error("not allowed: this install holds no key of the space's newest epoch yet");
    return sealFrame(e, this.#epochKey(e)!.key, clear);
  }

  /** Epoch `e`'s key here: the list's, or in a channel, made from its group's for this channel. */
  #epochKey(e: number): { key: Uint8Array; at: number } | null {
    const k = this.#members?.keys.get(e);
    if (!k) return null;
    const ch = this.space.channelOf;
    return ch ? { key: channelEpochKey(k.key, ch.id), at: k.at } : k;
  }

  /** Keeps a packet under an epoch whose key hasn't come, and asks for keys. */
  #stall(from: string, payload: Uint8Array, epoch: number): void {
    if (epoch > VERSION_MOST) return;
    this.#stalled.push({ from, payload });
    if (this.#stalled.length > STALLED_MOST) this.#stalled.shift();
    this.#askKeys(false);
  }

  /** Asks for what is missing: the whole list, and the keys of epochs not held. */
  #askMembers(): void {
    const st = this.#members!;
    if (!st.members) this.#askList(false);
    if (!st.list || st.newestKey < st.list.epoch) this.#askKeys(false);
  }

  #askKeys(now: boolean): void {
    if (this.#group) return this.#group.#askKeys(now);
    const t = performance.now();
    if (!now && t - this.#askedAt.keys < ASK_AGAIN_MS) return;
    this.#askedAt.keys = t;
    try {
      this.#say({ t: 'mkeys?', h: [...this.#members!.keys.keys()].sort((a, b) => a - b) }, false, null);
    } catch {
      // closed
    }
  }

  #askList(now: boolean): void {
    const t = performance.now();
    if (!now && t - this.#askedAt.list < ASK_AGAIN_MS) return;
    this.#askedAt.list = t;
    try {
      this.#say({ t: 'members?' }, false, null);
    } catch {
      // closed
    }
  }

  #removedFromList(): void {
    // Put out: no more pushes of the space to this device.
    if (this.hub.info?.push) {
      try {
        this.hub.sendJson(unregFrame(this.pushKeys.scope));
      } catch {
        // closed
      }
    }
    for (const c of [...this.#channelChats]) c.#removedFromList();
    this.#events.emit({ type: 'removed', banned: this.#roster.isBanned(this.#me) });
    this.close();
  }

  /** Whether the list held says this install is out: named in its `out`, or not among its members. */
  #outOfList(): boolean {
    const st = this.#members!;
    if (!st.list || st.admits(this.#me) === true) return false;
    return st.list.out.includes(this.#me) || st.admits(this.#me) === false;
  }

  /** Reads what is said about the list (under the seed's key). */
  #readMembers(m: Json, from: string): void {
    const st = this.#members!;
    switch (m.t) {
      case 'members': {
        const l = MemberList.fromJson(m.l);
        if (!l || !st.takeList(l)) break;
        this.#events.emit({ type: 'members', list: l });
        if (this.#outOfList()) return this.#removedFromList();
        this.#askMembers();
        break;
      }
      case 'mpage':
        if (st.takePage(m) && this.#outOfList()) this.#removedFromList();
        break;
      case 'mkeys': {
        if (!isHex(m.k, 66) || !Array.isArray(m.x)) break;
        const issuer = m.k;
        if (!st.mayManage(idOf(fromHex(issuer)))) break;
        const first = st.newestKey === 0;
        let took = false;
        for (const x of m.x.slice(0, BOXES_AT_ONCE)) {
          if (!Array.isArray(x) || x[0] !== this.#me) continue;
          const e = intIn(x[1], 1, VERSION_MOST);
          if (e === null || st.keys.has(e) || typeof x[2] !== 'string') continue;
          const k = openBox(this.hub.keys, issuer, this.room, e, x[2]);
          if (k) {
            st.keys.set(e, k);
            took = true;
          }
        }
        if (took) this.#tookKeys(first);
        break;
      }
      case 'mkeys?': {
        const owner = this.#roster.isOwner(from) ? { key: this.space.owner, id: from, joinEpoch: 1, joinedAt: 0 } : undefined;
        const who = owner ?? st.members?.get(from);
        if (!who || !st.mayManage(this.#me) || !this.#mayAnswer(from, this.#answeredMembers)) break;
        const have = new Set(Array.isArray(m.h) ? m.h.filter((e): e is number => intIn(e, 1, VERSION_MOST) !== null) : []);
        this.#sayBoxes(this.hub.keys.publicHex, boxesOwed(st, this.hub.keys, who, have), from);
        break;
      }
      case 'members?':
        if (st.list && st.members && st.mayManage(this.#me) && st.admits(from) && this.#mayAnswer(from, this.#answeredMembers))
          this.#sayList(st.list, st.list.pages(st.members.values()), from);
        break;
    }
  }

  /** New keys: what waited for them is read now, and where these are the first, hello and catching up are said. */
  #tookKeys(first: boolean): void {
    this.#followPushKey();
    const lot = this.#stalled;
    this.#stalled = [];
    for (const p of lot) this.#heard(p.from, p.payload);
    for (const c of this.#channelChats) c.#tookKeys(first);
    if (!first) return;
    this.#greet(null, true);
    this.#askSync();
  }

  /** @deprecated {@link SpaceChat.kick}, which in a members-only space takes them off the list too. Puts `id` out now; they can come back. */
  remove(id: string): void {
    if (!mayRemoveBy(this.#roster, this.#me, id))
      throw new Error("not allowed: you can't remove them");
    this.#saySigned('kick', { to: id }, false);
  }

  /** Leaves the chat's room. */
  close(): void {
    for (const c of [...this.#channelChats]) c.close();
    if (this.#group) this.#group.#channelChats.delete(this);
    this.#off();
    if (!this.hub.closed) this.hub.leave(this.room);
  }

  #drop(id: string): void {
    const h = this.#held.get(id);
    if (h) {
      this.#held.delete(id);
      this.#events.emit({ type: 'deleted', id, from: h.message.from });
      return;
    }
    const m = this.#byId.get(id);
    if (!m) return;
    this.#byId.delete(id);
    const i = this.#messages.indexOf(m);
    if (i >= 0) this.#messages.splice(i, 1);
    // Replies under it stay, under a placeholder.
    if (this.#messages.some((x) => x.parent === id) || [...this.#held.values()].some((h) => h.message.parent === id)) {
      this.#gone.set(id, { id, thread: m.thread, parent: m.parent, depth: m.depth, at: m.at });
      while (this.#gone.size > GONE_MOST) this.#gone.delete(this.#gone.keys().next().value!);
    }
    this.#events.emit({ type: 'deleted', id, from: m.from });
  }

  #takeRoster(r: Roster): void {
    // Who may turn comments off may have changed: as they stood before it, to tell of a change.
    const switched = this.#switches.posts().map((id) => [id, this.commentsOpen(id)] as const);
    // Who `ban` packets ban, as held, until #applyBans looks again by this roster: no gap, and no event told twice.
    r.alsoBanned = new Set(this.#roster.alsoBanned);
    this.#roster = r;
    if (!this.#group) this.#applyBans();
    this.#events.emit({ type: 'roster', roster: r.clone() });
    // Deletions heard before it from who it lets delete, before anything held is let through.
    this.#refused.judge((by, id, signed) => {
      const m = this.#byId.get(id) ?? this.#held.get(id)?.message;
      if (m && !(above(r, by, m.from) && mayDelete(r, by, signed, m))) return false;
      if (m) this.#drop(id);
      return true;
    });
    // Rules whose signer this roster no longer lets set them are let go, as a newcomer wouldn't take them.
    const gone = this.#automod !== null && !r.canManage(this.#automod.by);
    if (gone) {
      this.#automodGone = this.#automod;
      this.#automod = null;
    }
    // Rules from an admin this roster makes one, heard before it; or makes one again.
    let best: SpaceAutomod | null = null;
    for (const w of [...this.#waitingAutomod.values(), this.#automodGone]) {
      if (w && w.trustedFor(this.room, r) && w.newerThan(best)) best = w;
    }
    if (best && best.newerThan(this.#automod)) this.#takeAutomod(best);
    else {
      if (gone) this.#events.emit({ type: 'automod', rules: this.automod });
      if (this.#held.size) this.#lookAgain(r.by ?? '');
    }
    // Who may pin, and who may turn comments off, as this roster says.
    this.#pinsMayHaveChanged();
    for (const [id, was] of switched) this.#lookAgainUnder(id, was);
    // Who is banned by a `ban` packet, who may hide and who may time out, as this roster says.
    for (const id of this.#hides.ids()) this.#lookAgainHidden(id);
    for (const to of this.#root.#timeouts.members()) this.#lookAgainTimedOut(to);
    // A group hands its roster to its channels.
    for (const c of this.#channelChats) if (r.replaces(c.#roster)) c.#takeRoster(r.clone());
  }

  /** Whether this install answers `asker`'s catching up: the lowest name of those here besides them. */
  #answers(asker: string): boolean {
    let lowest: string | null = null;
    for (const id of this.#present.keys()) if (id !== asker && (lowest === null || id < lowest)) lowest = id;
    return lowest === null || this.#me <= lowest;
  }

  /**
   * From when `asker` is handed what was said: in a members-only space, the start of the first epoch the history policy
   * owes them of those held here (a history goes under the newest epoch's key, so it must not reach back further); never
   * where they aren't a member or the list isn't all here. 0 in any other space.
   */
  #historyFrom(asker: string): number {
    const st = this.#members;
    if (!st) return 0;
    const isOwner = this.#roster.isOwner(asker);
    const who = isOwner ? { joinEpoch: 1, joinedAt: 0 } : st.members?.get(asker);
    if (!who || !st.list) return Infinity;
    const owed = owedEpochs(st.list.policy, who, st.epochs(), isOwner || st.list.mayManage(asker, st.owner));
    return owed.length ? st.keys.get(owed[0]!)!.at : Infinity;
  }

  /** Whether `asker`'s catching up may be answered now: {@link ANSWERS_MOST} times in {@link ANSWERS_IN}. */
  #mayAnswer(asker: string, answered = this.#answered): boolean {
    const now = performance.now();
    const lately = (t: number) => now - t < ANSWERS_IN;
    if (!answered.has(asker) && answered.size >= PRESENT_MOST) {
      for (const [id, times] of answered) if (!times.some(lately)) answered.delete(id);
      if (answered.size >= PRESENT_MOST) return false;
    }
    const times = (answered.get(asker) ?? []).filter(lately);
    const may = times.length < ANSWERS_MOST;
    if (may) times.push(now);
    answered.set(asker, times);
    return may;
  }

  #heard(from: string, payload: Uint8Array): void {
    let epoch = -1;
    let sealed: Uint8Array | null;
    if (this.#members) {
      epoch = frameEpoch(payload) ?? -1;
      // In a channel, nothing is read under epoch 0: what is about the list is said in the group's room.
      if (epoch === 0 && this.#group) return;
      const key = epoch === 0 ? this.space.key : this.#epochKey(epoch)?.key;
      if (epoch > 0 && !key) return this.#stall(from, payload, epoch);
      sealed = key ? openFrame(key, payload) : null;
    } else sealed = openSealed(this.space.key, payload);
    if (!sealed) return;
    let clear: string;
    try {
      // As it is or not at all: a signature is over these very bytes.
      clear = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(sealed);
    } catch {
      return;
    }
    const m = objectOf(clear);
    if (!m) return;
    if (typeof m.to === 'string' && m.to !== this.#me) return;
    if (this.#roster.isBanned(from)) return;
    if (this.#members) {
      // Under the seed's key, only what is about the list; under an epoch's, nothing about it, and nothing from anyone off it.
      const about = MEMBER_KINDS.has(m.t as string);
      if (epoch === 0) return about ? this.#readMembers(m, from) : undefined;
      if (about || this.#members.admits(from) === false) return;
    }
    this.#read(m, clear, from);
  }

  /**
   * Reads one packet (`said`, whose text is `clear`) that `from` sent: where it is signed, its writer is who signed it
   * and its fields are the signed ones; where not, its writer is `from` (or, in a history, who it names).
   */
  #read(said: Json, clear: string, from: string): void {
    const kind = typeof said.t === 'string' ? said.t : '';
    const signed = 'sg' in said;
    const opened = signed ? openSigned(clear, kind, this.room) : { fields: said, writer: from };
    if (!opened) return;
    const { fields: m, writer } = opened;
    const me = this.#me;
    const roster = this.#roster;
    // Banned, whoever hands on what they signed.
    if (signed && roster.isBanned(writer)) return;
    switch (kind) {
      case 'typing':
        if (writer !== me) this.#events.emit({ type: 'typing', id: writer, on: m.on === true });
        break;
      case 'hi': {
        if (writer === me) break;
        if (this.#present.size >= PRESENT_MOST && !this.#present.has(writer)) break;
        const p: Person = {
          id: writer,
          name: this.#shownName(writer, typeof m.n === 'string' ? cut(m.n, NAME_MOST) : ''),
          username: typeof m.u === 'string' ? cut(m.u, NAME_MOST) : null,
        };
        this.#present.set(writer, p);
        this.#events.emit({ type: 'hello', person: p });
        if (m.q === true) this.#greet(writer, false);
        break;
      }
      case 'msg': {
        const msg = messageOf(m, writer);
        if (msg) this.#take({ ...msg, signed, packet: signed ? clear : null });
        break;
      }
      case 'hist': {
        for (const j of Array.isArray(m.m) ? m.m : []) {
          if (!isObject(j)) continue;
          if (typeof j.p === 'string') {
            // Signed: read as it would be said live, by its own signature.
            const inner = objectOf(j.p);
            if (inner && 'sg' in inner && (inner.t === 'msg' || inner.t === 'edit')) this.#read(inner, j.p, from);
            continue;
          }
          // Unsigned: only the answerer's own, as if they said it now. Whoever else it names (the owner) would be theirs
          // to make up, an admin's too.
          if (j.f !== from) continue;
          const msg = messageOf(j, from);
          if (msg) this.#take(msg);
        }
        break;
      }
      case 'edit': {
        const { id, x } = m;
        const at = timeOf(m.ed);
        if (typeof id !== 'string' || typeof x !== 'string' || at === null || at > Date.now() + AHEAD_MOST_MS) break;
        const held = this.#held.get(id);
        const msg = held?.message ?? this.#byId.get(id);
        // Only a later edit by its writer, of words, and only a signed one of a signed message.
        if (!msg || msg.from !== writer || !editable(msg) || (msg.signed && !signed) || at <= (msg.edited ?? 0)) break;
        if (this.#timedOutAt(writer, at)) break;
        msg.text = cut(x, WORDS_MOST);
        msg.edited = at;
        msg.editPacket = signed ? clear : null;
        const v = this.#verdict(msg);
        if (held) {
          // Held, and changed: let through where it is fine now.
          if (v === null) this.#release(id, writer);
          else held.verdict = msg.automod = v;
        } else if (v) {
          // Changed into what the automod holds: taken out of sight until a moderator lets it through.
          this.#drop(id);
          this.#hold(msg, v);
        } else {
          this.#events.emit({ type: 'edited', id, from: msg.from, text: msg.text });
        }
        break;
      }
      case 'del': {
        const msg = typeof m.id === 'string' ? (this.#byId.get(m.id) ?? this.#held.get(m.id)?.message) : undefined;
        if (!msg) break;
        if (mayDelete(roster, writer, signed, msg)) this.#drop(msg.id);
        // Perhaps a moderator's, heard before the roster that says so.
        else if (writer !== msg.from && !above(roster, writer, msg.from)) this.#refused.add(from, writer, msg.id, signed);
        break;
      }
      case 'roster': {
        const r = Roster.fromJson(m.r);
        // In a channel, the group's: the group takes it and hands it to its channels.
        const to = this.#group ?? this;
        if (r && r.replaces(to.#roster) && r.trustedIn(this.space.owner, this.space.rosterRoom)) to.#takeRoster(r);
        break;
      }
      case 'kick':
        // Only from whoever signed it, as the hub says: nobody hands a kick on, so one that comes from anyone else is an
        // old one said again.
        if (m.to === me && writer === from && roster.can(writer, 'removeMembers') && roster.outranks(writer, me)) {
          // Put out: no more pushes of the space to this device.
          if (this.hub.info?.push) {
            try {
              this.hub.sendJson(unregFrame(this.pushKeys.scope));
            } catch {
              // closed
            }
          }
          this.#events.emit({ type: 'removed', banned: roster.isBanned(me) });
          this.close();
        }
        break;
      case 'sync?':
        if (writer !== me && this.#mayAnswer(writer)) this.#answerSync(writer, m, roster);
        break;
      case 'automod': {
        const a = SpaceAutomod.fromJson(m.a);
        // Two admins writing the same version at once: the one whose signature sorts last, on every device alike.
        if (!a || !a.newerThan(this.#automod) || !a.signedIn(this.room, roster)) break;
        if (roster.canManage(a.by)) this.#takeAutomod(a);
        else {
          // One for each signer, their newest, a few signers: nobody's own rules keep an admin's out.
          if (!a.newerThan(this.#waitingAutomod.get(a.by) ?? null)) break;
          this.#waitingAutomod.delete(a.by);
          this.#waitingAutomod.set(a.by, a);
          while (this.#waitingAutomod.size > SIGNERS_MOST) this.#waitingAutomod.delete(this.#waitingAutomod.keys().next().value!);
        }
        break;
      }
      case 'amok': {
        const a = AutomodApproval.fromJson(m.a);
        if (a && a.by === writer && a.signedIn(this.room)) this.#takeApproval(a);
        break;
      }
      case 'react': {
        // Signed only: who reacted is never the relay's word.
        const at = timeOf(m.at);
        if (!signed || typeof m.id !== 'string' || !m.id || first(m.id, 64) !== m.id || !isEmoji(m.e) || typeof m.on !== 'boolean') break;
        if (at === null || at > Date.now() + AHEAD_MOST_MS) break;
        this.#takeReaction({ id: m.id, by: writer, emoji: m.e, on: m.on, at, packet: clear });
        break;
      }
      case 'pins': {
        // Signed only, as reactions: who pinned is never the relay's word.
        const ids = pinIdsOf(m.ids);
        const at = timeOf(m.at);
        if (!signed || ids === null || at === null || at > Date.now() + AHEAD_MOST_MS) break;
        this.#takePins({ by: writer, ids, at, packet: clear });
        break;
      }
      case 'cmts': {
        const at = timeOf(m.at);
        if (!signed || !isMessageId(m.id) || typeof m.on !== 'boolean' || at === null || at > Date.now() + AHEAD_MOST_MS) break;
        this.#takeSwitch({ id: m.id, by: writer, on: m.on, at, packet: clear });
        break;
      }
      case 'hide': {
        // Signed only, as pins: who hid a message is never the relay's word.
        const at = timeOf(m.at);
        if (!signed || !isMessageId(m.id) || typeof m.on !== 'boolean' || at === null || at > Date.now() + AHEAD_MOST_MS) break;
        this.#takeHide({ id: m.id, by: writer, on: m.on, at, packet: clear });
        break;
      }
      case 'tmo': {
        const at = timeOf(m.at);
        const until = timeOf(m.u);
        if (!signed || !isId(m.mb) || until === null || at === null || at > Date.now() + AHEAD_MOST_MS) break;
        if (m.ch !== undefined && !isChannelId(m.ch)) break;
        if (until !== 0 && until <= at) break;
        // Said in the group's room, for every channel: one heard in a channel is the group's.
        this.#root.#takeTimeout({ to: m.mb, ch: (m.ch as string | undefined) ?? null, until, at, by: writer, reason: reasonOf(m.rs), packet: clear });
        break;
      }
      case 'ban': {
        const at = timeOf(m.at);
        if (!signed || !isId(m.mb) || typeof m.on !== 'boolean' || at === null || at > Date.now() + AHEAD_MOST_MS) break;
        this.#root.#takeBan({ to: m.mb, on: m.on, at, by: writer, reason: reasonOf(m.rs), packet: clear });
        break;
      }
      case 'rkeys': {
        const at = timeOf(m.at);
        const keys = reportKeysOf(m.ks);
        if (!signed || keys === null || at === null || at > Date.now() + AHEAD_MOST_MS) break;
        this.#root.#reportKeysBook.take({ keys, at, by: writer, packet: clear });
        break;
      }
      case 'group': {
        // A group's channels: the owner's, signed, in the group's own room.
        const va = versionOf(m);
        const channels = channelsOf(m.ch);
        if (!signed || this.#group || !roster.isOwner(writer) || !va || !channels || va.at > Date.now() + AHEAD_MOST_MS) break;
        this.#takeGroupList({ ...va, channels, packet: clear });
        break;
      }
      case 'gprof': {
        const va = versionOf(m);
        if (!signed || this.#group || !roster.isOwner(writer) || !va || va.at > Date.now() + AHEAD_MOST_MS) break;
        this.#takeProfile({ ...va, profile: profileOf(m), packet: clear });
        break;
      }
      case 'marks':
        // Pin lists, comment switches, and a group's channels and profile handed on with a history: each read by its own
        // signature, whoever passes it.
        for (const p of Array.isArray(m.p) ? m.p.slice(0, ANSWER_MOST) : []) {
          const inner = typeof p === 'string' ? objectOf(p) : null;
          if (inner && MARK_KINDS.has(inner.t as string) && 'sg' in inner) this.#read(inner, p as string, from);
        }
        break;
      case 'reacts':
        // Reactions handed on with a history: each read by its own signature, whoever passes it.
        for (const p of Array.isArray(m.r) ? m.r.slice(0, ANSWER_MOST) : []) {
          const inner = typeof p === 'string' ? objectOf(p) : null;
          if (inner && inner.t === 'react' && 'sg' in inner) this.#read(inner, p as string, from);
        }
        break;
      case 'amoks':
        // Approvals handed on with a history: each signed by its moderator, whoever passes it.
        for (const j of Array.isArray(m.a) ? m.a.slice(0, ANSWER_MOST) : []) {
          const a = AutomodApproval.fromJson(j);
          if (a && a.signedIn(this.room)) this.#takeApproval(a);
        }
        break;
    }
  }

  #answerSync(from: string, m: Json, roster: Roster): void {
    if (this.#answers(from)) {
      const since = timeOf(m.since) ?? 0;
      const have = Array.isArray(m.have) ? new Set(m.have.filter((x): x is string => typeof x === 'string')) : null;
      const fromAt = timeOf(m.from) ?? 0;
      // What the automod held is handed on with the rest: the asker's own automod decides.
      const known = [...this.#messages, ...[...this.#held.values()].map((h) => h.message)].sort(order);
      // In a members-only space, only what was said in the epochs the asker is owed.
      const cutoff = this.#historyFrom(from);
      const all = known.filter((x) =>
        x.at >= cutoff && (have === null ? x.at > since : (x.at >= fromAt || x.at > since) && !have.has(first(x.id, 12))),
      );
      const handed = all.slice(Math.max(0, all.length - ANSWER_MOST));
      const missed = handed.flatMap(stored);
      // In lots that fit one packet of the relay's 64 KB.
      let lot: Json[] = [];
      let size = 0;
      for (const x of missed) {
        const n = sizeOf(x);
        if (n > ENTRY_MOST) continue;
        if (size + n > 48_000 && lot.length) {
          this.#say({ t: 'hist', to: from, m: lot }, false, from);
          lot = [];
          size = 0;
        }
        size += n;
        lot.push(x);
      }
      if (lot.length) this.#say({ t: 'hist', to: from, m: lot }, false, from);
      // The approvals of what was handed on, after it: an older build has no case for `amoks` and passes over it.
      const ids = new Set(handed.map((x) => x.id));
      const approvals = [...this.#approvals.values()].flatMap((m) => [...m.values()]).filter((a) => ids.has(a.id)).map((a) => a.toJson());
      for (let i = 0; i < approvals.length; i += APPROVALS_AT_ONCE) this.#say({ t: 'amoks', to: from, a: approvals.slice(i, i + APPROVALS_AT_ONCE) }, false, from);
      // And their reactions, each its latest packet: an older build passes over `reacts` too.
      const reactions = [...ids].flatMap((id) => [...(this.#reactionsOf.get(id) ?? [])].map((k) => this.#reactions.get(k)!.packet));
      for (let i = 0; i < reactions.length; i += REACTIONS_AT_ONCE) this.#say({ t: 'reacts', to: from, r: reactions.slice(i, i + REACTIONS_AT_ONCE) }, false, from);
      // And the pin list that counts, and the comment switches on what was handed on: `marks`, passed over by older builds.
      const pins = this.#pinBook.current(roster);
      const marks = [
        ...[pins, this.#groupList, this.#profile].flatMap((x) => (x ? [x.packet] : [])),
        ...[...ids].flatMap((id) => this.#switches.of(id).map((s) => s.packet)),
        // Hide switches on what was handed on; and, in the group's room, timeouts, bans and where reports go.
        ...[...ids].flatMap((id) => this.#hides.of(id).map((s) => s.packet)),
        ...(this.#group
          ? []
          : [
              ...this.#timeouts.all().map((t) => t.packet),
              ...this.#bans.all().map((b) => b.packet),
              ...[this.#reportKeysBook.current(roster)].flatMap((x) => (x ? [x.packet] : [])),
            ]),
      ];
      for (let i = 0; i < marks.length; i += MARKS_AT_ONCE) this.#say({ t: 'marks', to: from, p: marks.slice(i, i + MARKS_AT_ONCE) }, false, from);
    }
    const am = this.#automod;
    const [ame, amv] = [timeOf(m.ame) ?? 0, timeOf(m.amv) ?? 0];
    if (am && (am.epoch > ame || (am.epoch === ame && am.version > amv))) this.#say({ t: 'automod', to: from, a: am.toJson() }, false, from);
    const epoch = intIn(m.e, 0, VERSION_MOST) ?? 0;
    const version = intIn(m.v, 0, VERSION_MOST) ?? -1;
    if (roster.sig !== null && (roster.epoch > epoch || (roster.epoch === epoch && roster.version > version)))
      this.#say({ t: 'roster', to: from, r: roster.toJson() }, false, from);
  }
}
