/**
 * The owner's dashboard: make a space, get the lines that put it on a site, and look after it (who may write, roles,
 * removing and banning, taking messages away, writing as the team). It runs in the page alone: the key typed in is held
 * in this tab's memory and used to sign, and is never sent anywhere.
 */
import type { ChatEvent, Message } from '../../js/src/chat.ts';
import { SpaceChat } from '../../js/src/chat.ts';
import { Keys } from '../../js/src/crypto.ts';
import { Hub } from '../../js/src/hub.ts';
import type { AutomodAction, AutomodCategory, AutomodLevel, AutomodRules } from '../../js/src/automod.ts';
import { AUTOMOD_KINDS } from '../../js/src/automod.ts';
import { Role, Roster } from '../../js/src/roster.ts';
import { Space } from '../../js/src/space.ts';
import { el, storage } from './dom.ts';
import * as model from './model.ts';

/** The role newcomers get where only people given a role may write: reads, can't write. */
export const VIEWER = 'viewer';
/** The role newcomers get where leaders post and everyone comments: writes under posts, in their threads, only. */
export const COMMENTER = 'commenter';

/** Who may write: everyone; everyone under posts, members and up anywhere; or only people given a role. */
type Who = 'all' | 'comment' | 'some';
const rosterStore = (room: string) => `uplink-admin:roster:${room}`;
const SHOWN = 200;

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T;
const show = (id: string, on: boolean) => ($(id).hidden = !on);

function say(id: string, text: string): void {
  const e = $(id);
  e.textContent = text;
  e.hidden = !text;
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

let chat: SpaceChat | null = null;
let hub: Hub | null = null;
let space: Space | null = null;
/** The chat's script as this build made it: its file, named for its version and contents, and their hash (build.mjs). */
declare const CHAT_FILE: string;
declare const CHAT_INTEGRITY: string;

let keys: Keys | null = null;
let drawSoon = false;
let announced: ReturnType<typeof setTimeout> | undefined;
/** Names heard for ids, from greetings and messages, so a banned or absent person still has one. */
const names = new Map<string, string>();

// ——— Opening ———

async function open(): Promise<void> {
  say('go-err', '');
  const link = $<HTMLInputElement>('link').value.trim();
  const keyHex = $<HTMLInputElement>('key').value.trim();
  let s: Space;
  try {
    s = Space.fromLink(link);
  } catch {
    return say('go-err', "That isn't a space's link.");
  }
  let k: Keys;
  try {
    k = Keys.fromHex(keyHex);
  } catch {
    return say('go-err', 'A key is 64 hex digits (0–9, a–f).');
  }
  if (!s.owner) return say('go-err', 'That space has no owner, so everyone in it is a member and there is nothing to manage.');
  const go = $<HTMLButtonElement>('go');
  go.disabled = true;
  go.textContent = 'Opening…';
  try {
    await connect(s, k);
    clearCreation();
  } catch (err) {
    say('go-err', errorText(err));
  } finally {
    go.disabled = false;
    go.textContent = 'Open';
  }
}

function heldRoster(s: Space): Roster | null {
  try {
    const j = storage()?.getItem(rosterStore(s.chatRoom));
    return j ? Roster.fromJson(JSON.parse(j)) : null;
  } catch {
    return null;
  }
}

async function connect(s: Space, k: Keys): Promise<void> {
  close();
  const url = model.hubFor(s.relay, $<HTMLInputElement>('hub').value);
  const h = await Hub.connect(url, k, 'space dashboard');
  const name = model.cleanName($<HTMLInputElement>('as').value) || 'Team';
  const c = await SpaceChat.open(h, s, name, { roster: heldRoster(s) });
  hub = h;
  chat = c;
  space = s;
  keys = k;
  names.clear();
  for (const m of c.messages) names.set(m.from, m.name);
  c.on((e) => chat === c && heard(e));
  // Once caught up, say the roster again so the hub keeps it among the newest for whoever comes.
  announced = setTimeout(() => {
    try {
      if (chat === c && c.roster.canManage(h.id)) c.announceRoster();
    } catch {
      // closed meanwhile
    }
  }, 4000);
  show('start', false);
  show('space', true);
  show('s-again', false);
  $('s-name').textContent = s.name;
  document.title = `${s.name} · Space dashboard · Uplink`;
  drawEmbed();
  draw();
}

function close(): void {
  clearTimeout(announced);
  chat?.close();
  hub?.close();
  chat = null;
  hub = null;
}

function heard(e: ChatEvent): void {
  switch (e.type) {
    case 'message':
      names.set(e.message.from, e.message.name);
      break;
    case 'hello':
      if (e.person.name) names.set(e.person.id, e.person.name);
      break;
    case 'roster':
      try {
        if (space && e.roster.sig) storage()?.setItem(rosterStore(space.chatRoom), JSON.stringify(e.roster));
      } catch {
        // only a head start
      }
      break;
    case 'removed':
    case 'closed':
      say(
        's-warn',
        e.type === 'removed'
          ? 'This key was put out of the space.'
          : e.code === 4409
            ? 'This key was opened in another tab or window, so this one let go.'
            : 'The connection closed.',
      );
      show('s-again', true);
      $('s-here').textContent = 'Offline';
      $('s-here').classList.remove('on');
      return;
  }
  draw();
}

// ——— Drawing ———

function draw(): void {
  if (drawSoon) return;
  drawSoon = true;
  queueMicrotask(() => {
    drawSoon = false;
    if (!chat || !hub) return;
    drawHead();
    drawWho();
    drawPeople();
    drawBanned();
    drawAutomod();
    drawHeld();
    drawMessages();
  });
}

const CATEGORY: Record<AutomodCategory, string> = {
  slur: 'Slur',
  hate: 'Hate',
  threat: 'Threat',
  selfharm: 'Self-harm',
  harassment: 'Abuse',
  sexual: 'Sexual',
  profanity: 'Swearing',
  spam: 'Spam or scam',
  custom: 'Your own word',
  moderator: 'Hidden by a moderator',
};

/** The space's automod as it stands; only the owner and admins change it. Words being typed are left alone. */
function drawAutomod(): void {
  const c = chat!;
  const may = c.roster.canManage(hub!.id);
  const a = c.automod;
  const level = $<HTMLSelectElement>('a-level');
  level.value = a.level;
  level.disabled = !may;
  const names = $<HTMLInputElement>('a-names');
  names.checked = a.names;
  names.disabled = !may;
  const kinds = $('a-kinds');
  if (!kinds.childElementCount) {
    for (const k of AUTOMOD_KINDS) {
      const pick = el('select', { id: `a-kind-${k}`, ariaLabel: CATEGORY[k] }) as HTMLSelectElement;
      for (const [value, label] of [['', 'As the level says'], ['allow', 'Let through'], ['hold', 'Held'], ['block', 'Blocked']]) {
        pick.append(el('option', { value, textContent: label }));
      }
      pick.addEventListener('change', () => {
        const to = pick.value as AutomodAction | '';
        setAutomod((r) => {
          const next = { ...r.kinds };
          if (to) next[k] = to;
          else delete next[k];
          return { ...r, kinds: next };
        }, `Saved: ${CATEGORY[k].toLowerCase()} ${to ? { allow: 'let through', hold: 'held', block: 'blocked' }[to] : 'as the level says'}.`);
      });
      kinds.append(el('label', { htmlFor: pick.id, textContent: CATEGORY[k] }), pick);
    }
  }
  for (const k of AUTOMOD_KINDS) {
    const pick = $<HTMLSelectElement>(`a-kind-${k}`);
    pick.value = a.kinds?.[k] ?? '';
    pick.disabled = !may || a.level === 'off';
  }
  for (const [id, words] of [['a-block', a.block], ['a-hold', a.hold]] as const) {
    const box = $<HTMLTextAreaElement>(id);
    box.disabled = !may;
    if (document.activeElement !== box && !box.dataset.typed) box.value = words.join('\n');
  }
  ($('a-save') as HTMLButtonElement).disabled = !may;
}

/** What the automod held here, newest last, with why; let through or taken away by whoever may. */
function drawHeld(): void {
  const c = chat!;
  const box = $('h-list');
  box.replaceChildren();
  const held = c.held;
  if (!c.mayReview) {
    box.append(el('div', { class: 'empty', textContent: 'Only the owner and whoever may manage messages review what is held.' }));
    return;
  }
  if (!held.length) box.append(el('div', { class: 'empty', textContent: 'Nothing is waiting.' }));
  for (const { message: m, verdict } of held) {
    const time = el('time', { textContent: model.timeLabel(m.at), title: new Date(m.at).toLocaleString() });
    time.dateTime = new Date(m.at).toISOString();
    const why = [...new Set(verdict.reasons.map((x) => CATEGORY[x.category]))].join(', ');
    const acts = el('div', { class: 'acts' }, button('Let it through', () => c.approve(m.id)), button('Remove it', () => c.delete(m.id), true));
    box.append(
      el(
        'div',
        { class: 'msg' },
        time,
        el('div', { class: 'n', textContent: model.shownName(m.name, m.from) }),
        el('div', { class: 't', textContent: m.text + (m.edited != null ? ' (edited)' : '') }),
        el('div', { class: 'why', textContent: `${verdict.action === 'block' ? 'Blocked' : 'Held'}: ${why}` }),
        acts,
      ),
    );
  }
}

function setAutomod(change: (a: AutomodRules) => AutomodRules, note: string): void {
  const c = chat;
  if (!c) return;
  act(() => {
    c.setAutomod(change(c.automod));
    say('a-note', note);
  }, 'a-note');
}

const lines = (id: string) =>
  $<HTMLTextAreaElement>(id)
    .value.split('\n')
    .map((x) => x.trim())
    .filter(Boolean);

function nameOf(id: string): string {
  return model.shownName(names.get(id) ?? '', id);
}

function drawHead(): void {
  const c = chat!;
  const r = c.roster;
  const me = hub!.id;
  const role = $('s-role');
  role.textContent = r.isOwner(me) ? 'Owner' : r.canManage(me) ? 'Admin' : 'Can’t manage';
  const here = $('s-here');
  here.textContent = `${c.people.length + 1} here`;
  here.classList.add('on');
  const warn = !r.canManage(me)
    ? r.version === 0
      ? 'No roster heard yet. If this key is an admin’s, its roles may come in a moment; the owner’s key can manage straight away.'
      : 'This key isn’t the owner’s or an admin’s: you can read and write, not manage.'
    : '';
  say('s-warn', warn);
}

function drawEmbed(): void {
  if (!space) return;
  const script = new URL(`../${CHAT_FILE}`, location.href).href;
  $('e-code').textContent = model.embedSnippet({
    script,
    integrity: CHAT_INTEGRITY,
    link: space.link,
    mode: $<HTMLSelectElement>('e-mode').value,
    theme: $<HTMLSelectElement>('e-theme').value,
  });
}

function drawWho(): void {
  const r = chat!.roster;
  const newcomers = r.roleById(r.newcomer);
  const who: Who =
    r.newcomer === Role.MEMBER || newcomers?.perms.has('chat') ? 'all' : newcomers?.perms.has('comment') ? 'comment' : 'some';
  for (const input of document.querySelectorAll<HTMLInputElement>('input[name="w"]')) {
    input.checked = input.value === who;
    input.disabled = !r.canManage(hub!.id);
  }
}

/** The roles `me` may hand out, highest first: admin only by the owner, and none above one's own. */
function rolesToGive(r: Roster, me: string): Role[] {
  const mine = r.roleOf(me).rank;
  return [...r.roles]
    .filter((x) => (x.id === Role.ADMIN ? r.isOwner(me) : r.isOwner(me) || x.rank < mine))
    .sort((a, b) => b.rank - a.rank);
}

function roleSelect(r: Roster, me: string, current: string | null): HTMLSelectElement {
  const s = el('select');
  for (const x of rolesToGive(r, me)) s.append(el('option', { value: x.id, textContent: x.name, selected: x.id === current }));
  return s;
}

function drawPeople(): void {
  const c = chat!;
  const r = c.roster;
  const me = hub!.id;
  const here = new Set(c.people.map((p) => p.id));
  const ids = new Set<string>([...here, ...r.assigned.keys()]);
  for (const m of c.messages.slice(-SHOWN)) ids.add(m.from);
  ids.delete(me);
  for (const id of r.banned) ids.delete(id);
  const manage = r.canManage(me);
  const tbody = $('p-rows');
  tbody.replaceChildren();
  const sorted = [...ids].sort((a, b) => Number(here.has(b)) - Number(here.has(a)) || nameOf(a).localeCompare(nameOf(b)));
  for (const id of sorted) {
    const owner = r.isOwner(id);
    const above = !r.outranks(me, id);
    const who = el('td', { class: 'who' }, el('span', { class: here.has(id) ? 'dot' : 'dot off', title: here.has(id) ? 'Here now' : 'Not here' }), el('b', { textContent: nameOf(id) }), el('span', { class: 'id', textContent: id }));
    const roleCell = el('td');
    if (owner) roleCell.textContent = 'Owner';
    else if (!manage || above) roleCell.textContent = r.roleOf(id).name;
    else {
      const sel = roleSelect(r, me, r.roleOf(id).id);
      sel.setAttribute('aria-label', `Role for ${nameOf(id)}`);
      sel.addEventListener('change', () => act(() => c.setRole(id, sel.value), 'p-err'));
      roleCell.append(sel);
    }
    const acts = el('td');
    acts.style.textAlign = 'right';
    acts.style.whiteSpace = 'nowrap';
    if (!owner && !above) {
      if (space?.kind !== 'text' && r.can(me, 'muteOthers')) {
        const muted = r.muted.has(id);
        acts.append(button(muted ? 'Unmute' : 'Mute in calls', () => c.mute(id, !muted)));
      }
      if (here.has(id) && r.can(me, 'removeMembers')) acts.append(button('Remove', () => c.remove(id)));
      if (r.can(me, 'ban')) acts.append(button('Ban', () => c.ban(id), true));
    }
    tbody.append(el('tr', {}, who, roleCell, acts));
  }
  show('p-empty', sorted.length === 0);
  const give = $<HTMLSelectElement>('p-role');
  const was = give.value;
  give.replaceChildren(...rolesToGive(r, me).map((x) => el('option', { value: x.id, textContent: x.name, selected: x.id === (was || Role.MODERATOR) })));
  for (const id of ['p-id', 'p-role', 'p-give', 'p-ban']) ($(id) as HTMLInputElement).disabled = !manage;
}

function drawBanned(): void {
  const c = chat!;
  const r = c.roster;
  const list = $('b-list');
  list.replaceChildren();
  if (!r.banned.size) return void list.append(el('div', { class: 'empty', textContent: 'Nobody is banned.' }));
  const t = el('table');
  for (const id of [...r.banned].sort()) {
    const acts = el('td');
    acts.style.textAlign = 'right';
    if (r.canManage(hub!.id)) acts.append(button('Unban', () => c.unban(id)));
    t.append(el('tr', {}, el('td', { class: 'who' }, el('b', { textContent: nameOf(id) }), el('span', { class: 'id', textContent: id })), acts));
  }
  list.append(t);
}

function drawMessages(): void {
  const c = chat!;
  const r = c.roster;
  const me = hub!.id;
  const box = $('m-list');
  const atBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 40;
  box.replaceChildren();
  const ms = c.messages.slice(-SHOWN);
  if (!ms.length) box.append(el('div', { class: 'empty', textContent: 'No messages yet.' }));
  for (const m of ms) {
    const time = el('time', { textContent: model.timeLabel(m.at), title: new Date(m.at).toLocaleString() });
    time.dateTime = new Date(m.at).toISOString();
    const may = m.from === me || r.isOwner(me) || (r.can(me, 'manageMessages') && r.outranks(me, m.from));
    const row = el('div', { class: 'msg' }, time, el('div', { class: 'n', textContent: model.shownName(m.name, m.from) }), el('div', { class: 't', textContent: m.text + (m.edited != null ? ' (edited)' : '') }));
    if (may) row.append(button('Delete', () => c.delete(m.id), true));
    box.append(row);
  }
  if (atBottom) box.scrollTop = box.scrollHeight;
}

function button(label: string, fn: () => void, danger = false): HTMLButtonElement {
  const b = el('button', { class: `btn small${danger ? ' danger' : ''}`, textContent: label });
  b.addEventListener('click', () => {
    if (danger && !b.dataset.sure) {
      b.dataset.sure = '1';
      b.textContent = `${label}?`;
      setTimeout(() => {
        delete b.dataset.sure;
        b.textContent = label;
      }, 3000);
      return;
    }
    act(fn, 'p-err');
  });
  return b;
}

function act(fn: () => void, errId: string): void {
  say(errId, '');
  try {
    fn();
  } catch (err) {
    say(errId, errorText(err));
  }
  draw();
}

// ——— Changes ———

function setWho(who: Who): void {
  const c = chat;
  if (!c) return;
  act(() => {
    c.updateRoster((r) => {
      if (who === 'some') {
        if (!r.roles.some((x) => x.id === VIEWER)) r.roles.push(new Role({ id: VIEWER, name: 'Viewer', rank: 5, perms: ['invite'] }));
        r.newcomer = VIEWER;
      } else if (who === 'comment') {
        if (!r.roles.some((x) => x.id === COMMENTER))
          r.roles.push(new Role({ id: COMMENTER, name: 'Commenter', rank: 5, perms: ['invite', 'comment'] }));
        r.newcomer = COMMENTER;
      } else r.newcomer = Role.MEMBER;
    });
    say(
      'w-note',
      who === 'some' ? 'Saved: newcomers read along.' : who === 'comment' ? 'Saved: members post, newcomers comment.' : 'Saved: everyone writes.',
    );
  }, 'w-note');
}

function byId(then: (c: SpaceChat, id: string) => void): void {
  const c = chat;
  const id = $<HTMLInputElement>('p-id').value.trim().toLowerCase();
  if (!c) return;
  if (!/^[0-9a-f]{32}$/.test(id)) return say('p-err', 'An id is 32 hex digits.');
  act(() => {
    then(c, id);
    $<HTMLInputElement>('p-id').value = '';
  }, 'p-err');
}

function clearCreation(): void {
  $<HTMLInputElement>('key').value = '';
  $('made-key').textContent = '';
  $('made-link').textContent = '';
  // The button's callback also retained the generated Keys object.
  $('made-open').onclick = null;
  $<HTMLButtonElement>('made-open').disabled = true;
  $('made-reveal').onclick = null;
  show('made-reveal', true);
  show('made-copy', false);
  show('made', false);
}

function make(): void {
  const name = $<HTMLInputElement>('new-name').value.trim() || 'Chat';
  const relay = $<HTMLInputElement>('new-relay').value.trim().replace(/^wss?:\/\//, '').replace(/\/.*$/, '');
  const k = Keys.generate();
  let s = Space.create(name, k);
  if (relay) s = s.onRelay(relay);
  clearCreation();
  $('made-link').textContent = s.link;
  $('made-reveal').onclick = () => {
    $('made-key').textContent = k.scalarHex;
    show('made-reveal', false);
    show('made-copy', true);
    $<HTMLButtonElement>('made-open').disabled = false;
  };
  show('made', true);
  $('made-open').onclick = () => {
    $<HTMLInputElement>('link').value = s.link;
    $<HTMLInputElement>('key').value = k.scalarHex;
    void open();
    // open() reads both fields before its first await. Confirmation retires the panel even if offline.
    clearCreation();
  };
}

async function copy(b: HTMLButtonElement): Promise<void> {
  const text = $(b.dataset.copy!).textContent ?? '';
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const ta = el('textarea', { value: text });
    document.body.append(ta);
    ta.select();
    document.execCommand('copy');
    ta.remove();
  }
  const was = b.textContent;
  b.textContent = 'Copied';
  setTimeout(() => (b.textContent = was), 1200);
}

function post(): void {
  const ta = $<HTMLTextAreaElement>('post');
  const text = ta.value.trim();
  if (!text || !chat) return;
  chat.send(text).then(
    () => {
      ta.value = '';
      draw();
    },
    (err) => say('s-warn', errorText(err)),
  );
}

// ——— Wiring ———

$('go').addEventListener('click', () => void open());
for (const id of ['link', 'key', 'hub', 'as']) $(id).addEventListener('keydown', (e) => e.key === 'Enter' && void open());
$('make').addEventListener('click', make);
$('made-discard').addEventListener('click', clearCreation);
$('new-name').addEventListener('keydown', (e) => e.key === 'Enter' && make());
for (const b of document.querySelectorAll<HTMLButtonElement>('[data-copy]')) b.addEventListener('click', () => void copy(b));
$('e-mode').addEventListener('change', drawEmbed);
$('e-theme').addEventListener('change', drawEmbed);
for (const input of document.querySelectorAll<HTMLInputElement>('input[name="w"]')) input.addEventListener('change', () => setWho(input.value as Who));
$('p-give').addEventListener('click', () => byId((c, id) => c.setRole(id, $<HTMLSelectElement>('p-role').value)));
$('p-ban').addEventListener('click', () => byId((c, id) => c.ban(id)));
$('a-level').addEventListener('change', () => {
  const level = $<HTMLSelectElement>('a-level').value as AutomodLevel;
  setAutomod((a) => ({ ...a, level }), `Saved: ${level}.`);
});
$('a-names').addEventListener('change', () => {
  const names = $<HTMLInputElement>('a-names').checked;
  setAutomod((a) => ({ ...a, names }), names ? 'Saved: unfit names hidden.' : 'Saved: names left alone.');
});
for (const id of ['a-block', 'a-hold']) $(id).addEventListener('input', () => ($(id).dataset.typed = '1'));
$('a-save').addEventListener('click', () => {
  setAutomod((a) => ({ ...a, block: lines('a-block'), hold: lines('a-hold') }), 'Saved: the space’s own words.');
  for (const id of ['a-block', 'a-hold']) delete $(id).dataset.typed;
});
$('post-go').addEventListener('click', post);
$('post').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) post();
});
$('s-close').addEventListener('click', () => {
  close();
  clearCreation();
  space = null;
  keys = null;
  show('space', false);
  show('start', true);
  say('s-warn', '');
  document.title = 'Space dashboard · Uplink';
});
$('s-again').addEventListener('click', () => {
  if (space && keys) {
    say('s-warn', '');
    connect(space, keys).catch((err) => say('s-warn', errorText(err)));
  }
});
