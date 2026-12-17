//! Uplink's automod: whether a message is fine, held for review, or blocked, and whether a name is one to show, worked
//! out the same way on every device and in every Uplink library from the lexicon in `automod/lexicon.json`
//! (`automod/README.md` says how, step by step; `vectors/automod.json` holds every library to it). It is no language
//! model: it reads words, after undoing the usual ways of hiding them (look-alike letters, accents, digits for letters,
//! letters spaced out, letters repeated), and weighs what it finds. Swearing on its own is let through; slurs and hate
//! are blocked; threats, targeted abuse and scams are held for a moderator, who may then let them through.
//!
//! Everything here counts in Unicode code points (`chars()`), never bytes, as the other libraries do.
//!
//! The two signed pieces, kept beside the roster as a space's description is (never in it, since an older build
//! rebuilds a roster's signed bytes from the fields it knows):
//!
//! - [SpaceAutomod]: the space's rules, numbered, signed by its owner or an admin.
//! - [AutomodApproval]: a moderator letting one held message through, signed, so anyone catching a newcomer up can pass
//!   it on (the hub keeps only a room's newest packets).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::crypto::{self, Keys};
use crate::roster::{Perm, Roster};
use crate::text::{self, time_of};

/// How hard the automod looks: off, only the worst blocked, the default, or more held and blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum AutomodLevel {
    Off,
    Relaxed,
    #[default]
    Standard,
    Strict,
}

impl AutomodLevel {
    pub const ALL: [AutomodLevel; 4] = [
        AutomodLevel::Off,
        AutomodLevel::Relaxed,
        AutomodLevel::Standard,
        AutomodLevel::Strict,
    ];

    /// Its word on the wire.
    pub fn wire(self) -> &'static str {
        match self {
            AutomodLevel::Off => "off",
            AutomodLevel::Relaxed => "relaxed",
            AutomodLevel::Standard => "standard",
            AutomodLevel::Strict => "strict",
        }
    }

    pub fn named(s: &str) -> Option<AutomodLevel> {
        AutomodLevel::ALL.into_iter().find(|l| l.wire() == s)
    }
}

/// What becomes of a message: shown, held for a moderator, or not shown at all. Ordered by how hard: block beats hold
/// beats allow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AutomodAction {
    Allow,
    Hold,
    Block,
}

impl AutomodAction {
    pub const ALL: [AutomodAction; 3] = [
        AutomodAction::Allow,
        AutomodAction::Hold,
        AutomodAction::Block,
    ];

    pub fn wire(self) -> &'static str {
        match self {
            AutomodAction::Allow => "allow",
            AutomodAction::Hold => "hold",
            AutomodAction::Block => "block",
        }
    }

    pub fn named(s: &str) -> Option<AutomodAction> {
        AutomodAction::ALL.into_iter().find(|a| a.wire() == s)
    }
}

/// What a local model reviewing held messages may do: nothing, say what it thinks, or let through and take away.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum AutomodAi {
    Off,
    #[default]
    Suggest,
    Act,
}

impl AutomodAi {
    pub const ALL: [AutomodAi; 3] = [AutomodAi::Off, AutomodAi::Suggest, AutomodAi::Act];

    pub fn wire(self) -> &'static str {
        match self {
            AutomodAi::Off => "off",
            AutomodAi::Suggest => "suggest",
            AutomodAi::Act => "act",
        }
    }

    pub fn named(s: &str) -> Option<AutomodAi> {
        AutomodAi::ALL.into_iter().find(|a| a.wire() == s)
    }
}

/// A space's own lists hold this many words each, of up to this many characters.
pub const WORDS_MOST: usize = 200;
pub const WORD_LENGTH: usize = 64;

/// The kinds an owner may set one by one ([AutomodRules::kinds]), in their order on the wire; a space's own words are
/// set by its own lists.
pub const KINDS: [&str; 8] = [
    "slur",
    "hate",
    "threat",
    "selfharm",
    "harassment",
    "sexual",
    "profanity",
    "spam",
];

/// A space's automod as its owner or an admin set it. On unless an owner says otherwise ([AutomodRules::default]):
/// the standard level, names looked at, a local model only suggesting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomodRules {
    pub level: AutomodLevel,
    /// Words or phrases of the space's own that are blocked.
    pub block: Vec<String>,
    /// Words or phrases of the space's own that are held.
    pub hold: Vec<String>,
    /// Whether names are looked at too: one that isn't fit is shown as "Member" and a few letters of the id.
    pub names: bool,
    pub ai: AutomodAi,
    /// What becomes of each kind of message ([KINDS]) where the owner chose otherwise than the level does.
    pub kinds: BTreeMap<String, AutomodAction>,
}

impl AutomodRules {
    /// The default's: standard, no words of the space's own, names looked at, a local model only suggesting.
    pub const DEFAULT: AutomodRules = AutomodRules {
        level: AutomodLevel::Standard,
        block: Vec::new(),
        hold: Vec::new(),
        names: true,
        ai: AutomodAi::Suggest,
        kinds: BTreeMap::new(),
    };

    /// On the wire: `{l, b, h, n, ai}`, in that order, then `cat` (each kind set, in [KINDS]' order) where any is.
    pub fn to_json(&self) -> Value {
        let mut j = json!({
            "l": self.level.wire(),
            "b": self.block,
            "h": self.hold,
            "n": self.names,
            "ai": self.ai.wire(),
        });
        let cat: Map<String, Value> = KINDS
            .iter()
            .filter_map(|k| self.kinds.get(*k).map(|a| (k.to_string(), a.wire().into())))
            .collect();
        if !cat.is_empty() {
            j["cat"] = Value::Object(cat);
        }
        j
    }

    /// These rules with `kind` ([KINDS]) set to `action`, or back to the level's way where `action` is `None`.
    pub fn with_kind(mut self, kind: &str, action: Option<AutomodAction>) -> AutomodRules {
        match action {
            Some(a) if KINDS.contains(&kind) => {
                self.kinds.insert(kind.into(), a);
            }
            Some(_) => {}
            None => {
                self.kinds.remove(kind);
            }
        }
        self
    }

    /// From the wire; what is missing or not understood is the default's. The space's own words are trimmed, empty
    /// ones left out, each cut to [WORD_LENGTH] characters, and only the first [WORDS_MOST] kept. Of `cat`, only the
    /// kinds in [KINDS] set to an action are kept.
    pub fn from_json(j: &Value) -> AutomodRules {
        let empty = Map::new();
        let o = j.as_object().unwrap_or(&empty);
        let words = |v: Option<&Value>| -> Vec<String> {
            v.and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .filter(|w| !js_trim(w).is_empty())
                        .map(|w| js_trim(w).chars().take(WORD_LENGTH).collect())
                        .take(WORDS_MOST)
                        .collect()
                })
                .unwrap_or_default()
        };
        AutomodRules {
            level: o
                .get("l")
                .and_then(Value::as_str)
                .and_then(AutomodLevel::named)
                .unwrap_or(AutomodRules::DEFAULT.level),
            block: words(o.get("b")),
            hold: words(o.get("h")),
            names: o
                .get("n")
                .and_then(Value::as_bool)
                .unwrap_or(AutomodRules::DEFAULT.names),
            ai: o
                .get("ai")
                .and_then(Value::as_str)
                .and_then(AutomodAi::named)
                .unwrap_or(AutomodRules::DEFAULT.ai),
            kinds: o
                .get("cat")
                .and_then(Value::as_object)
                .map(|cat| {
                    KINDS
                        .iter()
                        .filter_map(|k| {
                            let a = cat.get(*k)?.as_str().and_then(AutomodAction::named)?;
                            Some((k.to_string(), a))
                        })
                        .collect()
                })
                .unwrap_or_default(),
        }
    }
}

impl Default for AutomodRules {
    fn default() -> Self {
        AutomodRules::DEFAULT
    }
}

/// The default rules, to lend where a space has none of its own yet.
pub(crate) static DEFAULT_RULES: AutomodRules = AutomodRules::DEFAULT;

/// One thing found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomodReason {
    /// `slur`, `hate`, `threat`, `selfharm`, `harassment`, `sexual`, `profanity`, `spam` or `custom` (the lexicon's).
    /// `moderator` where a moderator hid the message for review ([crate::chat::SpaceChat::hide]).
    pub category: String,
    /// 1 to 4.
    pub severity: u8,
    /// The word found with its middle letters hidden (`n****r`), or the phrase as written.
    pub matched: String,
}

/// What becomes of a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub action: AutomodAction,
    /// 0 to 4: the worst found.
    pub severity: u8,
    /// The worst first.
    pub reasons: Vec<AutomodReason>,
}

/// Whether a name is one to show, and if not, why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameVerdict {
    pub ok: bool,
    pub category: Option<String>,
    pub matched: Option<String>,
}

// --- the lexicon -------------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct Cut {
    hold: i64,
    block: i64,
}

#[derive(Deserialize)]
struct Limits {
    links: usize,
    mentions: usize,
    repeat: usize,
}

#[derive(Deserialize)]
struct Term {
    t: String,
    c: String,
    s: i64,
    #[serde(default)]
    x: bool,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    sx: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Combo {
    all: Vec<Vec<String>>,
    #[serde(default)]
    none: Vec<Vec<String>>,
    c: String,
    s: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    levels: HashMap<String, Cut>,
    hiders: String,
    symbols: String,
    apart: String,
    leet: HashMap<String, String>,
    leet2: HashMap<String, String>,
    respell: Vec<(String, String)>,
    loose: HashMap<String, String>,
    homoglyphs: HashMap<String, String>,
    suffixes: Vec<String>,
    you: Vec<String>,
    allow: Vec<String>,
    allow_phrases: Vec<String>,
    negations: Vec<String>,
    negatable: Vec<String>,
    limits: Limits,
    sets: HashMap<String, Vec<String>>,
    terms: Vec<Term>,
    combos: Vec<Combo>,
    fold: HashMap<String, String>,
    drop: Vec<(u32, u32)>,
    breaks: Vec<(u32, u32)>,
}

/// A letter and how many times it comes in a row.
type Run = (char, u32);

/// `s`'s letters, each with how many times it comes in a row.
fn runs_of(s: &str) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::with_capacity(s.len());
    for c in s.chars() {
        match out.last_mut() {
            Some(last) if last.0 == c => last.1 += 1,
            _ => out.push((c, 1)),
        }
    }
    out
}

/// A word a phrase's word may be, made ready to look for.
struct Choice {
    runs: Vec<Run>,
    chars: Vec<char>,
}

impl Choice {
    fn of(s: &str) -> Choice {
        Choice {
            runs: runs_of(s),
            chars: s.chars().collect(),
        }
    }
}

/// The words a phrase's word may be, in order of their first characters (which is which matters nowhere: any one
/// will do), so those starting with a given one are found at once.
struct Options(Vec<Choice>, Heads);

impl Options {
    fn of(mut cs: Vec<Choice>) -> Options {
        cs.sort_by_key(|c| c.chars.first().copied());
        let mut heads = Heads::default();
        cs.iter()
            .filter_map(|c| c.chars.first())
            .for_each(|&c| heads.add(c));
        Options(cs, heads)
    }

    /// Those starting with `c`.
    fn starting(&self, c: char) -> &[Choice] {
        if !self.1.has(c) {
            return &[];
        }
        let lo = self.0.partition_point(|o| o.chars.first() < Some(&c));
        let hi = self.0.partition_point(|o| o.chars.first() <= Some(&c));
        &self.0[lo..hi]
    }
}

/// A set of characters: ASCII ones as bits, the rest listed.
#[derive(Default)]
struct Heads {
    ascii: u128,
    other: Vec<char>,
}

impl Heads {
    fn add(&mut self, c: char) {
        if c.is_ascii() {
            self.ascii |= 1 << c as u32;
        } else if !self.other.contains(&c) {
            self.other.push(c);
        }
    }

    fn has(&self, c: char) -> bool {
        if c.is_ascii() {
            self.ascii & (1 << c as u32) != 0
        } else {
            self.other.contains(&c)
        }
    }
}

/// A term made ready to look for.
struct Ready {
    t: String,
    c: String,
    s: i64,
    x: bool,
    /// How names are looked at for it (`sub`, `word`), where at all.
    n: Option<String>,
    /// The suffixes it may take: the lexicon's, then its own.
    sx: Vec<String>,
    runs: Vec<Run>,
    chars: Vec<char>,
    /// The term with its spaces taken out, as names are looked at.
    flat: String,
    flat_runs: Vec<Run>,
    flat_chars: Vec<char>,
    /// A phrase's words, each the words it may be (`None`: any one); `None` for a word.
    pattern: Option<Vec<Option<Options>>>,
    /// A phrase with no `*`: it may be found run together.
    glues: bool,
    /// The characters a phrase's first word may start with (`None`: any).
    firsts: Option<Heads>,
    negatable: bool,
}

/// A combo's groups of words, made ready.
struct ComboReady {
    all: Vec<Vec<Vec<Run>>>,
    none: Vec<Vec<Vec<Run>>>,
    c: String,
    s: i64,
}

struct Lexicon {
    levels: HashMap<String, Cut>,
    hiders: Vec<char>,
    symbols: Vec<char>,
    apart: Vec<char>,
    leet: HashMap<char, String>,
    leet2: HashMap<char, String>,
    respell: Vec<(String, String)>,
    loose: HashMap<char, String>,
    homoglyphs: HashMap<char, String>,
    fold: HashMap<char, String>,
    drop: Vec<(u32, u32)>,
    breaks: Vec<(u32, u32)>,
    /// No ASCII character is dropped or folded: each is only lowered (A–Z).
    ascii_plain: bool,
    /// Which ASCII characters a chunk is made of.
    ascii_token: [bool; 128],
    suffixes: Vec<String>,
    you: HashSet<String>,
    allow: HashSet<String>,
    allow_phrases: Vec<Vec<String>>,
    negations: Vec<Vec<String>>,
    limits: Limits,
    /// The terms, in the lexicon's order.
    ready: Vec<Ready>,
    /// One-word terms (severity above 0) by their first character, and by their length (severity 3 or more, for
    /// starred words); those found inside words; the phrases. Each in the lexicon's order.
    by_first: HashMap<char, Vec<usize>>,
    by_length: HashMap<usize, Vec<usize>>,
    holding: Vec<usize>,
    phrases: Vec<usize>,
    combos: Vec<ComboReady>,
}

/// A table keyed by single characters: a key of more than one could never be looked up, as in the other libraries.
fn by_char(m: HashMap<String, String>) -> HashMap<char, String> {
    m.into_iter()
        .filter_map(|(k, v)| {
            let mut cs = k.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) => Some((c, v)),
                _ => None,
            }
        })
        .collect()
}

fn lexicon() -> &'static Lexicon {
    static LEXICON: OnceLock<Lexicon> = OnceLock::new();
    LEXICON.get_or_init(|| {
        let src: Source = serde_json::from_str(include_str!("automod_lexicon.json"))
            .expect("the automod's lexicon is written by automod/build.mjs");
        let fold = by_char(src.fold);
        let symbols: Vec<char> = src.symbols.chars().collect();
        let hiders: Vec<char> = src.hiders.chars().collect();
        let ascii_plain = (0u32..128).all(|cp| {
            let c = char::from_u32(cp).unwrap_or('\0');
            !within(cp, &src.drop) && !fold.contains_key(&c)
        });
        let mut ascii_token = [false; 128];
        for (cp, t) in ascii_token.iter_mut().enumerate() {
            let c = cp as u8 as char;
            *t = c.is_ascii_lowercase()
                || c.is_ascii_digit()
                || symbols.contains(&c)
                || hiders.contains(&c);
        }
        let sets = src.sets;
        let choices = |p: &str| -> Options {
            Options::of(if p.starts_with('{') && p.ends_with('}') {
                sets.get(&p[1..p.len() - 1])
                    .map(|ws| ws.iter().map(|w| Choice::of(w)).collect())
                    .unwrap_or_default()
            } else {
                p.split('|').map(Choice::of).collect()
            })
        };
        let negatable: HashSet<String> = src.negatable.into_iter().collect();
        let ready: Vec<Ready> = src
            .terms
            .into_iter()
            .map(|t| {
                let pattern: Option<Vec<Option<Options>>> = t.t.contains(' ').then(|| {
                    t.t.split(' ')
                        .map(|p| (p != "*").then(|| choices(p)))
                        .collect()
                });
                let firsts = pattern.as_ref().and_then(|p| p[0].as_ref()).map(|ws| {
                    let mut fs = Heads::default();
                    ws.0.iter()
                        .filter_map(|w| w.chars.first())
                        .for_each(|&c| fs.add(c));
                    fs
                });
                let glues = pattern
                    .as_ref()
                    .is_some_and(|p| p.iter().all(Option::is_some));
                let mut sx = src.suffixes.clone();
                sx.extend(t.sx.iter().flatten().cloned());
                let flat: String = t.t.split(' ').collect();
                Ready {
                    runs: runs_of(&t.t),
                    chars: t.t.chars().collect(),
                    flat_runs: runs_of(&flat),
                    flat_chars: flat.chars().collect(),
                    flat,
                    pattern,
                    glues,
                    firsts,
                    negatable: negatable.contains(&t.c),
                    sx,
                    n: t.n.filter(|n| !n.is_empty()),
                    x: t.x,
                    s: t.s,
                    c: t.c,
                    t: t.t,
                }
            })
            .collect();
        let mut by_first: HashMap<char, Vec<usize>> = HashMap::new();
        let mut by_length: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, x) in ready.iter().enumerate() {
            if x.pattern.is_some() || x.s <= 0 {
                continue;
            }
            let Some(&f) = x.chars.first() else { continue };
            by_first.entry(f).or_default().push(i);
            if x.s >= 3 {
                by_length.entry(x.chars.len()).or_default().push(i);
            }
        }
        let holding = (0..ready.len())
            .filter(|&i| ready[i].pattern.is_none() && ready[i].x && ready[i].s > 0)
            .collect();
        let phrases = (0..ready.len())
            .filter(|&i| ready[i].pattern.is_some() && ready[i].s > 0)
            .collect();
        let groups = |gs: &[Vec<String>]| -> Vec<Vec<Vec<Run>>> {
            gs.iter()
                .map(|g| g.iter().map(|w| runs_of(w)).collect())
                .collect()
        };
        let combos = src
            .combos
            .iter()
            .map(|c| ComboReady {
                all: groups(&c.all),
                none: groups(&c.none),
                c: c.c.clone(),
                s: c.s,
            })
            .collect();
        let words = |ps: Vec<String>| -> Vec<Vec<String>> {
            ps.iter()
                .map(|p| p.split(' ').map(String::from).collect())
                .collect()
        };
        Lexicon {
            levels: src.levels,
            apart: src.apart.chars().collect(),
            leet: by_char(src.leet),
            leet2: by_char(src.leet2),
            respell: src.respell,
            loose: by_char(src.loose),
            homoglyphs: by_char(src.homoglyphs),
            fold,
            drop: src.drop,
            breaks: src.breaks,
            ascii_plain,
            ascii_token,
            hiders,
            symbols,
            suffixes: src.suffixes,
            you: src.you.into_iter().collect(),
            allow: src.allow.into_iter().collect(),
            allow_phrases: words(src.allow_phrases),
            negations: words(src.negations),
            limits: src.limits,
            ready,
            by_first,
            by_length,
            holding,
            phrases,
            combos,
        }
    })
}

// --- reading the words -------------------------------------------------------------------------------------------

/// Whether `cp` is in one of `ranges` (in order, not overlapping).
fn within(cp: u32, ranges: &[(u32, u32)]) -> bool {
    let i = ranges.partition_point(|&(_, b)| b < cp);
    ranges.get(i).is_some_and(|&(a, _)| a <= cp)
}

/// Lower case for A–Z, Cyrillic and Greek capitals only: nothing else is lowered.
fn lower(c: char) -> char {
    let cp = c as u32;
    let l = if (0x41..=0x5a).contains(&cp) || (0x410..=0x42f).contains(&cp) {
        cp + 0x20
    } else if (0x400..=0x40f).contains(&cp) {
        cp + 0x50
    } else if (0x391..=0x3a9).contains(&cp) && cp != 0x3a2 {
        cp + 0x20
    } else {
        cp
    };
    char::from_u32(l).unwrap_or(c)
}

/// What a right-to-left override shows: what follows it, up to a pop or a new line, the other way round.
fn unreversed(text: &str) -> String {
    let cps: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < cps.len() {
        if cps[i] != '\u{202e}' {
            out.push(cps[i]);
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < cps.len() && cps[j] != '\u{202c}' && cps[j] != '\n' {
            j += 1;
        }
        out.extend(cps[i + 1..j].iter().rev());
        i = j;
    }
    out
}

/// Each character as it is compared: dropped ones gone, the rest folded, Latin letters in lower case.
fn mapped(text: &str, reversed: bool) -> String {
    let lex = lexicon();
    let turned;
    let text = if reversed && text.contains('\u{202e}') {
        turned = unreversed(text);
        turned.as_str()
    } else {
        text
    };
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if lex.ascii_plain && ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
            continue;
        }
        if within(ch as u32, &lex.drop) {
            continue;
        }
        match lex.fold.get(&ch) {
            Some(f) => out.push_str(f),
            None => out.push(ch.to_ascii_lowercase()),
        }
    }
    out
}

/// Each web address as the one word `httplink`, and the addresses. One starts a word and ends where ASCII does.
fn links_out(s: &str) -> (String, Vec<String>) {
    let mut text = String::with_capacity(s.len() + 8);
    let mut links: Vec<String> = vec![];
    let mut after_word = false;
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if !after_word
            && (rest.starts_with("http://")
                || rest.starts_with("https://")
                || rest.starts_with("www."))
        {
            let end = rest
                .bytes()
                .position(|b| !(0x21..=0x7e).contains(&b))
                .unwrap_or(rest.len());
            links.push(rest[..end].to_string());
            text.push_str(" httplink ");
            after_word = rest.as_bytes()[end - 1].is_ascii_lowercase()
                || rest.as_bytes()[end - 1].is_ascii_digit();
            i += end;
        } else {
            let c = rest.chars().next().unwrap_or('\0');
            text.push(c);
            after_word = c.is_ascii_lowercase() || c.is_ascii_digit();
            i += c.len_utf8();
        }
    }
    (text, links)
}

fn token_char(c: char) -> bool {
    let lex = lexicon();
    if c.is_ascii() {
        return lex.ascii_token[c as usize];
    }
    if lex.symbols.contains(&c) || lex.hiders.contains(&c) {
        return true;
    }
    c as u32 >= 0xc0 && !within(c as u32, &lex.breaks)
}

/// One reading of a word, looked for only among terms of severity `min` or more.
#[derive(Clone)]
struct Form {
    s: String,
    min: i64,
    runs: Vec<Run>,
    /// In the lexicon's `allow`: never a term.
    allowed: bool,
    /// Holds a `*`.
    starry: bool,
}

impl Form {
    fn new(s: String, min: i64) -> Form {
        Form {
            runs: runs_of(&s),
            allowed: lexicon().allow.contains(&s),
            starry: s.contains('*'),
            s,
            min,
        }
    }

    fn first(&self) -> Option<char> {
        self.runs.first().map(|r| r.0)
    }
}

/// A word as the automod reads it: each way it may be read, the likeliest first.
struct Word {
    forms: Vec<Form>,
    /// Within one of the lexicon's allowed phrases ("maine coon"): looked for in no term.
    cleared: bool,
    /// For a severity `s` up to 4 (`heads[s]`): the ASCII characters its forms of `min` at most `s` start with, as
    /// bits, and whether one of them holds a `*`; `wide` where a form starts with one past ASCII (then these say
    /// nothing).
    heads: [u128; 5],
    star: [bool; 5],
    wide: bool,
}

impl Word {
    fn with_digits(&self) -> Option<&str> {
        self.forms
            .iter()
            .find(|f| f.s.bytes().any(|b| b.is_ascii_digit()))
            .map(|f| f.s.as_str())
    }

    fn new(forms: Vec<Form>) -> Word {
        let mut heads = [0u128; 5];
        let mut star = [false; 5];
        let mut wide = false;
        for f in &forms {
            let first = f.first();
            wide |= first.is_some_and(|c| !c.is_ascii());
            for k in 0..5 {
                if f.min <= k as i64 {
                    if let Some(c) = first.filter(char::is_ascii) {
                        heads[k] |= 1 << c as u32;
                    }
                    star[k] |= f.starry;
                }
            }
        }
        Word {
            forms,
            cleared: false,
            heads,
            star,
            wide,
        }
    }

    /// Whether one of its forms of `min` at most `s` starts with one of `firsts` or holds a `*`.
    fn may_start(&self, firsts: &Heads, s: i64) -> bool {
        if !self.wide {
            let k = s.clamp(0, 4) as usize;
            return self.heads[k] & firsts.ascii != 0 || self.star[k];
        }
        self.forms
            .iter()
            .any(|f| f.min <= s && (f.first().is_some_and(|c| firsts.has(c)) || f.starry))
    }
}

fn lookalike(c: char) -> Option<&'static String> {
    let h = &lexicon().homoglyphs;
    h.get(&c).or_else(|| h.get(&lower(c)))
}

/// A character of a word of Latin letters, look-alikes, digits and symbols as the letter it shows.
fn latin_char(c: char, leet2: bool, out: &mut String) {
    let lex = lexicon();
    let r = if leet2 { lex.leet2.get(&c) } else { None };
    match r.or_else(|| lookalike(c)).or_else(|| lex.leet.get(&c)) {
        Some(r) => out.push_str(r),
        None => out.push(lower(c)),
    }
}

/// A word of Latin letters, look-alikes, digits and symbols as the letters it shows.
fn latin(s: &str, leet2: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        latin_char(c, leet2, &mut out);
    }
    out
}

fn respell(mut s: String) -> String {
    for (from, to) in &lexicon().respell {
        if s.contains(from.as_str()) {
            s = s.replace(from.as_str(), to);
        }
    }
    s
}

/// Only restore digits in long, unambiguous slurs, with the first letter and at least three letters shown.
/// Keep the surrounding text so the usual allow list, substring and whole-word rules still apply.
fn restore_vowels(token: &str) -> Option<String> {
    if token.len() < 6 || !token.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let lex = lexicon();
    let tr = runs_of(&respell(token.to_owned()));
    let mut restored = None;
    let mut matched = Vec::new();
    for &xi in &lex.holding {
        let x = &lex.ready[xi];
        if x.c != "slur" || x.s != 4 || x.chars.len() < 6 {
            continue;
        }
        let mr = &x.runs;
        'start: for (i, window) in tr.windows(mr.len()).enumerate() {
            if window[0].0 != mr[0].0 {
                continue;
            }
            matched.clear();
            let mut shown = 0;
            let mut masked = false;
            for &(letter, mut need) in mr {
                // A double letter may span two runs, as in "g9".
                while need > 0 {
                    let Some(&(c, count)) = tr.get(i + matched.len()) else {
                        continue 'start;
                    };
                    if c == letter {
                        shown += count.min(need);
                    } else if !c.is_ascii_digit() {
                        continue 'start;
                    } else if !lex.leet.get(&c).is_some_and(|s| s.chars().eq([letter])) {
                        if !"aeiou".contains(letter) {
                            continue 'start;
                        }
                        masked = true;
                    }
                    matched.push(letter);
                    need = need.saturating_sub(count);
                }
            }
            if !masked || shown < 3 {
                continue;
            }
            let out = restored.get_or_insert_with(|| tr.clone());
            for (r, &c) in out[i..].iter_mut().zip(&matched) {
                r.0 = c;
            }
        }
    }
    restored.map(|rs| {
        rs.into_iter()
            .flat_map(|(c, n)| std::iter::repeat_n(c, n as usize))
            .collect()
    })
}

/// Letters set apart by one symbol each ("n*i*g*g*a"): the letters, or `None`.
fn apart_of(s: &str) -> Option<String> {
    let apart = &lexicon().apart;
    if !s.chars().nth(1).is_some_and(|c| apart.contains(&c)) {
        return None;
    }
    let c: Vec<char> = s.chars().collect();
    if c.len() < 5 || c.len().is_multiple_of(2) || !apart.contains(&c[1]) {
        return None;
    }
    let mut out = String::with_capacity(s.len());
    for (i, &ch) in c.iter().enumerate() {
        if i % 2 == 1 {
            if ch != c[1] {
                return None;
            }
        } else if apart.contains(&ch) {
            return None;
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

/// The readings of a piece of text between spaces and hidden letters: with its markup (`**`, `||`) gone and the stars
/// and bars at its ends trimmed, the likeliest; then with only stars trimmed, and as written, for a bar may be an l and
/// a star a hidden letter ("hei|", "*ll").
fn word(raw: &str, min: i64) -> Option<Word> {
    let lex = lexicon();
    let mut forms: Vec<Form> = vec![];
    let mut add = |t: String, m: i64| {
        let m = m.max(min);
        if !t.is_empty() && !forms.iter().any(|f| f.s == t && f.min <= m) {
            forms.push(Form::new(t, m));
        }
    };
    let unmarked: Cow<str> = if raw.contains("**") || raw.contains("||") {
        Cow::Owned(raw.replace("**", "").replace("||", ""))
    } else {
        Cow::Borrowed(raw)
    };
    let variants = [
        unmarked.trim_matches(['*', '|']),
        raw.trim_matches('*'),
        raw,
    ];
    // A variant read already reads the same again: passed over.
    let mut done: Vec<Cow<str>> = Vec::with_capacity(variants.len());
    for v in variants {
        if v.is_empty() {
            continue;
        }
        let s: Cow<str> = apart_of(v).map_or(Cow::Borrowed(v), Cow::Owned);
        if done.contains(&s) {
            continue;
        }
        if s.chars().any(|c| c.is_ascii_lowercase()) {
            let plain = latin(&s, false);
            let mut loose = String::with_capacity(plain.len());
            for c in plain.chars() {
                match lex.loose.get(&c) {
                    Some(r) => loose.push_str(r),
                    None => loose.push(c),
                }
            }
            add(plain, 1);
            if s.chars().any(|c| c.is_ascii_digit()) {
                let mut digits = String::with_capacity(s.len());
                for c in s.chars() {
                    match lookalike(c) {
                        Some(r) => digits.push_str(r),
                        None => digits.push(lower(c)),
                    }
                }
                let restored = restore_vowels(&digits);
                add(digits, 1);
                if let Some(s) = restored {
                    add(s, 3);
                }
            }
            if s.contains('*') {
                add(latin(&s.replace('*', ""), false), 3);
            }
            add(respell(latin(&s, true)), 3);
            add(loose, 4);
        } else {
            let plain: String = s
                .chars()
                .filter(|c| !lex.symbols.contains(c))
                .map(lower)
                .collect();
            let look = !plain.is_empty()
                && !lex.allow.contains(&plain)
                && s.chars().all(|c| lookalike(c).is_some());
            add(plain, 1);
            if look {
                let mut l = String::with_capacity(s.len());
                for c in s.chars() {
                    l.extend(lookalike(c).map(String::as_str));
                }
                add(l, 4);
            }
        }
        done.push(s);
    }
    (!forms.is_empty()).then(|| Word::new(forms))
}

/// A text as the automod reads it: its words, each in `words` and named by its place there, as a word may stand in
/// more than one sequence (and an allowed phrase clears it in each).
struct Read {
    words: Vec<Word>,
    /// Its words, in order.
    tokens: Vec<usize>,
    /// The same, with each word hidden behind marks ("n-gger", "k.i.l.l") one word, and letters written apart
    /// ("n i c e") too; only where that differs.
    alt: Option<Vec<usize>>,
    /// The words of its web addresses.
    linked: Vec<usize>,
    /// Each two words side by side run together ("nig ger"), for the worst words only.
    pairs: Vec<usize>,
    links: usize,
    mentions: usize,
}

/// The sequences of a [Read], as its words.
struct Seqs<'a> {
    tokens: Vec<&'a Word>,
    alt: Option<Vec<&'a Word>>,
    linked: Vec<&'a Word>,
    pairs: Vec<&'a Word>,
}

impl Read {
    fn seqs(&self) -> Seqs<'_> {
        let of = |ids: &[usize]| -> Vec<&Word> { ids.iter().map(|&i| &self.words[i]).collect() };
        Seqs {
            tokens: of(&self.tokens),
            alt: self.alt.as_deref().map(of),
            linked: of(&self.linked),
            pairs: of(&self.pairs),
        }
    }
}

/// A run of one-character pieces in a row ended: three or more are one word of the other sequence, fewer each their
/// own.
fn close(
    run: &mut Vec<(char, usize)>,
    words: &mut Vec<Word>,
    alt: &mut Vec<usize>,
    changed: &mut bool,
) {
    if run.len() >= 3 {
        let mut a = String::new();
        for &(c, _) in run.iter() {
            latin_char(c, false, &mut a);
        }
        let b: String = run.iter().map(|&(c, _)| lower(c)).collect();
        let restored = restore_vowels(&b);
        let mut forms = vec![Form::new(a, 1)];
        if forms[0].s != b {
            forms.push(Form::new(b, 1));
        }
        if let Some(s) = restored.filter(|s| *s != forms[0].s) {
            forms.push(Form::new(s, 3));
        }
        words.push(Word::new(forms));
        alt.push(words.len() - 1);
        *changed = true;
    } else {
        alt.extend(run.iter().map(|&(_, i)| i));
    }
    run.clear();
}

fn read(text: &str, reversed: bool) -> Read {
    let lex = lexicon();
    let (s, links) = links_out(&mapped(text, reversed));
    let hider = |c: char| lex.hiders.contains(&c);
    let mut words: Vec<Word> = vec![];
    let mut tokens: Vec<usize> = vec![];
    let mut alt: Vec<usize> = vec![];
    let mut changed = false;
    let mut run: Vec<(char, usize)> = vec![];
    let mut mentions = 0;
    for chunk in s.split(|c: char| !token_char(c)) {
        let mut c = chunk;
        if c.is_empty() {
            continue;
        }
        if c.starts_with('@') {
            c = c.trim_start_matches('@');
            if c.is_empty() {
                continue;
            }
            mentions += 1;
        }
        let a = c.trim_matches(hider).trim_end_matches('!');
        if a.is_empty() {
            continue;
        }
        let pieces: Vec<&str> = a.split(hider).filter(|p| !p.is_empty()).collect();
        let mut first: Option<usize> = None;
        for (k, p) in pieces.iter().enumerate() {
            if let Some(w) = word(p, 1) {
                words.push(w);
                tokens.push(words.len() - 1);
                if k == 0 {
                    first = Some(words.len() - 1);
                }
            }
        }
        if pieces.len() > 1 {
            close(&mut run, &mut words, &mut alt, &mut changed);
            let glued = word(&pieces.concat(), 3);
            let starred: String = a
                .chars()
                .map(|ch| if hider(ch) { '*' } else { ch })
                .collect();
            let starred = word(&starred, 3);
            let forms: Vec<Form> = glued
                .into_iter()
                .chain(starred)
                .flat_map(|w| w.forms)
                .collect();
            if !forms.is_empty() {
                words.push(Word::new(forms));
                alt.push(words.len() - 1);
            }
            changed = true;
        } else if let Some(i) = first {
            let mut cs = pieces[0].chars();
            let (ch, one) = (cs.next().unwrap_or('\0'), cs.next().is_none());
            if one
                && (lex.leet.contains_key(&ch)
                    || ch.is_ascii_digit()
                    || ch.is_ascii_lowercase()
                    || ch as u32 >= 0xc0)
            {
                run.push((ch, i));
            } else {
                close(&mut run, &mut words, &mut alt, &mut changed);
                alt.push(i);
            }
        }
    }
    close(&mut run, &mut words, &mut alt, &mut changed);
    // The lexicon's allowed phrases: their words are looked for in no term.
    for phrase in &lex.allow_phrases {
        let mut i = 0;
        while i + phrase.len() <= tokens.len() {
            if phrase
                .iter()
                .enumerate()
                .all(|(k, w)| words[tokens[i + k]].forms[0].s == *w)
            {
                for k in 0..phrase.len() {
                    words[tokens[i + k]].cleared = true;
                }
            }
            i += 1;
        }
    }
    let mut linked: Vec<usize> = vec![];
    for l in &links {
        for piece in l.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit())) {
            if piece.is_empty() {
                continue;
            }
            if let Some(w) = word(piece, 4) {
                words.push(w);
                linked.push(words.len() - 1);
            }
        }
    }
    // Each two words side by side, run together.
    let mut pairs: Vec<usize> = vec![];
    let seqs: &[&Vec<usize>] = if changed {
        &[&tokens, &alt]
    } else {
        &[&tokens]
    };
    let mut glued = vec![];
    for seq in seqs {
        for k in seq.windows(2) {
            let (a, b) = (&words[k[0]], &words[k[1]]);
            if a.cleared || b.cleared {
                continue;
            }
            let plain = format!("{}{}", a.forms[0].s, b.forms[0].s);
            let mut forms = vec![Form::new(plain, 4)];
            let (da, db) = (a.with_digits(), b.with_digits());
            if da.is_some() || db.is_some() {
                let kept = format!(
                    "{}{}",
                    da.unwrap_or(&a.forms[0].s),
                    db.unwrap_or(&b.forms[0].s)
                );
                if let Some(s) = restore_vowels(&kept).filter(|s| *s != forms[0].s) {
                    forms.push(Form::new(s, 4));
                }
            }
            glued.push(Word::new(forms));
        }
    }
    pairs.extend(words.len()..words.len() + glued.len());
    words.extend(glued);
    Read {
        words,
        tokens,
        alt: changed.then_some(alt),
        linked,
        pairs,
        links: links.len(),
        mentions,
    }
}

// --- matching ----------------------------------------------------------------------------------------------------

/// `mr`'s runs are `tr`'s from `at`, letter for letter, each at least as long.
fn fits(tr: &[Run], at: usize, mr: &[Run]) -> bool {
    mr.iter()
        .zip(&tr[at..])
        .all(|(&(c, n), &(tc, tn))| tc == c && tn >= n)
}

/// `rest`'s letters, written out, are `s`.
fn spells(rest: &[Run], s: &str) -> bool {
    let mut cs = s.chars();
    for &(c, n) in rest {
        for _ in 0..n {
            if cs.next() != Some(c) {
                return false;
            }
        }
    }
    cs.next().is_none()
}

/// `token` is the term of runs `term`, its letters repeated or not, with nothing after it but one of `suffixes`.
fn is_word(token: &Form, term: &[Run], suffixes: &[String]) -> bool {
    let tr = &token.runs;
    if term.is_empty() || tr.first().map(|r| r.0) != Some(term[0].0) || token.allowed {
        return false;
    }
    if tr.len() < term.len() || !fits(tr, 0, term) {
        return false;
    }
    let rest = &tr[term.len()..];
    rest.is_empty() || suffixes.iter().any(|sx| spells(rest, sx))
}

/// The term of runs `term` is somewhere in `token`, its letters repeated or not.
fn holds(token: &Form, term: &[Run]) -> bool {
    let tr = &token.runs;
    if token.allowed || term.len() > tr.len() {
        return false;
    }
    (0..=tr.len() - term.len()).any(|i| fits(tr, i, term))
}

/// `token` is `term` with some of its letters starred out ("n*gger"), two letters at least showing.
fn starred_chars(token: &[char], term: &[char]) -> bool {
    token.contains(&'*')
        && token.len() == term.len()
        && token.iter().filter(|c| **c != '*').count() >= 2
        && token.iter().zip(term).all(|(a, b)| *a == '*' || a == b)
}

/// `form` (its characters) holds `term` with some of its letters starred out.
fn starred_inside(form: &[char], term: &[char]) -> bool {
    let n = term.len();
    form.contains(&'*')
        && n <= form.len()
        && (0..=form.len() - n).any(|i| starred_chars(&form[i..i + n], term))
}

/// Whether the words just before `at` say the opposite ("don't", "never").
fn negated(seq: &[&Word], at: usize) -> bool {
    lexicon().negations.iter().any(|n| {
        at >= n.len()
            && n.iter()
                .enumerate()
                .all(|(k, w)| seq[at - n.len() + k].forms[0].s == *w)
    })
}

/// The shortest a word run together from a phrase's words is read as that phrase.
const GLUED_PHRASE: usize = 7;

/// `form` (its characters) is the words of a phrase run together ("killyourself"), seven characters at least, with
/// nothing after them but one of its suffixes; or, `inside`, holds them somewhere.
fn glued_phrase(form: &[char], x: &Ready, inside: bool) -> bool {
    let Some(pattern) = x.pattern.as_deref().filter(|_| x.glues) else {
        return false;
    };
    fn go(
        form: &[char],
        words: &[Option<Options>],
        sx: &[String],
        from: usize,
        i: usize,
        inside: bool,
    ) -> bool {
        let Some((first, rest)) = words.split_first() else {
            return i - from >= GLUED_PHRASE
                && (inside
                    || i == form.len()
                    || sx.iter().any(|s| s.chars().eq(form[i..].iter().copied())));
        };
        let (Some(options), Some(&c)) = (first, form.get(i)) else {
            return false;
        };
        options.starting(c).iter().any(|w| {
            let n = w.chars.len();
            i + n <= form.len()
                && form[i..i + n] == w.chars[..]
                && go(form, rest, sx, from, i + n, inside)
        })
    }
    let starts = |c: Option<&char>| {
        x.firsts
            .as_ref()
            .is_none_or(|fs| c.is_some_and(|&c| fs.has(c)))
    };
    if !inside {
        return starts(form.first()) && go(form, pattern, &x.sx, 0, 0, false);
    }
    let mut i = 0;
    while i + GLUED_PHRASE <= form.len() {
        if starts(form.get(i)) && go(form, pattern, &x.sx, i, i, true) {
            return true;
        }
        i += 1;
    }
    false
}

/// How a sequence of words is looked in: a text's own (where a "don't" before takes a find back), or for the worst
/// only.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Linked,
    Pairs,
}

/// Each one-word term found in `q`, by its place in the lexicon (`None`: show it hidden).
fn words_found(q: &Seqs, hits: &mut BTreeMap<usize, Option<String>>) {
    let lex = lexicon();
    let mut seqs: Vec<(&[&Word], Kind)> = vec![(&q.tokens, Kind::Text)];
    if let Some(alt) = &q.alt {
        seqs.push((alt, Kind::Text));
    }
    seqs.push((&q.linked, Kind::Linked));
    seqs.push((&q.pairs, Kind::Pairs));
    let may = |x: &Ready, f: &Form, kind: Kind| {
        f.min <= x.s
            && (kind == Kind::Text
                || (x.s >= 4 && (kind == Kind::Linked || (x.x && x.chars.len() >= 6))))
    };
    for (seq, kind) in seqs {
        for (i, w) in seq.iter().enumerate() {
            if w.cleared {
                continue;
            }
            let take = |xi: usize, hits: &mut BTreeMap<usize, Option<String>>| {
                if kind == Kind::Text && lex.ready[xi].negatable && negated(seq, i) {
                    return;
                }
                hits.insert(xi, None);
            };
            for f in &w.forms {
                for &xi in f
                    .first()
                    .and_then(|c| lex.by_first.get(&c))
                    .into_iter()
                    .flatten()
                {
                    let x = &lex.ready[xi];
                    if !hits.contains_key(&xi) && may(x, f, kind) && is_word(f, &x.runs, &x.sx) {
                        take(xi, hits);
                    }
                }
                if kind == Kind::Text && f.min < 4 {
                    for &xi in &lex.holding {
                        let x = &lex.ready[xi];
                        if !hits.contains_key(&xi) && may(x, f, kind) && holds(f, &x.runs) {
                            take(xi, hits);
                        }
                    }
                }
                if f.starry {
                    let fc: Vec<char> = f.s.chars().collect();
                    for &xi in lex.by_length.get(&fc.len()).into_iter().flatten() {
                        let x = &lex.ready[xi];
                        if !hits.contains_key(&xi)
                            && may(x, f, kind)
                            && starred_chars(&fc, &x.chars)
                        {
                            take(xi, hits);
                        }
                    }
                }
            }
        }
    }
}

/// Whether `w` may be one of `options` (`None`: any word) in a term of severity `s`.
fn word_may(w: &Word, options: Option<&Options>, s: i64) -> bool {
    if w.cleared {
        return false;
    }
    let suffixes = &lexicon().suffixes;
    w.forms.iter().any(|f| {
        f.min <= s
            && options.is_none_or(|os| {
                // Without a `*`, only those starting as it does may be it.
                if f.starry {
                    let fc: Vec<char> = f.s.chars().collect();
                    os.0.iter()
                        .any(|o| is_word(f, &o.runs, suffixes) || starred_chars(&fc, &o.chars))
                } else {
                    f.first().is_some_and(|c| {
                        os.starting(c).iter().any(|o| is_word(f, &o.runs, suffixes))
                    })
                }
            })
    })
}

/// A phrase of `q`'s, as it was found there, or `None`.
fn phrase_found(q: &Seqs, x: &Ready) -> Option<String> {
    let s = x.s;
    let pattern = x.pattern.as_ref()?;
    let none: &[&Word] = &[];
    let seqs = [
        (&q.tokens[..], x.negatable),
        (q.alt.as_deref().unwrap_or(none), x.negatable),
        (if s >= 4 { &q.linked[..] } else { none }, false),
    ];
    let starts = |w: &Word| x.firsts.as_ref().is_none_or(|fs| w.may_start(fs, s));
    for &(seq, neg) in &seqs {
        let mut i = 0;
        while i + pattern.len() <= seq.len() {
            if starts(seq[i])
                && pattern
                    .iter()
                    .enumerate()
                    .all(|(k, p)| word_may(seq[i + k], p.as_ref(), s))
                && !(neg && negated(seq, i))
            {
                let found: Vec<&str> = seq[i..i + pattern.len()]
                    .iter()
                    .map(|w| w.forms[0].s.as_str())
                    .collect();
                return Some(found.join(" "));
            }
            i += 1;
        }
    }
    if s < 3 {
        return None;
    }
    for &(seq, neg) in &seqs {
        for (i, w) in seq.iter().enumerate() {
            if w.cleared {
                continue;
            }
            for f in &w.forms {
                // Fewer bytes than GLUED_PHRASE is fewer characters too: never a phrase run together.
                if f.min > s || f.s.len() < GLUED_PHRASE {
                    continue;
                }
                if let Some(fs) = &x.firsts {
                    if !f.first().is_some_and(|c| fs.has(c)) {
                        continue;
                    }
                }
                let chars: Vec<char> = f.s.chars().collect();
                if glued_phrase(&chars, x, false) && !(neg && negated(seq, i)) {
                    return Some(f.s.clone());
                }
            }
        }
    }
    None
}

/// The middle letters of a word hidden: "n****r".
fn hidden(word: &str) -> String {
    let c: Vec<char> = word.chars().collect();
    if c.len() <= 2 {
        return word.to_string();
    }
    let mut out = String::new();
    out.push(c[0]);
    out.extend(std::iter::repeat_n('*', c.len() - 2));
    out.push(c[c.len() - 1]);
    out
}

/// One of a space's own words or phrases, read as a message's are.
fn own_found(q: &Seqs, phrase: &str) -> Option<String> {
    let lex = lexicon();
    let r = read(phrase, false);
    let w: Vec<&str> = r
        .tokens
        .iter()
        .map(|&i| r.words[i].forms[0].s.as_str())
        .collect();
    if w.is_empty() {
        return None;
    }
    let mut seqs: Vec<&[&Word]> = vec![&q.tokens];
    if let Some(alt) = &q.alt {
        seqs.push(alt);
    }
    if w.len() == 1 {
        let runs = runs_of(w[0]);
        let any = seqs.iter().any(|seq| {
            seq.iter()
                .any(|x| x.forms.iter().any(|f| is_word(f, &runs, &lex.suffixes)))
        });
        return any.then(|| hidden(w[0]));
    }
    let runs: Vec<Vec<Run>> = w.iter().map(|p| runs_of(p)).collect();
    for seq in seqs {
        let mut i = 0;
        while i + w.len() <= seq.len() {
            if runs
                .iter()
                .enumerate()
                .all(|(k, p)| seq[i + k].forms.iter().any(|f| is_word(f, p, &[])))
            {
                return Some(w.join(" "));
            }
            i += 1;
        }
    }
    None
}

fn add(reasons: &mut Vec<AutomodReason>, category: &str, severity: i64, matched: String) {
    if severity > 0 {
        reasons.push(AutomodReason {
            category: category.to_string(),
            severity: severity.min(u8::MAX as i64) as u8,
            matched,
        });
    }
}

/// What becomes of `text` under `rules` ([AutomodRules::default] where a space has none of its own).
pub fn check(text: &str, rules: &AutomodRules) -> Verdict {
    if rules.level == AutomodLevel::Off {
        return Verdict {
            action: AutomodAction::Allow,
            severity: 0,
            reasons: vec![],
        };
    }
    let v = checked(&read(text, false), rules);
    // A right-to-left override shows what follows it the other way round: read so too, and the harder verdict holds.
    if !text.contains('\u{202e}') {
        return v;
    }
    let w = checked(&read(text, true), rules);
    if w.action > v.action || (w.action == v.action && w.severity > v.severity) {
        w
    } else {
        v
    }
}

fn checked(r: &Read, rules: &AutomodRules) -> Verdict {
    let lex = lexicon();
    let q = r.seqs();
    let plain: Vec<&Form> = q.tokens.iter().map(|w| &w.forms[0]).collect();
    let mut reasons: Vec<AutomodReason> = vec![];
    let mut hits: BTreeMap<usize, Option<String>> = BTreeMap::new();
    words_found(&q, &mut hits);
    // A phrase is found only where some word starts as it does (or holds a `*`): what the words start with, at once.
    let mut starts = Heads::default();
    let mut any_star = false;
    let alt = q.alt.as_deref().unwrap_or(&[]);
    for w in q.tokens.iter().chain(alt).chain(&q.linked) {
        for f in &w.forms {
            f.first().into_iter().for_each(|c| starts.add(c));
            any_star |= f.starry;
        }
    }
    for &xi in &lex.phrases {
        let x = &lex.ready[xi];
        let may = any_star
            || x.firsts.as_ref().is_none_or(|fs| {
                fs.ascii & starts.ascii != 0 || fs.other.iter().any(|&c| starts.has(c))
            });
        if !may {
            continue;
        }
        if let Some(m) = phrase_found(&q, x) {
            hits.insert(xi, Some(m));
        }
    }
    // In the lexicon's order.
    for (xi, m) in hits {
        let x = &lex.ready[xi];
        add(&mut reasons, &x.c, x.s, m.unwrap_or_else(|| hidden(&x.t)));
    }
    for combo in &lex.combos {
        let any = |group: &Vec<Vec<Run>>| {
            plain
                .iter()
                .any(|tok| group.iter().any(|w| is_word(tok, w, &lex.suffixes)))
        };
        if combo.all.iter().all(any) && !combo.none.iter().any(any) {
            add(&mut reasons, &combo.c, combo.s, "scam".into());
        }
    }
    if r.links >= lex.limits.links {
        add(&mut reasons, "spam", 2, "links".into());
    }
    if r.mentions >= lex.limits.mentions {
        add(&mut reasons, "spam", 3, "mentions".into());
    }
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for tok in &plain {
        if tok.s.chars().nth(1).is_some() {
            *seen.entry(tok.s.as_str()).or_default() += 1;
        }
    }
    if seen.values().any(|n| *n >= lex.limits.repeat) {
        add(&mut reasons, "spam", 2, "repeat".into());
    }
    for (words, severity) in [(&rules.hold, 3), (&rules.block, 4)] {
        for w in words {
            if let Some(m) = own_found(&q, w) {
                add(&mut reasons, "custom", severity, m);
            }
        }
    }
    // Abuse aimed at someone ("you", "ur", an @mention) weighs one more, up to held; never less than it was.
    if r.mentions > 0 || plain.iter().any(|t| lex.you.contains(&t.s)) {
        for x in reasons.iter_mut().filter(|x| x.category == "harassment") {
            if x.severity < 3 {
                x.severity += 1;
            }
        }
    }
    // Stable: findings of the same weight stay in the order found.
    reasons.sort_by(|a, b| b.severity.cmp(&a.severity));
    let severity = reasons.first().map_or(0, |r| r.severity);
    // Each thing found is weighed by its kind's own setting where the owner chose one, else by the level; the message
    // goes the hardest way any of them does.
    let cut = &lex.levels[rules.level.wire()];
    let action = reasons
        .iter()
        .map(|x| {
            rules.kinds.get(&x.category).copied().unwrap_or_else(|| {
                let s = x.severity as i64;
                if s >= cut.block {
                    AutomodAction::Block
                } else if s >= cut.hold {
                    AutomodAction::Hold
                } else {
                    AutomodAction::Allow
                }
            })
        })
        .max()
        .unwrap_or(AutomodAction::Allow);
    Verdict {
        action,
        severity,
        reasons,
    }
}

/// Whether `name` is one to show under `rules` ([AutomodRules::default] where a space has none of its own).
pub fn check_name(name: &str, rules: &AutomodRules) -> NameVerdict {
    if rules.level == AutomodLevel::Off || !rules.names {
        return NameVerdict {
            ok: true,
            category: None,
            matched: None,
        };
    }
    let v = name_checked(&read(name, false), rules);
    if v.ok && name.contains('\u{202e}') {
        name_checked(&read(name, true), rules)
    } else {
        v
    }
}

fn name_checked(r: &Read, rules: &AutomodRules) -> NameVerdict {
    let fine = NameVerdict {
        ok: true,
        category: None,
        matched: None,
    };
    let unfit = |category: &str, matched: String| NameVerdict {
        ok: false,
        category: Some(category.to_string()),
        matched: Some(matched),
    };
    let q = r.seqs();
    if q.tokens.is_empty() {
        return fine;
    }
    // The name's words each way they read, and all of them run together.
    let mut forms: Vec<Form> = vec![];
    let mut add_form = |f: Form| {
        if !f.s.is_empty() && !forms.iter().any(|g| g.s == f.s && g.min <= f.min) {
            forms.push(f);
        }
    };
    // A word an allowed phrase cleared ("maine coon") is left out, as in a message.
    let alt = q.alt.as_deref().unwrap_or(&[]);
    for w in q.tokens.iter().chain(alt).chain(&q.linked) {
        if !w.cleared {
            for f in &w.forms {
                add_form(f.clone());
            }
        }
    }
    let run_together = |pick: &dyn Fn(&Word) -> Option<&Form>| -> String {
        q.tokens
            .iter()
            .filter(|w| !w.cleared)
            .map(|w| pick(w).unwrap_or(&w.forms[0]).s.as_str())
            .collect()
    };
    add_form(Form::new(run_together(&|_| None), 1));
    let alternate = run_together(&|w| w.forms.iter().skip(1).find(|f| f.min <= 1));
    let restored = restore_vowels(&alternate);
    add_form(Form::new(alternate, 1));
    if let Some(s) = restored {
        add_form(Form::new(s, 3));
    }
    add_form(Form::new(
        run_together(&|w| w.forms.iter().find(|f| f.min == 3)),
        3,
    ));
    let firsts: HashSet<char> = forms.iter().filter_map(|f| f.s.chars().next()).collect();
    let starry = forms.iter().any(|f| f.s.contains('*'));
    let chars: Vec<Vec<char>> = forms.iter().map(|f| f.s.chars().collect()).collect();
    let hit = |x: &Ready| -> bool {
        let s = x.s.max(1);
        if x.n.as_deref() == Some("sub") && x.flat_chars.len() >= 4 {
            return forms.iter().zip(&chars).any(|(f, fc)| {
                f.min <= s
                    && if f.min < 4 {
                        holds(f, &x.flat_runs) || (x.s >= 3 && starred_inside(fc, &x.flat_chars))
                    } else {
                        is_word(f, &x.flat_runs, &x.sx)
                    }
            });
        }
        if !x.flat_chars.first().is_some_and(|c| firsts.contains(c)) && !starry {
            return false;
        }
        forms.iter().zip(&chars).any(|(f, fc)| {
            f.min <= s
                && (is_word(f, &x.flat_runs, &x.sx)
                    || (x.s >= 3 && starred_chars(fc, &x.flat_chars)))
        })
    };
    for x in &lexicon().ready {
        if rules.kinds.get(&x.c) == Some(&AutomodAction::Allow) {
            continue;
        }
        if x.n.is_some() && !x.t.contains('{') && hit(x) {
            return unfit(&x.c, hidden(&x.flat));
        }
        if x.s >= 4 && x.pattern.is_some() {
            let found = forms
                .iter()
                .zip(&chars)
                .find(|(f, cs)| f.min <= x.s && glued_phrase(cs, x, true));
            if let Some((f, _)) = found {
                return unfit(&x.c, hidden(&f.s));
            }
        }
    }
    for w in &rules.block {
        let b = read(w, false);
        let flat: String = b
            .tokens
            .iter()
            .map(|&i| b.words[i].forms[0].s.as_str())
            .collect();
        let runs = runs_of(&flat);
        if !flat.is_empty() && forms.iter().any(|f| holds(f, &runs)) {
            return unfit("custom", hidden(&flat));
        }
    }
    fine
}

/// What a name not fit to show is shown as: "Member" and the first four letters of the id.
pub fn stand_in(id: &str) -> String {
    format!("Member {}", id.chars().take(4).collect::<String>())
}

// --- on the wire -------------------------------------------------------------------------------------------------

/// White space as JavaScript's `trim` sees it (WhiteSpace and LineTerminator), so a space's words are trimmed alike
/// everywhere: Rust's `trim` would also take U+0085 and leave U+FEFF.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

fn hex_of_len(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn signed_by(key_hex: &str, by: &str, bytes: &[u8], sig_hex: &str) -> bool {
    let (Ok(k), Ok(s)) = (hex::decode(key_hex), hex::decode(sig_hex)) else {
        return false;
    };
    crypto::id_of(&k) == by && crypto::verify(&k, bytes, &s)
}

/// A space's automod rules as its owner or an admin set them. On the wire: `{t: automod, a: {r, v, by, k, s}}`, and with
/// an epoch `e` and the owner's signature of it `es`. Only the owner starts an epoch, and rules of a later one win
/// whatever the versions, so no admin's version can keep the owner from setting them.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceAutomod {
    pub rules: AutomodRules,
    /// The newest of an epoch wins; at the same version, the signature that sorts last.
    pub version: i64,
    pub by: String,
    pub by_key: String,
    pub sig: String,
    /// 0: none yet, the rules an admin set before the owner ever did.
    pub epoch: i64,
    /// The owner's signature over the epoch (128 hex), where the epoch is above 0.
    pub epoch_sig: Option<String>,
}

impl SpaceAutomod {
    /// `ghost-hangout automod|` and `{c, r, v, by, k}`, then `e` and `es` where there is an epoch: naming the room, so
    /// rules can't be carried to another space.
    pub fn signed_bytes(&self, room: &str) -> Vec<u8> {
        let mut body = json!({"c": room, "r": self.rules.to_json(), "v": self.version, "by": self.by, "k": self.by_key});
        if self.epoch > 0 {
            body["e"] = json!(self.epoch);
            body["es"] = json!(self.epoch_sig);
        }
        format!("ghost-hangout automod|{body}").into_bytes()
    }

    /// The message an owner (their key, hex) signs to start epoch `epoch` of the rules of the space whose chat room is
    /// `room`.
    pub fn epoch_message(owner: &str, room: &str, epoch: i64) -> Vec<u8> {
        format!("ghost-hangout automod epoch|{owner}|{room}|{epoch}").into_bytes()
    }

    /// Signs `rules` as every reader will read them ([AutomodRules::from_json] of [AutomodRules::to_json]: words
    /// trimmed, cut, empty ones left out), so the bytes signed are the bytes each reader rebuilds. Rules already so
    /// sign the same bytes.
    pub fn sign(room: &str, rules: AutomodRules, version: i64, keys: &Keys) -> SpaceAutomod {
        SpaceAutomod::sign_in_epoch(room, rules, version, 0, None, keys)
    }

    /// As [SpaceAutomod::sign], in the epoch `epoch` the owner signed as `epoch_sig`.
    pub fn sign_in_epoch(
        room: &str,
        rules: AutomodRules,
        version: i64,
        epoch: i64,
        epoch_sig: Option<String>,
        keys: &Keys,
    ) -> SpaceAutomod {
        let mut a = SpaceAutomod {
            rules: AutomodRules::from_json(&rules.to_json()),
            version,
            by: keys.id(),
            by_key: keys.public_hex(),
            sig: String::new(),
            epoch,
            epoch_sig,
        };
        a.sig = hex::encode(keys.sign(&a.signed_bytes(room)));
        a
    }

    /// The rules to follow `before`: the owner starts a new epoch, numbered by the clock (`now`, in milliseconds) so
    /// that it is later than any they began and no longer hold; an admin goes on in the one held. `None` where an
    /// admin would have to go past the highest version: only the owner can set them then.
    pub fn next(
        room: &str,
        rules: AutomodRules,
        before: Option<&SpaceAutomod>,
        owner: bool,
        keys: &Keys,
        now: u64,
    ) -> Option<SpaceAutomod> {
        if owner {
            let epoch = (now as i64).max(before.map_or(0, |b| b.epoch) + 1);
            let es = keys.sign(&SpaceAutomod::epoch_message(
                &keys.public_hex(),
                room,
                epoch,
            ));
            let es = Some(hex::encode(es));
            return Some(SpaceAutomod::sign_in_epoch(room, rules, 1, epoch, es, keys));
        }
        let (version, epoch, es) =
            before.map_or((0, 0, None), |b| (b.version, b.epoch, b.epoch_sig.clone()));
        (version < text::TIME_MOST as i64)
            .then(|| SpaceAutomod::sign_in_epoch(room, rules, version + 1, epoch, es, keys))
    }

    pub fn to_json(&self) -> Value {
        let mut j = json!({"r": self.rules.to_json(), "v": self.version, "by": self.by, "k": self.by_key, "s": self.sig});
        if self.epoch > 0 {
            j["e"] = json!(self.epoch);
            j["es"] = json!(self.epoch_sig);
        }
        j
    }

    /// From the wire; `None` where a field is missing or the version is below 1. Not yet checked:
    /// [SpaceAutomod::trusted_for].
    pub fn from_json(j: &Value) -> Option<SpaceAutomod> {
        let o = j.as_object()?;
        let version = time_of(o.get("v")).filter(|v| *v >= 1)? as i64;
        let by = o.get("by")?.as_str()?;
        let k = o.get("k")?.as_str().filter(|k| hex_of_len(k, 66))?;
        let s = o.get("s")?.as_str().filter(|s| hex_of_len(s, 128))?;
        let r = o.get("r").filter(|r| r.is_object() || r.is_array())?;
        // An epoch is above 0 and signed, or not there at all.
        let (epoch, epoch_sig) = match (o.get("e"), o.get("es")) {
            (None, None) => (0, None),
            (e, es) => {
                let e = time_of(e).filter(|e| *e >= 1)? as i64;
                let es = es?.as_str().filter(|s| hex_of_len(s, 128))?;
                (e, Some(es.to_string()))
            }
        };
        Some(SpaceAutomod {
            rules: AutomodRules::from_json(r),
            version,
            by: by.into(),
            by_key: k.into(),
            sig: s.into(),
            epoch,
            epoch_sig,
        })
    }

    /// Signed by the key it names, in the space whose chat room is `room`, its epoch by the owner of `roster`; whether
    /// the signer may set the rules is [SpaceAutomod::trusted_for].
    pub fn signed_in(&self, room: &str, roster: &Roster) -> bool {
        if !signed_by(&self.by_key, &self.by, &self.signed_bytes(room), &self.sig) {
            return false;
        }
        let Some(es) = &self.epoch_sig else {
            return self.epoch == 0;
        };
        let (Ok(owner), Ok(es)) = (hex::decode(&roster.owner), hex::decode(es)) else {
            return false;
        };
        let message = SpaceAutomod::epoch_message(&roster.owner, room, self.epoch);
        self.epoch > 0 && crypto::verify(&owner, &message, &es)
    }

    /// Signed rightly ([SpaceAutomod::signed_in]), by the space's owner or an admin ([Roster::can_manage]).
    pub fn trusted_for(&self, room: &str, roster: &Roster) -> bool {
        self.signed_in(room, roster) && roster.can_manage(&self.by)
    }

    /// Whether these rules win over `than`: a later epoch, then a higher version, then the signature that sorts last
    /// (two admins writing the same version at once settle alike on every device).
    pub fn newer_than(&self, than: Option<&SpaceAutomod>) -> bool {
        than.is_none_or(|c| (self.epoch, self.version, &self.sig) > (c.epoch, c.version, &c.sig))
    }
}

/// What an approval holds of a message's words ([crate::chat::automod_text]): their SHA-256, in hex.
pub fn automod_words(text: &str) -> String {
    hex::encode(crypto::sha256(text.as_bytes()))
}

/// A moderator letting a held message through, as it stood at `edited` (0: never edited), with the words it had then:
/// other words under the same id and time are not let through. `{m, e, by, k, h, s}`.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomodApproval {
    /// The message's id.
    pub id: String,
    pub edited: u64,
    pub by: String,
    pub by_key: String,
    /// The SHA-256 of what the automod read of it ([automod_words]), 64 hex.
    pub words: String,
    pub sig: String,
}

impl AutomodApproval {
    /// `ghost-hangout automod ok|` and `{c, m, e, by, k, h}`.
    pub fn signed_bytes(&self, room: &str) -> Vec<u8> {
        let body = json!({"c": room, "m": self.id, "e": self.edited, "by": self.by, "k": self.by_key, "h": self.words});
        format!("ghost-hangout automod ok|{body}").into_bytes()
    }

    /// `text` is what the automod read of the message: [crate::chat::automod_text] of it.
    pub fn sign(room: &str, id: &str, edited: u64, text: &str, keys: &Keys) -> AutomodApproval {
        let mut a = AutomodApproval {
            id: id.into(),
            edited,
            by: keys.id(),
            by_key: keys.public_hex(),
            words: automod_words(text),
            sig: String::new(),
        };
        a.sig = hex::encode(keys.sign(&a.signed_bytes(room)));
        a
    }

    pub fn to_json(&self) -> Value {
        json!({"m": self.id, "e": self.edited, "by": self.by, "k": self.by_key, "h": self.words, "s": self.sig})
    }

    /// From the wire; `None` where a field is missing. Not yet checked: [AutomodApproval::signed_in].
    pub fn from_json(j: &Value) -> Option<AutomodApproval> {
        let o = j.as_object()?;
        let m = o
            .get("m")?
            .as_str()
            .filter(|m| !m.is_empty() && m.chars().count() <= 64)?;
        let e = time_of(o.get("e"))?;
        let by = o.get("by")?.as_str()?;
        let k = o.get("k")?.as_str().filter(|k| hex_of_len(k, 66))?;
        let s = o.get("s")?.as_str().filter(|s| hex_of_len(s, 128))?;
        let h = o.get("h")?.as_str().filter(|h| hex_of_len(h, 64))?;
        Some(AutomodApproval {
            id: m.into(),
            edited: e,
            by: by.into(),
            by_key: k.into(),
            words: h.into(),
            sig: s.into(),
        })
    }

    /// Signed by the key it names, in the space whose chat room is `room`.
    pub fn signed_in(&self, room: &str) -> bool {
        signed_by(&self.by_key, &self.by, &self.signed_bytes(room), &self.sig)
    }

    /// Whether it is of a message that says `text` (what the automod reads of it) and was last edited at `edited`.
    pub fn covers(&self, edited: u64, text: &str) -> bool {
        self.edited >= edited && self.words == automod_words(text)
    }

    /// Whether its signer may let `writer`'s messages through: the owner, or one who manages messages above them.
    pub fn counts_for(&self, writer: &str, roster: &Roster) -> bool {
        roster.is_owner(&self.by)
            || (roster.can(&self.by, Perm::ManageMessages) && roster.outranks(&self.by, writer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::space::SpaceKind;

    fn vectors() -> Value {
        serde_json::from_str(include_str!("../../vectors/automod.json")).unwrap()
    }

    fn rules_of(c: &Value) -> AutomodRules {
        AutomodRules::from_json(c.get("rules").unwrap_or(&json!({})))
    }

    #[test]
    fn answers_the_vectors_messages() {
        let v = vectors();
        let cases = v["messages"].as_array().unwrap();
        assert!(!cases.is_empty());
        for c in cases {
            let text = c["text"].as_str().unwrap();
            let got = check(text, &rules_of(c));
            let mut categories: Vec<String> =
                got.reasons.iter().map(|r| r.category.clone()).collect();
            categories.sort();
            categories.dedup();
            let want: Vec<String> = c["categories"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect();
            assert_eq!(
                (got.action.wire(), got.severity as u64, categories),
                (
                    c["action"].as_str().unwrap(),
                    c["severity"].as_u64().unwrap(),
                    want
                ),
                "{text:?}"
            );
        }
    }

    #[test]
    fn answers_the_vectors_names() {
        let v = vectors();
        let cases = v["names"].as_array().unwrap();
        assert!(!cases.is_empty());
        for c in cases {
            let name = c["name"].as_str().unwrap();
            let got = check_name(name, &rules_of(c));
            assert_eq!(got.ok, c["ok"].as_bool().unwrap(), "{name:?}");
            if !got.ok {
                assert_eq!(got.category.as_deref(), c["category"].as_str(), "{name:?}");
            }
        }
    }

    #[test]
    fn rules_on_the_wire_keep_the_default_for_what_is_not_understood() {
        assert_eq!(
            AutomodRules::from_json(&Value::Null),
            AutomodRules::default()
        );
        assert_eq!(
            AutomodRules::from_json(&json!({"l": "loud", "n": "yes", "ai": "all"})),
            AutomodRules::default()
        );
        let r = AutomodRules::from_json(
            &json!({"l": "strict", "b": [" a ", 7, "", "b"], "h": ["c"], "n": false, "ai": "act"}),
        );
        assert_eq!(
            r,
            AutomodRules {
                level: AutomodLevel::Strict,
                block: vec!["a".into(), "b".into()],
                hold: vec!["c".into()],
                names: false,
                ai: AutomodAi::Act,
                kinds: BTreeMap::new(),
            }
        );
        assert_eq!(AutomodRules::from_json(&r.to_json()), r);
        let many: Vec<String> = (0..300).map(|i| format!("w{i}")).collect();
        assert_eq!(
            AutomodRules::from_json(&json!({"b": many})).block.len(),
            200
        );
        // Cut to 64 characters, not bytes.
        let long = "é".repeat(70);
        assert_eq!(
            AutomodRules::from_json(&json!({"h": [long]})).hold[0]
                .chars()
                .count(),
            64
        );
        // Trimmed as JavaScript trims: U+FEFF goes, U+0085 stays.
        let r = AutomodRules::from_json(&json!({"b": ["\u{feff}", "x\u{85}"]}));
        assert_eq!(r.block, vec!["x\u{85}".to_string()]);
    }

    #[test]
    fn a_reason_hides_the_middle_of_the_word_found() {
        let v = check("n1gg3r", &AutomodRules::default());
        assert_eq!(v.reasons[0].matched, "n****r");
        assert_eq!(stand_in("bc609618bfe8"), "Member bc60");
    }

    #[test]
    fn the_signed_rules_and_approval_byte_for_byte() {
        let core: Value = serde_json::from_str(include_str!("../../vectors/core.json")).unwrap();
        let v = vectors();
        let s = &v["signed"];
        let key = s["key"].as_u64().unwrap() as usize;
        let keys = Keys::from_hex(core["keys"][key]["scalar"].as_str().unwrap()).unwrap();
        let room = s["room"].as_str().unwrap();

        let a = SpaceAutomod::from_json(&s["rules"]["packet"]).unwrap();
        let bytes = a.signed_bytes(room);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            s["rules"]["bytes"].as_str().unwrap()
        );
        let roster = Roster::first(&keys.public_hex(), SpaceKind::Text);
        assert!(a.trusted_for(room, &roster));
        assert!(!a.trusted_for("another-room", &roster));
        assert_eq!(a.to_json(), s["rules"]["packet"]);
        // Signed here, the same bytes and a signature that checks out.
        let again = SpaceAutomod::sign(room, a.rules.clone(), a.version, &keys);
        assert!(again.trusted_for(room, &roster));
        // Only by a manager: someone else's key is not believed.
        let stranger = Keys::from_hex(core["keys"][1 - key]["scalar"].as_str().unwrap()).unwrap();
        assert!(
            !SpaceAutomod::sign(room, a.rules.clone(), a.version, &stranger)
                .trusted_for(room, &roster)
        );

        // Signed as a reader reads them: rules not yet normal are signed normalised, and believed once they come back.
        let rough = AutomodRules {
            block: vec![" a ".into(), String::new(), "\u{feff}b\u{feff}".into()],
            ..a.rules.clone()
        };
        let signed = SpaceAutomod::sign(room, rough, 4, &keys);
        assert_eq!(signed.rules.block, vec!["a".to_string(), "b".to_string()]);
        let back = SpaceAutomod::from_json(&signed.to_json()).unwrap();
        assert_eq!(back, signed);
        assert!(back.trusted_for(room, &roster));

        let ok = AutomodApproval::from_json(&s["approval"]["packet"]).unwrap();
        let bytes = ok.signed_bytes(room);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            s["approval"]["bytes"].as_str().unwrap()
        );
        assert!(ok.signed_in(room) && !ok.signed_in("another-room"));
        assert_eq!(ok.to_json(), s["approval"]["packet"]);
        assert!(ok.counts_for("0123456789abcdef0123456789abcdef", &roster));

        let text = s["approval"]["text"].as_str().unwrap();
        assert!(ok.covers(ok.edited, text) && !ok.covers(ok.edited, "other words"));
        assert!(!ok.covers(ok.edited + 1, text));
        assert_eq!(
            AutomodApproval::sign(room, &ok.id, ok.edited, text, &keys),
            ok
        );
        let e = SpaceAutomod::from_json(&s["epoch"]["packet"]).unwrap();
        assert_eq!(
            String::from_utf8(e.signed_bytes(room)).unwrap(),
            s["epoch"]["bytes"].as_str().unwrap()
        );
        assert!(e.trusted_for(room, &roster) && !e.trusted_for("another-room", &roster));
        assert_eq!(e.to_json(), s["epoch"]["packet"]);
        let again = SpaceAutomod::next(
            room,
            e.rules.clone(),
            SpaceAutomod::from_json(&s["kinds"]["packet"]).as_ref(),
            true,
            &keys,
            e.epoch as u64,
        );
        assert_eq!(again.as_ref(), Some(&e));
        let k = SpaceAutomod::from_json(&s["kinds"]["packet"]).unwrap();
        let bytes = k.signed_bytes(room);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            s["kinds"]["bytes"].as_str().unwrap()
        );
        assert!(k.trusted_for(room, &roster));
        let want: BTreeMap<String, AutomodAction> = [
            ("threat", AutomodAction::Block),
            ("harassment", AutomodAction::Allow),
            ("profanity", AutomodAction::Hold),
        ]
        .into_iter()
        .map(|(k, a)| (k.to_string(), a))
        .collect();
        assert_eq!(k.rules.kinds, want);
        assert_eq!(k.to_json(), s["kinds"]["packet"]);
        assert_eq!(
            SpaceAutomod::sign(room, k.rules.clone(), k.version, &keys).to_json(),
            k.to_json()
        );
    }

    #[test]
    fn a_kind_set_on_its_own_only_the_kinds_only_the_actions_none_set_is_none_sent() {
        let r = AutomodRules::from_json(
            &json!({"cat": {"slur": "hold", "custom": "block", "spam": "loud", "toString": "block", "hate": 1}}),
        );
        assert_eq!(
            r.kinds,
            BTreeMap::from([("slur".to_string(), AutomodAction::Hold)])
        );
        assert_eq!(
            AutomodRules::from_json(&json!({"cat": ["slur"]})),
            AutomodRules::default()
        );
        assert!(AutomodRules::default().to_json().get("cat").is_none());
        let custom = AutomodRules {
            kinds: BTreeMap::from([("custom".to_string(), AutomodAction::Block)]),
            ..AutomodRules::default()
        };
        assert!(custom.to_json().get("cat").is_none());
        assert_eq!(AutomodRules::from_json(&r.to_json()), r);
        assert_eq!(
            r.clone()
                .with_kind("profanity", Some(AutomodAction::Block))
                .with_kind("slur", None)
                .with_kind("custom", Some(AutomodAction::Block))
                .kinds,
            BTreeMap::from([("profanity".to_string(), AutomodAction::Block)])
        );
        assert!(r
            .clone()
            .with_kind("threat", Some(AutomodAction::Block))
            .to_json()
            .to_string()
            .ends_with(r#""cat":{"slur":"hold","threat":"block"}}"#));
    }

    /// What build.mjs writes from the lexicon, but for what it works out from Unicode (`fold`, `drop`, `breaks`, taken
    /// here from the copy): the lexicon's own words read as a text's are, its `letters` folded in.
    #[test]
    fn this_copy_of_the_lexicon_is_the_lexicons() {
        let copy: Value = serde_json::from_str(include_str!("automod_lexicon.json")).unwrap();
        let mut source: Value =
            serde_json::from_str(include_str!("../../automod/lexicon.json")).unwrap();
        let fold = copy["fold"].as_object().unwrap();
        let drop: Vec<(u32, u32)> = serde_json::from_value(copy["drop"].clone()).unwrap();
        let as_read = |v: &mut Value| {
            let mut out = String::new();
            for ch in v.as_str().unwrap().chars() {
                if within(ch as u32, &drop) {
                    continue;
                }
                match fold.get(ch.to_string().as_str()) {
                    Some(f) => out.push_str(f.as_str().unwrap()),
                    None => out.push(ch),
                }
            }
            *v = Value::String(out);
        };
        let words = |v: &mut Value| v.as_array_mut().unwrap().iter_mut().for_each(as_read);
        let o = source.as_object_mut().unwrap();
        o.remove("about");
        let letters = o.remove("letters").unwrap();
        for k in letters.as_object().unwrap().keys() {
            assert!(
                fold.contains_key(k),
                "{k:?} is in the lexicon's letters but not folded"
            );
        }
        for k in ["allow", "allowPhrases", "negations", "you"] {
            words(&mut o[k]);
        }
        o["sets"]
            .as_object_mut()
            .unwrap()
            .values_mut()
            .for_each(words);
        for t in o["terms"].as_array_mut().unwrap() {
            as_read(&mut t["t"]);
            if let Some(sx) = t.get_mut("sx") {
                words(sx);
            }
        }
        for c in o["combos"].as_array_mut().unwrap() {
            c["all"].as_array_mut().unwrap().iter_mut().for_each(words);
            if let Some(none) = c.get_mut("none") {
                none.as_array_mut().unwrap().iter_mut().for_each(words);
            }
        }
        for k in ["fold", "drop", "breaks"] {
            o.insert(k.into(), copy[k].clone());
        }
        assert_eq!(copy, source, "run node automod/build.mjs");
    }
}
