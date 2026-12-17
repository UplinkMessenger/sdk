/**
 * Uplink's automod: whether a message is fine, held for review, or blocked, and whether a name is one to show, worked
 * out the same way on every device and in every Uplink library from the lexicon in `automod/lexicon.json`
 * (automod/README.md says how, step by step). It is no language model: it reads words, after undoing the usual ways
 * of hiding them (look-alike letters, accents, digits for letters, letters spaced out, letters repeated), and weighs
 * what it finds. Swearing on its own is let through; slurs and hate are blocked; threats, targeted abuse and scams are
 * held for a moderator, who may then let them through.
 */
import { LEXICON } from './automod_lexicon.ts';

/** How hard the automod looks: off, only the worst blocked, the default, or more held and blocked. */
export type AutomodLevel = 'off' | 'relaxed' | 'standard' | 'strict';

/** What becomes of a message: shown, held for a moderator, or not shown at all. */
export type AutomodAction = 'allow' | 'hold' | 'block';

/** Why. */
export type AutomodCategory = 'slur' | 'hate' | 'threat' | 'selfharm' | 'harassment' | 'sexual' | 'profanity' | 'spam' | 'custom' | 'moderator';

/** What a local model reviewing held messages may do: nothing, say what it thinks, or let through and take away. */
export type AutomodAi = 'off' | 'suggest' | 'act';

/** A space's automod as its owner or an admin set it. */
export interface AutomodRules {
  level: AutomodLevel;
  /** Words or phrases of the space's own that are blocked, and that are held. */
  block: string[];
  hold: string[];
  /** Whether names are looked at too: one that isn't fit is shown as "Member" and a few letters of the id. */
  names: boolean;
  ai: AutomodAi;
  /** What becomes of each kind of message, where the owner chose otherwise than the level does; [AUTOMOD_KINDS] only. */
  kinds?: Partial<Record<AutomodCategory, AutomodAction>>;
}

/** The kinds an owner may set one by one; a space's own words are set by its own lists. */
export const AUTOMOD_KINDS: readonly AutomodCategory[] = ['slur', 'hate', 'threat', 'selfharm', 'harassment', 'sexual', 'profanity', 'spam'];

/** One thing found. `match` is the word found with its middle letters hidden, or the phrase as written. */
export interface AutomodReason {
  category: AutomodCategory;
  severity: number;
  match: string;
}

export interface AutomodVerdict {
  action: AutomodAction;
  /** 0 to 4: the worst found. */
  severity: number;
  /** The worst first. */
  reasons: AutomodReason[];
}

/** Whether a name is one to show, and if not, why. */
export interface AutomodNameVerdict {
  ok: boolean;
  category: AutomodCategory | null;
  match: string | null;
}

/** On unless an owner says otherwise: the standard level, names looked at, a local model only suggesting. */
export const AUTOMOD_DEFAULT: AutomodRules = Object.freeze({ level: 'standard', block: [], hold: [], names: true, ai: 'suggest' }) as AutomodRules;

/** A space's own lists hold this many words each, of up to this many characters. */
export const AUTOMOD_WORDS_MOST = 200;
export const AUTOMOD_WORD_LENGTH = 64;

const LEVELS: AutomodLevel[] = ['off', 'relaxed', 'standard', 'strict'];
const AIS: AutomodAi[] = ['off', 'suggest', 'act'];
const ACTIONS: AutomodAction[] = ['allow', 'hold', 'block'];

/** `rules` on the wire: `{l, b, h, n, ai}`, then `cat` (each kind set, in [AUTOMOD_KINDS]' order) where any is set. */
export function automodRulesJson(rules: AutomodRules): { l: string; b: string[]; h: string[]; n: boolean; ai: string; cat?: Record<string, string> } {
  const j: { l: string; b: string[]; h: string[]; n: boolean; ai: string; cat?: Record<string, string> } = { l: rules.level, b: [...rules.block], h: [...rules.hold], n: rules.names, ai: rules.ai };
  const cat: Record<string, string> = {};
  for (const k of AUTOMOD_KINDS) {
    const a = rules.kinds?.[k];
    if (a && ACTIONS.includes(a)) cat[k] = a;
  }
  if (Object.keys(cat).length > 0) j.cat = cat;
  return j;
}

/** Rules from the wire; what is missing or not understood is the default's. */
export function automodRulesOf(j: unknown): AutomodRules {
  const o = (j && typeof j === 'object' ? j : {}) as Record<string, unknown>;
  const words = (v: unknown) =>
    (Array.isArray(v) ? v : [])
      .filter((w): w is string => typeof w === 'string' && w.trim().length > 0)
      .map((w) => [...w.trim()].slice(0, AUTOMOD_WORD_LENGTH).join(''))
      .slice(0, AUTOMOD_WORDS_MOST);
  const cat = (o.cat && typeof o.cat === 'object' && !Array.isArray(o.cat) ? o.cat : {}) as Record<string, unknown>;
  const kinds: Partial<Record<AutomodCategory, AutomodAction>> = {};
  for (const k of AUTOMOD_KINDS) {
    if (Object.hasOwn(cat, k) && ACTIONS.includes(cat[k] as AutomodAction)) kinds[k] = cat[k] as AutomodAction;
  }
  return {
    level: LEVELS.includes(o.l as AutomodLevel) ? (o.l as AutomodLevel) : AUTOMOD_DEFAULT.level,
    block: words(o.b),
    hold: words(o.h),
    names: typeof o.n === 'boolean' ? o.n : AUTOMOD_DEFAULT.names,
    ai: AIS.includes(o.ai as AutomodAi) ? (o.ai as AutomodAi) : AUTOMOD_DEFAULT.ai,
    ...(Object.keys(kinds).length > 0 ? { kinds } : {}),
  };
}

// --- reading the words --------------------------------------------------------------------------------------------

type Ranges = readonly (readonly [number, number])[];
/** Whether `cp` is in one of `ranges` (in order, not overlapping). */
function within(cp: number, ranges: Ranges): boolean {
  let lo = 0;
  let hi = ranges.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const [a, b] = ranges[mid]!;
    if (cp < a) hi = mid - 1;
    else if (cp > b) lo = mid + 1;
    else return true;
  }
  return false;
}
const FOLD = LEXICON.fold as Record<string, string>;
const LEET = LEXICON.leet as Record<string, string>;
const LEET2 = LEXICON.leet2 as Record<string, string>;
const RESPELL = LEXICON.respell as readonly (readonly [string, string])[];
const LOOSE = LEXICON.loose as Record<string, string>;
const HOMOGLYPHS = LEXICON.homoglyphs as Record<string, string>;
const ALLOW = new Set<string>(LEXICON.allow);
const YOU = new Set<string>(LEXICON.you);
const SETS = LEXICON.sets as Record<string, readonly string[]>;
const SUFFIXES: readonly string[] = LEXICON.suffixes;
const SYMBOLS: string = LEXICON.symbols;
const HIDERS: string = LEXICON.hiders;
const APART: string = LEXICON.apart;
const ALLOW_PHRASES = (LEXICON.allowPhrases as readonly string[]).map((p) => p.split(' '));
const NEGATIONS = (LEXICON.negations as readonly string[]).map((p) => p.split(' '));
const NEGATABLE = new Set<string>(LEXICON.negatable);

function lower(cp: number): number {
  if (cp >= 0x41 && cp <= 0x5a) return cp + 0x20;
  if (cp >= 0x410 && cp <= 0x42f) return cp + 0x20;
  if (cp >= 0x400 && cp <= 0x40f) return cp + 0x50;
  if (cp >= 0x391 && cp <= 0x3a9 && cp !== 0x3a2) return cp + 0x20;
  return cp;
}
const lowerChar = (c: string) => String.fromCodePoint(lower(c.codePointAt(0)!));
const isAsciiLetter = (cp: number) => cp >= 0x61 && cp <= 0x7a;
const isDigit = (cp: number) => cp >= 0x30 && cp <= 0x39;
const isAsciiWordChar = (c: string | undefined) => c !== undefined && (isAsciiLetter(c.charCodeAt(0)) || isDigit(c.charCodeAt(0)));

/** What a right-to-left override shows: what follows it, up to a pop or a new line, the other way round. */
function unreversed(text: string): string {
  if (!text.includes('‮')) return text;
  const cps = [...text];
  let out = '';
  for (let i = 0; i < cps.length; ) {
    if (cps[i] !== '‮') {
      out += cps[i++];
      continue;
    }
    let j = i + 1;
    while (j < cps.length && cps[j] !== '‬' && cps[j] !== '\n') j++;
    out += cps.slice(i + 1, j).reverse().join('');
    i = j;
  }
  return out;
}

/** Each character as it is compared: dropped ones gone, the rest folded, Latin letters in lower case. */
function mapped(text: string, reversed: boolean): string {
  let out = '';
  for (const ch of reversed ? unreversed(text) : text) {
    const cp = ch.codePointAt(0)!;
    if (within(cp, LEXICON.drop)) continue;
    const f = FOLD[ch];
    out += f !== undefined ? f : cp >= 0x41 && cp <= 0x5a ? String.fromCodePoint(cp + 0x20) : ch;
  }
  return out;
}

/** Each web address as the one word `httplink`, and the addresses. One starts a word and ends where ASCII does. */
function linksOut(s: string): { text: string; links: string[] } {
  let text = '';
  const links: string[] = [];
  let i = 0;
  while (i < s.length) {
    if (!isAsciiWordChar(s[i - 1]) && (s.startsWith('http://', i) || s.startsWith('https://', i) || s.startsWith('www.', i))) {
      let j = i;
      while (j < s.length && s.charCodeAt(j) >= 0x21 && s.charCodeAt(j) <= 0x7e) j++;
      links.push(s.slice(i, j));
      text += ' httplink ';
      i = j;
    } else {
      text += s[i];
      i++;
    }
  }
  return { text, links };
}

function tokenChar(c: string): boolean {
  const cp = c.codePointAt(0)!;
  if (isAsciiLetter(cp) || isDigit(cp) || SYMBOLS.includes(c) || HIDERS.includes(c)) return true;
  if (cp < 0xc0) return false;
  return !within(cp, LEXICON.breaks);
}

/** One reading of a word, looked for only among terms of severity `min` or more. */
interface Form {
  s: string;
  min: number;
}

/** A word as the automod reads it: each way it may be read, the likeliest first. */
interface Word {
  forms: Form[];
  /** Within one of the lexicon's allowed phrases ("maine coon"): looked for in no term. */
  cleared: boolean;
  /** Only ever the whole of a term, never holding one (the words of a web address). */
  whole: boolean;
}

const hasLatin = (s: string) => [...s].some((c) => isAsciiLetter(c.codePointAt(0)!));
const lookalike = (c: string) => HOMOGLYPHS[c] ?? HOMOGLYPHS[lowerChar(c)];

/** A word of Latin letters, look-alikes, digits and symbols as the letters it shows. */
function latin(s: string, leet2: boolean): string {
  let out = '';
  for (const c of s) out += (leet2 ? LEET2[c] : undefined) ?? lookalike(c) ?? LEET[c] ?? lowerChar(c);
  return out;
}

function respell(s: string): string {
  for (const [from, to] of RESPELL) s = s.replaceAll(from, to);
  return s;
}

/** Letters set apart by one symbol each ("n*i*g*g*a"): the letters, or null. */
function apartOf(s: string): string | null {
  const c = [...s];
  if (c.length < 5 || c.length % 2 === 0 || !APART.includes(c[1]!)) return null;
  let out = '';
  for (let i = 0; i < c.length; i++) {
    if (i % 2 === 1 ? c[i] !== c[1] : APART.includes(c[i]!)) return null;
    if (i % 2 === 0) out += c[i];
  }
  return out;
}

const trimmed = (s: string, cs: string) => {
  const a = [...s];
  let i = 0;
  let j = a.length;
  while (i < j && cs.includes(a[i]!)) i++;
  while (j > i && cs.includes(a[j - 1]!)) j--;
  return a.slice(i, j).join('');
};

/**
 * The readings of a piece of text between spaces and hidden letters: with its markup (`**`, `||`) gone and the stars
 * and bars at its ends trimmed, the likeliest; then with only stars trimmed, and as written, for a bar may be an l and
 * a star a hidden letter ("hei|", "*ll").
 */
function word(raw: string, min: number): Word | null {
  const forms: Form[] = [];
  const add = (t: string, m: number) => {
    if (t && !forms.some((f) => f.s === t && f.min <= Math.max(m, min))) forms.push({ s: t, min: Math.max(m, min) });
  };
  const variants = [trimmed(raw.replaceAll('**', '').replaceAll('||', ''), '*|'), trimmed(raw, '*'), raw];
  for (const v of variants) {
    if (!v) continue;
    const s = apartOf(v) ?? v;
    if (hasLatin(s)) {
      add(latin(s, false), 1);
      if ([...s].some((c) => isDigit(c.codePointAt(0)!))) {
        let digits = '';
        for (const c of s) digits += lookalike(c) ?? lowerChar(c);
        add(digits, 1);
        add(restoreVowels(digits), 3);
      }
      if (s.includes('*')) add(latin(s.replaceAll('*', ''), false), 3);
      add(respell(latin(s, true)), 3);
      let loose = '';
      for (const c of latin(s, false)) loose += LOOSE[c] ?? c;
      add(loose, 4);
    } else {
      let plain = '';
      for (const c of s) if (!SYMBOLS.includes(c)) plain += lowerChar(c);
      add(plain, 1);
      if (plain && !ALLOW.has(plain) && [...s].every((c) => lookalike(c) !== undefined)) add([...s].map(lookalike).join(''), 4);
    }
  }
  return forms.length > 0 ? { forms, cleared: false, whole: false } : null;
}

/** A text as the automod reads it. */
interface Read {
  /** Its words, in order. */
  tokens: Word[];
  /** The same, with each word hidden behind marks ("n-gger", "k.i.l.l") one word, and letters written apart ("n i c e") too. */
  alt: Word[] | null;
  /** The words of its web addresses. */
  linked: Word[];
  /** Each two words side by side run together ("nig ger"), for the worst words only. */
  pairs: Word[];
  links: number;
  mentions: number;
}

function read(text: string, reversed = false): Read {
  const { text: s, links } = linksOut(mapped(text, reversed));
  const chunks: string[] = [];
  let cur = '';
  for (const ch of s) {
    if (tokenChar(ch)) cur += ch;
    else if (cur) {
      chunks.push(cur);
      cur = '';
    }
  }
  if (cur) chunks.push(cur);
  let mentions = 0;
  const tokens: Word[] = [];
  const alt: Word[] = [];
  let changed = false;
  let run: { raw: string; word: Word }[] = [];
  const close = () => {
    if (run.length >= 3) {
      const forms: Form[] = [];
      const add = (t: string) => {
        if (!forms.some((f) => f.s === t)) forms.push({ s: t, min: 1 });
      };
      add(run.map((x) => latin(x.raw, false)).join(''));
      const lowered = run.map((x) => lowerChar(x.raw)).join('');
      add(lowered);
      const restored = restoreVowels(lowered);
      if (restored && !forms.some((f) => f.s === restored)) forms.push({ s: restored, min: 3 });
      alt.push({ forms, cleared: false, whole: false });
      changed = true;
    } else for (const x of run) alt.push(x.word);
    run = [];
  };
  for (let c of chunks) {
    if (c.startsWith('@')) {
      while (c.startsWith('@')) c = c.slice(1);
      if (!c) continue;
      mentions++;
    }
    const a = [...trimmed(c, HIDERS)];
    while (a.length > 0 && a[a.length - 1] === '!') a.pop();
    if (a.length === 0) continue;
    const pieces: string[] = [];
    let p = '';
    for (const ch of a) {
      if (HIDERS.includes(ch)) {
        if (p) pieces.push(p);
        p = '';
      } else p += ch;
    }
    if (p) pieces.push(p);
    const words = pieces.map((x) => word(x, 1));
    for (const w of words) if (w) tokens.push(w);
    if (pieces.length > 1) {
      close();
      const glued = word(pieces.join(''), 3);
      const starred = word(a.map((ch) => (HIDERS.includes(ch) ? '*' : ch)).join(''), 3);
      const forms = [...(glued?.forms ?? []), ...(starred?.forms ?? [])];
      if (forms.length > 0) alt.push({ forms, cleared: false, whole: false });
      changed = true;
    } else if (words[0]) {
      const one = [...pieces[0]!];
      const cp = one[0]!.codePointAt(0)!;
      if (one.length === 1 && (LEET[one[0]!] !== undefined || isDigit(cp) || isAsciiLetter(cp) || cp >= 0xc0)) run.push({ raw: one[0]!, word: words[0] });
      else {
        close();
        alt.push(words[0]);
      }
    }
  }
  close();
  // The lexicon's allowed phrases: their words are looked for in no term.
  for (const phrase of ALLOW_PHRASES) {
    for (let i = 0; i + phrase.length <= tokens.length; i++) {
      if (phrase.every((w, k) => tokens[i + k]!.forms[0]!.s === w)) for (let k = 0; k < phrase.length; k++) tokens[i + k]!.cleared = true;
    }
  }
  const linked: Word[] = [];
  for (const l of links) {
    for (const piece of l.split(/[^a-z0-9]+/)) {
      const w = piece ? word(piece, 4) : null;
      if (w) linked.push({ ...w, whole: true });
    }
  }
  // Each two words side by side, run together.
  const pairs: Word[] = [];
  const digits = (w: Word) => w.forms.find((f) => /[0-9]/.test(f.s));
  for (const seq of changed ? [tokens, alt] : [tokens]) {
    for (let i = 0; i + 1 < seq.length; i++) {
      const a = seq[i]!, b = seq[i + 1]!;
      if (a.cleared || b.cleared) continue;
      const forms = [{ s: a.forms[0]!.s + b.forms[0]!.s, min: 4 }];
      const da = digits(a), db = digits(b);
      if (da || db) {
        const restored = restoreVowels((da ?? a.forms[0]!).s + (db ?? b.forms[0]!).s);
        if (restored && restored !== forms[0]!.s) forms.push({ s: restored, min: 4 });
      }
      pairs.push({ forms, cleared: false, whole: true });
    }
  }
  return { tokens, alt: changed ? alt : null, linked, pairs, links: links.length, mentions };
}

// --- matching ------------------------------------------------------------------------------------------------------

type Run = [string, number];

const RUNS = new Map<string, Run[]>();

/** `s`'s letters, each with how many times it comes in a row (kept, for the same words come again and again). */
function runs(s: string): Run[] {
  const known = RUNS.get(s);
  if (known) return known;
  if (RUNS.size > 20000) RUNS.clear();
  const out: Run[] = [];
  RUNS.set(s, out);
  for (const c of s) {
    const last = out[out.length - 1];
    if (last && last[0] === c) last[1]++;
    else out.push([c, 1]);
  }
  return out;
}

const fits = (tr: Run[], at: number, mr: Run[]) => mr.every(([c, n], k) => tr[at + k]![0] === c && tr[at + k]![1] >= n);

/** `token` is `term`, its letters repeated or not, with nothing after it but one of `suffixes`. */
function isWord(token: string, term: string, suffixes: readonly string[]): boolean {
  if (token.charCodeAt(0) !== term.charCodeAt(0) || ALLOW.has(token)) return false;
  const tr = runs(token);
  const mr = runs(term);
  if (tr.length < mr.length || !fits(tr, 0, mr)) return false;
  const rest = tr
    .slice(mr.length)
    .map(([c, n]) => c.repeat(n))
    .join('');
  return rest === '' || suffixes.includes(rest);
}

/** `term` is somewhere in `token`, its letters repeated or not. */
function holds(token: string, term: string): boolean {
  if (ALLOW.has(token)) return false;
  const tr = runs(token);
  const mr = runs(term);
  for (let i = 0; i + mr.length <= tr.length; i++) if (fits(tr, i, mr)) return true;
  return false;
}

/** `token` is `term` with some of its letters starred out ("n*gger"), two letters at least showing. */
function starred(token: string, term: string): boolean {
  if (!token.includes('*')) return false;
  const a = [...token];
  const b = [...term];
  if (a.length !== b.length || a.filter((c) => c !== '*').length < 2) return false;
  return a.every((c, i) => c === '*' || c === b[i]);
}

/** The words a phrase's word may be: a set's, or alternatives split by `|`. */
const choices = (p: string): readonly string[] => (p.startsWith('{') && p.endsWith('}') ? (SETS[p.slice(1, -1)] ?? []) : p.split('|'));

/** Whether the words just before `at` say the opposite ("don't", "never"). */
const negated = (seq: Word[], at: number) =>
  NEGATIONS.some((n) => at >= n.length && n.every((w, k) => seq[at - n.length + k]!.forms[0]!.s === w));

interface Term {
  t: string;
  c: string;
  s: number;
  x?: boolean;
  n?: string;
  sx?: readonly string[];
}

const TERMS = LEXICON.terms as readonly Term[];
/** The shortest a word run together from a phrase's words is read as that phrase. */
const GLUED_PHRASE = 7;
const firstOf = (s: string) => String.fromCodePoint(s.codePointAt(0)!);

/** A term made ready to look for. */
interface Ready {
  t: Term;
  sx: readonly string[];
  /** The term with its spaces taken out, as names are looked at. */
  flat: string;
  /** A phrase's words, each the words it may be (null: any one), and each of those as its characters; null for a word. */
  pattern: (readonly string[] | null)[] | null;
  chars: (readonly (readonly string[])[] | null)[] | null;
  /** The characters a phrase's first word may start with (null: any). */
  firsts: Set<string> | null;
  negatable: boolean;
}

const READY: Ready[] = TERMS.map((t) => {
  const phrase = t.t.includes(' ');
  const pattern = phrase ? t.t.split(' ').map((p) => (p === '*' ? null : choices(p))) : null;
  return {
    t,
    sx: t.sx ? [...SUFFIXES, ...t.sx] : SUFFIXES,
    flat: t.t.split(' ').join(''),
    pattern,
    chars: pattern ? pattern.map((c) => (c ? c.map((w) => [...w]) : null)) : null,
    firsts: pattern && pattern[0] ? new Set(pattern[0].filter((w) => w.length > 0).map(firstOf)) : null,
    negatable: NEGATABLE.has(t.c),
  };
});
/** One-word terms by their first character, and by their length (for starred words), and those found inside words. */
const BY_FIRST = new Map<string, Ready[]>();
const BY_LENGTH = new Map<number, Ready[]>();
for (const x of READY) {
  if (x.pattern || x.t.s <= 0) continue;
  const f = firstOf(x.t.t);
  BY_FIRST.set(f, [...(BY_FIRST.get(f) ?? []), x]);
  if (x.t.s >= 3) {
    const n = [...x.t.t].length;
    BY_LENGTH.set(n, [...(BY_LENGTH.get(n) ?? []), x]);
  }
}
const HOLDING = READY.filter((x) => !x.pattern && x.t.x && x.t.s > 0);
const PHRASES = READY.filter((x) => x.pattern && x.t.s > 0);

// Only restore digits in long, unambiguous slurs, with the first letter and at least three letters shown.
// Keep the surrounding text so the usual allow list, substring and whole-word rules still apply.
const MASKABLE = HOLDING.filter(({ t }) => t.c === 'slur' && t.s === 4 && [...t.t].length >= 6).map((x) => runs(x.t.t));
function restoreVowels(token: string): string {
  if (token.length < 6 || !/[0-9]/.test(token)) return '';
  const tr = runs(respell(token));
  let letters: string[] | undefined;
  const matched: string[] = [];
  for (const mr of MASKABLE) {
    start: for (let i = 0; i + mr.length <= tr.length; i++) {
      if (tr[i]![0] !== mr[0]![0]) continue;
      matched.length = 0;
      let shown = 0, masked = false;
      for (const [letter, n] of mr) {
        // A double letter may span two runs, as in "g9".
        for (let need = n; need > 0; ) {
          const run = tr[i + matched.length];
          if (!run) continue start;
          const [c, count] = run;
          if (c === letter) shown += Math.min(count, need);
          else {
            if (!isDigit(c.charCodeAt(0))) continue start;
            if (LEET[c] !== letter) {
              if (!'aeiou'.includes(letter)) continue start;
              masked = true;
            }
          }
          matched.push(letter);
          need -= count;
        }
      }
      if (!masked || shown < 3) continue;
      letters ??= tr.map(([c]) => c);
      for (let k = 0; k < matched.length; k++) letters[i + k] = matched[k]!;
    }
  }
  return letters ? tr.map(([, n], i) => letters![i]!.repeat(n)).join('') : '';
}

/**
 * `form` (its characters) is the words of a phrase run together ("killyourself"), seven characters at least, with
 * nothing after them but one of `sx`; or, `inside`, holds them somewhere.
 */
function gluedPhrase(form: readonly string[], x: Ready, inside: boolean): boolean {
  const chars = x.chars!;
  if (chars.includes(null)) return false;
  const at = (w: readonly string[], i: number) => i + w.length <= form.length && w.every((c, k) => form[i + k] === c);
  const go = (from: number, i: number, k: number): boolean => {
    if (k === chars.length) return i - from >= GLUED_PHRASE && (inside || i === form.length || x.sx.includes(form.slice(i).join('')));
    return chars[k]!.some((w) => w.length > 0 && at(w, i) && go(from, i + w.length, k + 1));
  };
  if (!inside) return (!x.firsts || x.firsts.has(form[0]!)) && go(0, 0, 0);
  for (let i = 0; i + GLUED_PHRASE <= form.length; i++) if ((!x.firsts || x.firsts.has(form[i]!)) && go(i, i, 0)) return true;
  return false;
}

/** How a sequence of words is looked in: a text's own (where a "don't" before takes a find back), or for the worst only. */
type Kind = 'text' | 'linked' | 'pairs';

/** Each one-word term found in `r`, with what to show for it. */
function wordsFound(r: Read, hits: Map<Ready, string>): void {
  const seqs: [Word[], Kind][] = [[r.tokens, 'text']];
  if (r.alt) seqs.push([r.alt, 'text']);
  seqs.push([r.linked, 'linked'], [r.pairs, 'pairs']);
  const fits = (x: Ready, f: Form, kind: Kind) =>
    !hits.has(x) && f.min <= x.t.s && (kind === 'text' || (x.t.s >= 4 && (kind === 'linked' || (x.t.x === true && [...x.t.t].length >= 6))));
  for (const [seq, kind] of seqs) {
    for (let i = 0; i < seq.length; i++) {
      const w = seq[i]!;
      if (w.cleared) continue;
      const take = (x: Ready) => {
        if (kind === 'text' && x.negatable && negated(seq, i)) return;
        hits.set(x, hidden(x.t.t));
      };
      for (const f of w.forms) {
        for (const x of BY_FIRST.get(firstOf(f.s)) ?? []) if (fits(x, f, kind) && isWord(f.s, x.t.t, x.sx)) take(x);
        if (kind === 'text' && f.min < 4) for (const x of HOLDING) if (fits(x, f, kind) && holds(f.s, x.t.t)) take(x);
        if (f.s.includes('*')) for (const x of BY_LENGTH.get([...f.s].length) ?? []) if (fits(x, f, kind) && starred(f.s, x.t.t)) take(x);
      }
    }
  }
}

/** Whether `w` may be one of `options` (null: any word) in a term of severity `s`. */
function wordMay(w: Word, options: readonly string[] | null, s: number): boolean {
  if (w.cleared) return false;
  for (const f of w.forms) {
    if (f.min > s) continue;
    if (options === null || options.some((o) => isWord(f.s, o, SUFFIXES) || starred(f.s, o))) return true;
  }
  return false;
}

/** A phrase of `r`'s, as it was found there, or null. */
function phraseFound(r: Read, x: Ready): string | null {
  const s = x.t.s;
  const pattern = x.pattern!;
  const seqs: [Word[], boolean][] = [[r.tokens, x.negatable]];
  if (r.alt) seqs.push([r.alt, x.negatable]);
  if (s >= 4) seqs.push([r.linked, false]);
  const firsts = x.firsts;
  const starts = (w: Word) => {
    if (!firsts) return true;
    for (const f of w.forms) if (f.min <= s && (firsts.has(f.s[0]!) || firsts.has(firstOf(f.s)) || f.s.includes('*'))) return true;
    return false;
  };
  for (const [seq, neg] of seqs) {
    for (let i = 0; i + pattern.length <= seq.length; i++) {
      if (!starts(seq[i]!)) continue;
      let all = true;
      for (let k = 0; k < pattern.length && all; k++) all = wordMay(seq[i + k]!, pattern[k]!, s);
      if (!all) continue;
      if (neg && negated(seq, i)) continue;
      return seq
        .slice(i, i + pattern.length)
        .map((w) => w.forms[0]!.s)
        .join(' ');
    }
  }
  if (s < 3) return null;
  for (const [seq, neg] of seqs) {
    for (let i = 0; i < seq.length; i++) {
      const w = seq[i]!;
      if (w.cleared) continue;
      for (const f of w.forms) {
        if (f.min > s || f.s.length < GLUED_PHRASE || (x.firsts && !x.firsts.has(firstOf(f.s)))) continue;
        if (gluedPhrase([...f.s], x, false) && !(neg && negated(seq, i))) return f.s;
      }
    }
  }
  return null;
}

/** The middle letters of a word hidden: "n****r". */
function hidden(word: string): string {
  const c = [...word];
  return c.length <= 2 ? word : c[0] + '*'.repeat(c.length - 2) + c[c.length - 1];
}

/** One of a space's own words or phrases, read as a message's are. */
function ownFound(r: Read, phrase: string): string | null {
  const w = read(phrase).tokens.map((x) => x.forms[0]!.s);
  if (w.length === 0) return null;
  const seqs = r.alt ? [r.tokens, r.alt] : [r.tokens];
  if (w.length === 1) return seqs.some((seq) => seq.some((x) => x.forms.some((f) => isWord(f.s, w[0]!, SUFFIXES)))) ? hidden(w[0]!) : null;
  for (const seq of seqs) {
    for (let i = 0; i + w.length <= seq.length; i++) {
      if (w.every((p, k) => seq[i + k]!.forms.some((f) => isWord(f.s, p, [])))) return w.join(' ');
    }
  }
  return null;
}

/** What becomes of `text` under `rules` (the default's where none are given). */
export function automodCheck(text: string, rules: AutomodRules = AUTOMOD_DEFAULT): AutomodVerdict {
  if (rules.level === 'off') return { action: 'allow', severity: 0, reasons: [] };
  const v = checked(read(text), rules);
  // A right-to-left override shows what follows it the other way round: read so too, and the harder verdict holds.
  if (!text.includes('\u202e')) return v;
  const w = checked(read(text, true), rules);
  return ACTIONS.indexOf(w.action) > ACTIONS.indexOf(v.action) || (w.action === v.action && w.severity > v.severity) ? w : v;
}

function checked(r: Read, rules: AutomodRules): AutomodVerdict {
  const plain = r.tokens.map((w) => w.forms[0]!.s);
  const reasons: AutomodReason[] = [];
  const add = (category: string, severity: number, match: string) => {
    if (severity > 0) reasons.push({ category: category as AutomodCategory, severity, match });
  };
  const hits = new Map<Ready, string>();
  wordsFound(r, hits);
  for (const x of PHRASES) {
    const m = phraseFound(r, x);
    if (m !== null) hits.set(x, m);
  }
  for (const x of READY) {
    const m = hits.get(x);
    if (m !== undefined) add(x.t.c, x.t.s, m);
  }
  for (const combo of LEXICON.combos as readonly { all: readonly (readonly string[])[]; none?: readonly (readonly string[])[]; c: string; s: number }[]) {
    const any = (group: readonly string[]) => plain.some((tok) => group.some((w) => isWord(tok, w, SUFFIXES)));
    if (combo.all.every(any) && !(combo.none ?? []).some(any)) add(combo.c, combo.s, 'scam');
  }
  const limits = LEXICON.limits;
  if (r.links >= limits.links) add('spam', 2, 'links');
  if (r.mentions >= limits.mentions) add('spam', 3, 'mentions');
  const seen = new Map<string, number>();
  for (const tok of plain) if ([...tok].length >= 2) seen.set(tok, (seen.get(tok) ?? 0) + 1);
  if ([...seen.values()].some((n) => n >= limits.repeat)) add('spam', 2, 'repeat');
  for (const [words, severity] of [[rules.hold, 3], [rules.block, 4]] as const) {
    for (const w of words) {
      const m = ownFound(r, w);
      if (m !== null) add('custom', severity, m);
    }
  }
  // Abuse aimed at someone ("you", "ur", an @mention) weighs one more, up to held.
  if (r.mentions > 0 || plain.some((t) => YOU.has(t))) {
    for (const x of reasons) if (x.category === 'harassment') x.severity = Math.max(x.severity, Math.min(x.severity + 1, 3));
  }
  reasons.sort((a, b) => b.severity - a.severity);
  const severity = reasons[0]?.severity ?? 0;
  // Each thing found is weighed by its kind's own setting where the owner chose one, else by the level; the
  // message goes the hardest way any of them does.
  const lv = LEXICON.levels[rules.level];
  let action: AutomodAction = 'allow';
  for (const x of reasons) {
    const a = rules.kinds?.[x.category] ?? (x.severity >= lv.block ? 'block' : x.severity >= lv.hold ? 'hold' : 'allow');
    if (ACTIONS.indexOf(a) > ACTIONS.indexOf(action)) action = a;
  }
  return { action, severity, reasons };
}

/** Whether `name` is one to show under `rules` (the default's where none are given). */
export function automodCheckName(name: string, rules: AutomodRules = AUTOMOD_DEFAULT): AutomodNameVerdict {
  const fine: AutomodNameVerdict = { ok: true, category: null, match: null };
  if (rules.level === 'off' || !rules.names) return fine;
  const v = nameChecked(read(name), rules);
  return v.ok && name.includes('\u202e') ? nameChecked(read(name, true), rules) : v;
}

/** `form` holds `term` with some of its letters starred out. */
function starredInside(form: string, term: string): boolean {
  if (!form.includes('*')) return false;
  const f = [...form];
  const n = [...term].length;
  for (let i = 0; i + n <= f.length; i++) if (starred(f.slice(i, i + n).join(''), term)) return true;
  return false;
}

function nameChecked(r: Read, rules: AutomodRules): AutomodNameVerdict {
  const fine: AutomodNameVerdict = { ok: true, category: null, match: null };
  if (r.tokens.length === 0) return fine;
  // The name's words each way they read, and all of them run together.
  const forms: Form[] = [];
  const addForm = (s: string, min: number) => {
    if (s && !forms.some((f) => f.s === s && f.min <= min)) forms.push({ s, min });
  };
  // A word an allowed phrase cleared ("maine coon") is left out, as in a message.
  for (const w of [...r.tokens, ...(r.alt ?? []), ...r.linked]) if (!w.cleared) for (const f of w.forms) addForm(f.s, f.min);
  const kept = r.tokens.filter((w) => !w.cleared);
  addForm(kept.map((w) => w.forms[0]!.s).join(''), 1);
  const alternate = kept.map((w) => (w.forms.find((f) => f.min <= 1 && f !== w.forms[0]) ?? w.forms[0]!).s).join('');
  addForm(alternate, 1);
  addForm(restoreVowels(alternate), 3);
  addForm(kept.map((w) => (w.forms.find((f) => f.min === 3) ?? w.forms[0]!).s).join(''), 3);
  const firsts = new Set(forms.map((f) => firstOf(f.s)));
  const starry = forms.some((f) => f.s.includes('*'));
  const chars = forms.map((f) => [...f.s]);
  const hit = (x: Ready): boolean => {
    const s = Math.max(x.t.s, 1);
    if (x.t.n === 'sub' && [...x.flat].length >= 4) {
      return forms.some((f) => f.min <= s && (f.min < 4 ? holds(f.s, x.flat) || (x.t.s >= 3 && starredInside(f.s, x.flat)) : isWord(f.s, x.flat, x.sx)));
    }
    if (!firsts.has(firstOf(x.flat)) && !starry) return false;
    return forms.some((f) => f.min <= s && (isWord(f.s, x.flat, x.sx) || (x.t.s >= 3 && starred(f.s, x.flat))));
  };
  for (const x of READY) {
    const t = x.t;
    if (rules.kinds?.[t.c as AutomodCategory] === 'allow') continue;
    if (t.n && !t.t.includes('{') && hit(x)) return { ok: false, category: t.c as AutomodCategory, match: hidden(x.flat) };
    if (t.s >= 4 && x.pattern) {
      const i = forms.findIndex((f, k) => f.min <= t.s && gluedPhrase(chars[k]!, x, true));
      if (i >= 0) return { ok: false, category: t.c as AutomodCategory, match: hidden(forms[i]!.s) };
    }
  }
  for (const w of rules.block) {
    const flat = read(w).tokens.map((x) => x.forms[0]!.s).join('');
    if (flat && forms.some((f) => holds(f.s, flat))) return { ok: false, category: 'custom', match: hidden(flat) };
  }
  return fine;
}

/** What a name not fit to show is shown as: "Member" and the first four letters of the id. */
export function automodStandIn(id: string): string {
  return `Member ${id.slice(0, 4)}`;
}
