package uplink

// Uplink's automod (../automod/README.md, step by step; js/src/automod.ts): whether a message is fine, held for
// review, or blocked, and whether a name is one to show, worked out the same way on every device and in every Uplink
// library from the lexicon in automod_lexicon.json (written by automod/build.mjs from automod/lexicon.json: edit that,
// never this copy). It is no language model: it reads words, after undoing the usual ways of hiding them (look-alike
// letters, accents, digits for letters, letters spaced out, letters repeated), and weighs what it finds. Swearing on
// its own is let through; slurs and hate are blocked; threats, targeted abuse and scams are held for a moderator, who
// may then let them through.
//
// Everything here counts in code points (runes), never bytes, as the other libraries do.

import (
	"crypto/sha256"
	_ "embed"
	"encoding/hex"
	"encoding/json"
	"maps"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"unicode/utf8"
)

// AutomodLevel is how hard the automod looks: off, only the worst blocked, the default, or more held and blocked.
type AutomodLevel string

// The levels. Held at / blocked at: off never / never; relaxed never / 4; standard 3 / 4; strict 2 / 3.
const (
	AutomodOff      AutomodLevel = "off"
	AutomodRelaxed  AutomodLevel = "relaxed"
	AutomodStandard AutomodLevel = "standard"
	AutomodStrict   AutomodLevel = "strict"
)

// AutomodAction is what becomes of a message: shown, held for a moderator, or not shown at all.
type AutomodAction string

// The actions.
const (
	AutomodAllow AutomodAction = "allow"
	AutomodHold  AutomodAction = "hold"
	AutomodBlock AutomodAction = "block"
)

// AutomodCategory is why.
type AutomodCategory string

// The categories.
const (
	AutomodSlur       AutomodCategory = "slur"
	AutomodHate       AutomodCategory = "hate"
	AutomodThreat     AutomodCategory = "threat"
	AutomodSelfHarm   AutomodCategory = "selfharm"
	AutomodHarassment AutomodCategory = "harassment"
	AutomodSexual     AutomodCategory = "sexual"
	AutomodProfanity  AutomodCategory = "profanity"
	AutomodSpam       AutomodCategory = "spam"
	AutomodCustom     AutomodCategory = "custom"
	// AutomodModerator is a message a moderator hid for review ([SpaceChat.Hide]).
	AutomodModerator AutomodCategory = "moderator"
)

// AutomodKinds are the kinds an owner may set one by one ([AutomodRules.Kinds]), in their order on the wire; a space's
// own words are set by its own lists.
var AutomodKinds = [...]AutomodCategory{AutomodSlur, AutomodHate, AutomodThreat, AutomodSelfHarm, AutomodHarassment,
	AutomodSexual, AutomodProfanity, AutomodSpam}

// AutomodAI is what a local model reviewing held messages may do: nothing, say what it thinks, or let through and
// take away.
type AutomodAI string

// What a local model may do.
const (
	AutomodAIOff     AutomodAI = "off"
	AutomodAISuggest AutomodAI = "suggest"
	AutomodAIAct     AutomodAI = "act"
)

// AutomodRules is a space's automod as its owner or an admin set it. Start from [AutomodDefault].
type AutomodRules struct {
	// Level is how hard it looks. One not understood is read as the standard level.
	Level AutomodLevel
	// Block and Hold are words or phrases of the space's own that are blocked, and that are held.
	Block, Hold []string
	// Names is whether names are looked at too: one that isn't fit is shown as [AutomodStandIn].
	Names bool
	// AI is what a local model reviewing held messages may do.
	AI AutomodAI
	// Kinds is what becomes of each kind of message ([AutomodKinds]) where the owner chose otherwise than the level
	// does: nil where none is set. Set one with [AutomodRules.WithKind].
	Kinds map[AutomodCategory]AutomodAction
}

// AutomodReason is one thing found. Match is the word found with its middle letters hidden, or the phrase as written.
type AutomodReason struct {
	Category AutomodCategory
	Severity int
	Match    string
}

// AutomodVerdict is what becomes of a text.
type AutomodVerdict struct {
	Action AutomodAction
	// Severity is 0 to 4: the worst found.
	Severity int
	// Reasons are what was found, the worst first.
	Reasons []AutomodReason
}

func (v AutomodVerdict) clone() AutomodVerdict {
	v.Reasons = slices.Clone(v.Reasons)
	return v
}

// AutomodNameVerdict is whether a name is one to show, and if not, why ("" where it is).
type AutomodNameVerdict struct {
	OK       bool
	Category AutomodCategory
	Match    string
}

// A space's own lists hold this many words each, of up to this many characters (code points).
const (
	AutomodWordsMost  = 200
	AutomodWordLength = 64
)

// AutomodDefault answers the rules a space has until its owner says otherwise: the standard level, names looked at,
// a local model only suggesting.
func AutomodDefault() AutomodRules {
	return AutomodRules{Level: AutomodStandard, Names: true, AI: AutomodAISuggest}
}

func validLevel(s string) bool {
	switch AutomodLevel(s) {
	case AutomodOff, AutomodRelaxed, AutomodStandard, AutomodStrict:
		return true
	}
	return false
}

func validAction(s string) bool {
	switch AutomodAction(s) {
	case AutomodAllow, AutomodHold, AutomodBlock:
		return true
	}
	return false
}

// actionRank orders the actions by how hard they are: block beats hold beats allow.
func actionRank(a AutomodAction) int {
	switch a {
	case AutomodHold:
		return 1
	case AutomodBlock:
		return 2
	}
	return 0
}

func validAI(s string) bool {
	switch AutomodAI(s) {
	case AutomodAIOff, AutomodAISuggest, AutomodAIAct:
		return true
	}
	return false
}

// JSON answers the rules on the wire: {l, b, h, n, ai}, in that order, then cat (each kind set, in [AutomodKinds]'
// order) where any is.
func (r AutomodRules) JSON() Obj {
	o := Obj{{"l", string(r.Level)}, {"b", slices.Clone(r.Block)}, {"h", slices.Clone(r.Hold)}, {"n", r.Names},
		{"ai", string(r.AI)}}
	var cat Obj
	for _, k := range AutomodKinds {
		if a, ok := r.Kinds[k]; ok && validAction(string(a)) {
			cat = append(cat, Field{string(k), string(a)})
		}
	}
	if len(cat) > 0 {
		o = append(o, Field{"cat", cat})
	}
	return o
}

// WithKind answers these rules with kind ([AutomodKinds]) set to action, or back to the level's way where action is
// "". r is left as it was.
func (r AutomodRules) WithKind(kind AutomodCategory, action AutomodAction) AutomodRules {
	r = r.clone()
	switch {
	case action == "":
		delete(r.Kinds, kind)
		if len(r.Kinds) == 0 {
			r.Kinds = nil
		}
	case slices.Contains(AutomodKinds[:], kind):
		if r.Kinds == nil {
			r.Kinds = map[AutomodCategory]AutomodAction{}
		}
		r.Kinds[kind] = action
	}
	return r
}

// clone answers a copy that shares no slice or map with r.
func (r AutomodRules) clone() AutomodRules {
	r.Block, r.Hold, r.Kinds = slices.Clone(r.Block), slices.Clone(r.Hold), maps.Clone(r.Kinds)
	return r
}

// getter answers how to read a key of a JSON object (an [Obj] or a map[string]any); every key reads nil where j is
// neither.
func getter(j any) (func(string) any, bool) {
	switch o := j.(type) {
	case Obj:
		return o.Get, true
	case map[string]any:
		return func(k string) any { return o[k] }, true
	}
	return func(string) any { return nil }, false
}

// AutomodRulesFromJSON reads rules from the wire (an [Obj] as [ParseJSON] reads it, or a map[string]any); what is
// missing or not understood is the default's. Words are trimmed, those left empty dropped, each cut to
// [AutomodWordLength] code points, and the first [AutomodWordsMost] kept. Of cat, only the kinds in [AutomodKinds] set
// to an action are kept.
func AutomodRulesFromJSON(j any) AutomodRules {
	get, _ := getter(j)
	words := func(v any) []string {
		var list []any
		switch x := v.(type) {
		case []any:
			list = x
		case []string:
			for _, s := range x {
				list = append(list, s)
			}
		}
		var out []string
		for _, x := range list {
			s, ok := x.(string)
			if !ok {
				continue
			}
			if s = jsTrim(s); s == "" {
				continue
			}
			out = append(out, firstRunes(s, AutomodWordLength))
		}
		if len(out) > AutomodWordsMost {
			out = out[:AutomodWordsMost]
		}
		return out
	}
	r := AutomodDefault()
	if l, ok := get("l").(string); ok && validLevel(l) {
		r.Level = AutomodLevel(l)
	}
	r.Block = words(get("b"))
	r.Hold = words(get("h"))
	if n, ok := get("n").(bool); ok {
		r.Names = n
	}
	if ai, ok := get("ai").(string); ok && validAI(ai) {
		r.AI = AutomodAI(ai)
	}
	if cat, ok := getter(get("cat")); ok {
		for _, k := range AutomodKinds {
			if a, ok := cat(string(k)).(string); ok && validAction(a) {
				if r.Kinds == nil {
					r.Kinds = map[AutomodCategory]AutomodAction{}
				}
				r.Kinds[k] = AutomodAction(a)
			}
		}
	}
	return r
}

// normalized answers the rules as every reader reads them off the wire: what is signed must be what is read back.
func (r AutomodRules) normalized() AutomodRules { return AutomodRulesFromJSON(r.JSON()) }

// jsTrim trims what JavaScript's String.prototype.trim does: its white space and line ends, no more and no less (Go's
// strings.TrimSpace differs at U+0085 and U+FEFF), so that rules read here are the rules signed there.
func jsTrim(s string) string { return strings.TrimFunc(s, isJSSpace) }

func isJSSpace(r rune) bool {
	switch r {
	case '\t', '\n', '\v', '\f', '\r', ' ', 0xa0, 0x1680, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff:
		return true
	}
	return r >= 0x2000 && r <= 0x200a
}

// --- the lexicon ---------------------------------------------------------------------------------------------------

//go:embed automod_lexicon.json
var automodLexiconJSON []byte

// amRun is a run of one letter in a word: the letter, how many times it comes in a row, and the byte it starts at.
type amRun struct {
	c  rune
	n  int32
	at int32
}

// runsOf answers s's letters, each with how many times it comes in a row.
func runsOf(s string) []amRun {
	out := make([]amRun, 0, len(s))
	for i, c := range s {
		if n := len(out); n > 0 && out[n-1].c == c {
			out[n-1].n++
		} else {
			out = append(out, amRun{c, 1, int32(i)})
		}
	}
	return out
}

// amPat is a word looked for: a term, one of a phrase word's choices, a combo's word, one of a space's own words.
type amPat struct {
	s     string
	r     []amRun
	rs    []rune
	first rune // -1 for none
}

func patOf(s string) amPat {
	p := amPat{s: s, r: runsOf(s), rs: []rune(s), first: -1}
	if len(p.rs) > 0 {
		p.first = p.rs[0]
	}
	return p
}

// amChoice is one word of a phrase: any word ("*"), or any of its choices ("a|b", or a "{set}"'s words), put in
// order of the character they start with (only ever asked whether any fits), and those characters.
type amChoice struct {
	any    bool
	alts   []amPat
	firsts amRuneSet
	starts []amSpan
}

// amSpan is the choices that start with one character: alts[from:to].
type amSpan struct {
	first    rune
	from, to int
}

// startingWith answers the choices that start with c.
func (ch *amChoice) startingWith(c rune) []amPat {
	if !ch.firsts.has(c) {
		return nil
	}
	for _, sp := range ch.starts {
		if sp.first == c {
			return ch.alts[sp.from:sp.to]
		}
	}
	return nil
}

// amRuneSet is a few characters, those below 128 in a mask.
type amRuneSet struct {
	low  [2]uint64
	more []rune
}

func (s *amRuneSet) add(r rune) {
	if r >= 0 && r < 128 {
		s.low[r>>6] |= 1 << (r & 63)
	} else if !slices.Contains(s.more, r) {
		s.more = append(s.more, r)
	}
}

func (s *amRuneSet) has(r rune) bool {
	if r >= 0 && r < 128 {
		return s.low[r>>6]&(1<<(r&63)) != 0
	}
	return slices.Contains(s.more, r)
}

// meets says whether s and t have a character in common.
func (s *amRuneSet) meets(t *amRuneSet) bool {
	if s.low[0]&t.low[0] != 0 || s.low[1]&t.low[1] != 0 {
		return true
	}
	for _, r := range s.more {
		if slices.Contains(t.more, r) {
			return true
		}
	}
	return false
}

func runeSetOf(s string) amRuneSet {
	var out amRuneSet
	for _, r := range s {
		out.add(r)
	}
	return out
}

// amRuneMap is one of the lexicon's maps of a character to what it is read as.
type amRuneMap struct {
	ascii [128]string
	in    [128]bool
	more  map[rune]string
}

func runeMapOf(m map[string]string) amRuneMap {
	out := amRuneMap{more: map[rune]string{}}
	for k, v := range m {
		// Only a key of one character is ever looked up.
		r, size := utf8.DecodeRuneInString(k)
		if size == 0 || size != len(k) {
			continue
		}
		if r < 128 {
			out.ascii[r], out.in[r] = v, true
		} else {
			out.more[r] = v
		}
	}
	return out
}

func (m *amRuneMap) get(r rune) (string, bool) {
	if r >= 0 && r < 128 {
		return m.ascii[r], m.in[r]
	}
	v, ok := m.more[r]
	return v, ok
}

// amTerm is a term of the lexicon's, made ready to look for.
type amTerm struct {
	i      int
	t      string
	c      AutomodCategory
	s      int
	x      bool
	n      string
	sx     []string // the default suffixes and the term's own
	word   amPat
	size   int // code points
	hidden string
	// For names: the term with its spaces taken out.
	flat     amPat
	flatShow string
	set      bool // holds a "{set}": never a name's
	// A phrase's words (nil for a word); whether it has no "*" (so may be run together); the characters its first word
	// may start with (nil: any).
	phrase    []amChoice
	glue      bool
	firsts    *amRuneSet
	negatable bool
}

type amCombo struct {
	all, none [][]amPat
	c         AutomodCategory
	s         int
}

type amLevel struct{ hold, block int }

type amLexicon struct {
	levels                  map[AutomodLevel]amLevel
	drop, breaks            [][2]rune
	hiders, apart           string
	hider, symbol           amRuneSet
	token                   [0xc0]bool // which characters below U+00C0 are a chunk's
	fold, leet, leet2       amRuneMap
	loose, glyphs           amRuneMap
	respell                 [][2]string
	allow, you              map[string]bool
	allowPhrases, negations [][]string
	suffixes                []string
	terms                   []amTerm
	byFirstASCII            [128][]*amTerm // one-word terms by their first character
	byFirst                 map[rune][]*amTerm
	byLength                map[int][]*amTerm // one-word terms of severity 3 or more by their length, for starred words
	holding, phrases        []*amTerm         // one-word terms found inside words; phrases
	combos                  []amCombo
	links, mentions, repeat int
}

var (
	lexOnce sync.Once
	lex     *amLexicon
)

func automodLexicon() *amLexicon {
	lexOnce.Do(func() {
		var raw struct {
			Levels map[string]struct {
				Hold  int `json:"hold"`
				Block int `json:"block"`
			} `json:"levels"`
			Drop         [][2]rune           `json:"drop"`
			Breaks       [][2]rune           `json:"breaks"`
			Hiders       string              `json:"hiders"`
			Symbols      string              `json:"symbols"`
			Apart        string              `json:"apart"`
			Leet         map[string]string   `json:"leet"`
			Leet2        map[string]string   `json:"leet2"`
			Respell      [][2]string         `json:"respell"`
			Loose        map[string]string   `json:"loose"`
			Homoglyphs   map[string]string   `json:"homoglyphs"`
			Fold         map[string]string   `json:"fold"`
			Suffixes     []string            `json:"suffixes"`
			You          []string            `json:"you"`
			Allow        []string            `json:"allow"`
			AllowPhrases []string            `json:"allowPhrases"`
			Negations    []string            `json:"negations"`
			Negatable    []string            `json:"negatable"`
			Sets         map[string][]string `json:"sets"`
			Limits       struct {
				Links    int `json:"links"`
				Mentions int `json:"mentions"`
				Repeat   int `json:"repeat"`
			} `json:"limits"`
			Terms []struct {
				T  string   `json:"t"`
				C  string   `json:"c"`
				S  int      `json:"s"`
				X  bool     `json:"x"`
				N  string   `json:"n"`
				Sx []string `json:"sx"`
			} `json:"terms"`
			Combos []struct {
				All  [][]string `json:"all"`
				None [][]string `json:"none"`
				C    string     `json:"c"`
				S    int        `json:"s"`
			} `json:"combos"`
		}
		if err := json.Unmarshal(automodLexiconJSON, &raw); err != nil {
			panic("uplink: the automod's lexicon: " + err.Error())
		}
		setOf := func(l []string) map[string]bool {
			out := make(map[string]bool, len(l))
			for _, w := range l {
				out[w] = true
			}
			return out
		}
		splitAll := func(l []string) [][]string {
			out := make([][]string, len(l))
			for i, p := range l {
				out[i] = strings.Split(p, " ")
			}
			return out
		}
		l := &amLexicon{
			levels:       map[AutomodLevel]amLevel{},
			drop:         raw.Drop,
			breaks:       raw.Breaks,
			hiders:       raw.Hiders,
			apart:        raw.Apart,
			hider:        runeSetOf(raw.Hiders),
			symbol:       runeSetOf(raw.Symbols),
			fold:         runeMapOf(raw.Fold),
			leet:         runeMapOf(raw.Leet),
			leet2:        runeMapOf(raw.Leet2),
			loose:        runeMapOf(raw.Loose),
			glyphs:       runeMapOf(raw.Homoglyphs),
			respell:      raw.Respell,
			allow:        setOf(raw.Allow),
			you:          setOf(raw.You),
			allowPhrases: splitAll(raw.AllowPhrases),
			negations:    splitAll(raw.Negations),
			suffixes:     raw.Suffixes,
			byFirst:      map[rune][]*amTerm{},
			byLength:     map[int][]*amTerm{},
			links:        raw.Limits.Links,
			mentions:     raw.Limits.Mentions,
			repeat:       raw.Limits.Repeat,
		}
		for k, v := range raw.Levels {
			l.levels[AutomodLevel(k)] = amLevel{v.Hold, v.Block}
		}
		for c := range rune(0xc0) {
			l.token[c] = isLatin(c) || isDigit(c) || l.symbol.has(c) || l.hider.has(c)
		}
		negatable := setOf(raw.Negatable)
		choices := func(p string) []string {
			if strings.HasPrefix(p, "{") && strings.HasSuffix(p, "}") {
				name := ""
				if len(p) >= 2 {
					name = p[1 : len(p)-1]
				}
				return raw.Sets[name]
			}
			return strings.Split(p, "|")
		}
		l.terms = make([]amTerm, len(raw.Terms))
		for i, t := range raw.Terms {
			flat := strings.Join(strings.Split(t.T, " "), "")
			x := amTerm{i: i, t: t.T, c: AutomodCategory(t.C), s: t.S, x: t.X, n: t.N, sx: l.suffixes, word: patOf(t.T),
				size: utf8.RuneCountInString(t.T), hidden: hidden(t.T), flat: patOf(flat), flatShow: hidden(flat),
				set: strings.Contains(t.T, "{"), negatable: negatable[t.C]}
			if t.Sx != nil {
				x.sx = append(slices.Clone(l.suffixes), t.Sx...)
			}
			if strings.Contains(t.T, " ") {
				x.glue = true
				for _, p := range strings.Split(t.T, " ") {
					if p == "*" {
						x.phrase = append(x.phrase, amChoice{any: true})
						x.glue = false
						continue
					}
					var ch amChoice
					for _, w := range choices(p) {
						a := patOf(w)
						ch.alts = append(ch.alts, a)
						if a.s != "" {
							ch.firsts.add(a.first)
						}
					}
					slices.SortStableFunc(ch.alts, func(a, b amPat) int { return int(a.first) - int(b.first) })
					for k, a := range ch.alts {
						if n := len(ch.starts); n > 0 && ch.starts[n-1].first == a.first {
							ch.starts[n-1].to = k + 1
						} else {
							ch.starts = append(ch.starts, amSpan{a.first, k, k + 1})
						}
					}
					x.phrase = append(x.phrase, ch)
				}
				if !x.phrase[0].any {
					x.firsts = &x.phrase[0].firsts
				}
			}
			l.terms[i] = x
		}
		for i := range l.terms {
			x := &l.terms[i]
			if x.s <= 0 {
				continue
			}
			if x.phrase != nil {
				l.phrases = append(l.phrases, x)
				continue
			}
			if f := x.word.first; f >= 0 && f < 128 {
				l.byFirstASCII[f] = append(l.byFirstASCII[f], x)
			} else {
				l.byFirst[f] = append(l.byFirst[f], x)
			}
			if x.s >= 3 {
				l.byLength[x.size] = append(l.byLength[x.size], x)
			}
			if x.x {
				l.holding = append(l.holding, x)
			}
		}
		groups := func(gs [][]string) [][]amPat {
			out := make([][]amPat, len(gs))
			for i, g := range gs {
				for _, w := range g {
					out[i] = append(out[i], patOf(w))
				}
			}
			return out
		}
		for _, c := range raw.Combos {
			l.combos = append(l.combos, amCombo{all: groups(c.All), none: groups(c.None), c: AutomodCategory(c.C), s: c.S})
		}
		lex = l
	})
	return lex
}

// byFirstOf answers the one-word terms that start with c.
func (l *amLexicon) byFirstOf(c rune) []*amTerm {
	if c >= 0 && c < 128 {
		return l.byFirstASCII[c]
	}
	return l.byFirst[c]
}

// --- reading the words ---------------------------------------------------------------------------------------------

// inRanges says whether cp is in one of ranges (in order, not overlapping).
func inRanges(cp rune, ranges [][2]rune) bool {
	if len(ranges) == 0 || cp < ranges[0][0] {
		return false
	}
	lo, hi := 0, len(ranges)-1
	for lo <= hi {
		mid := (lo + hi) >> 1
		if cp < ranges[mid][0] {
			hi = mid - 1
		} else if cp > ranges[mid][1] {
			lo = mid + 1
		} else {
			return true
		}
	}
	return false
}

// lower lowers only what the README says: A–Z, Cyrillic А–Я and Ѐ–Џ, Greek Α–Ω (not U+03A2).
func lower(cp rune) rune {
	switch {
	case cp >= 0x41 && cp <= 0x5a:
		return cp + 0x20
	case cp >= 0x410 && cp <= 0x42f:
		return cp + 0x20
	case cp >= 0x400 && cp <= 0x40f:
		return cp + 0x50
	case cp >= 0x391 && cp <= 0x3a9 && cp != 0x3a2:
		return cp + 0x20
	}
	return cp
}

func isLatin(cp rune) bool { return cp >= 'a' && cp <= 'z' }
func isDigit(cp rune) bool { return cp >= '0' && cp <= '9' }

func hasLatin(s string) bool {
	for i := 0; i < len(s); i++ {
		if s[i] >= 'a' && s[i] <= 'z' {
			return true
		}
	}
	return false
}

func hasDigit(s string) bool {
	for i := 0; i < len(s); i++ {
		if s[i] >= '0' && s[i] <= '9' {
			return true
		}
	}
	return false
}

const (
	rlOverride = '\u202e'
	popDir     = '\u202c'
)

// unreversed answers what a right-to-left override shows: what follows it, up to a pop or a new line, the other way
// round.
func unreversed(text string) string {
	if !strings.ContainsRune(text, rlOverride) {
		return text
	}
	cps := []rune(text)
	out := make([]rune, 0, len(cps))
	for i := 0; i < len(cps); {
		if cps[i] != rlOverride {
			out = append(out, cps[i])
			i++
			continue
		}
		j := i + 1
		for j < len(cps) && cps[j] != popDir && cps[j] != '\n' {
			j++
		}
		for k := j - 1; k > i; k-- {
			out = append(out, cps[k])
		}
		i = j
	}
	return string(out)
}

// mapped answers each character as it is compared: dropped ones gone, the rest folded, Latin letters in lower case.
func (l *amLexicon) mapped(text string, reversed bool) string {
	if reversed {
		text = unreversed(text)
	}
	var b strings.Builder
	b.Grow(len(text))
	for _, c := range text {
		if inRanges(c, l.drop) {
			continue
		}
		if f, ok := l.fold.get(c); ok {
			b.WriteString(f)
			continue
		}
		if c >= 'A' && c <= 'Z' {
			c += 0x20
		}
		b.WriteRune(c)
	}
	return b.String()
}

func asciiWordByte(c byte) bool { return c >= 'a' && c <= 'z' || c >= '0' && c <= '9' }

// linksOut answers s with each web address as the one word "httplink", and the addresses. One starts a word and ends
// where ASCII does.
func linksOut(s string) (string, []string) {
	if !strings.Contains(s, "http://") && !strings.Contains(s, "https://") && !strings.Contains(s, "www.") {
		return s, nil
	}
	var b strings.Builder
	var links []string
	for i := 0; i < len(s); {
		rest := s[i:]
		if (i == 0 || !asciiWordByte(s[i-1])) && (strings.HasPrefix(rest, "http://") || strings.HasPrefix(rest, "https://") ||
			strings.HasPrefix(rest, "www.")) {
			j := i
			for j < len(s) && s[j] >= 0x21 && s[j] <= 0x7e {
				j++
			}
			links = append(links, s[i:j])
			b.WriteString(" httplink ")
			i = j
		} else {
			b.WriteByte(s[i])
			i++
		}
	}
	return b.String(), links
}

func (l *amLexicon) tokenChar(c rune) bool {
	if c >= 0 && c < 0xc0 {
		return l.token[c]
	}
	return l.symbol.has(c) || l.hider.has(c) || !inRanges(c, l.breaks)
}

// amForm is one reading of a word, looked for only among terms of severity min or more.
type amForm struct {
	s       string
	min     int
	first   rune // -1 for none
	size    int  // code points
	star    bool // holds a '*'
	allowed bool // in the lexicon's allow
	r       []amRun
	rs      []rune
	set     *amRuneSet
}

func (l *amLexicon) form(s string, min int) amForm {
	f := amForm{s: s, min: min, first: -1, size: utf8.RuneCountInString(s), star: strings.IndexByte(s, '*') >= 0,
		allowed: l.allow[s]}
	if s != "" {
		f.first, _ = utf8.DecodeRuneInString(s)
	}
	return f
}

// runs answers the form's letters, each with how many times it comes in a row (worked out once).
func (f *amForm) runs() []amRun {
	if f.r == nil {
		f.r = runsOf(f.s)
	}
	return f.r
}

func (f *amForm) runes() []rune {
	if f.rs == nil {
		f.rs = []rune(f.s)
	}
	return f.rs
}

// chars answers the characters in the form.
func (f *amForm) chars() *amRuneSet {
	if f.set == nil {
		set := runeSetOf(f.s)
		f.set = &set
	}
	return f.set
}

// amWord is a word as the automod reads it: each way it may be read, the likeliest (its plain form) first.
type amWord struct {
	forms []amForm
	// cleared is whether it is within one of the lexicon's allowed phrases ("maine coon"): looked for in no term.
	cleared bool
}

func (w *amWord) plain() string { return w.forms[0].s }

func (w *amWord) withDigits() string {
	for i := range w.forms {
		if hasDigit(w.forms[i].s) {
			return w.forms[i].s
		}
	}
	return ""
}

func (l *amLexicon) lookalike(c rune) (string, bool) {
	if v, ok := l.glyphs.get(c); ok {
		return v, true
	}
	if lc := lower(c); lc != c {
		return l.glyphs.get(lc)
	}
	return "", false
}

// latin answers a word of Latin letters, look-alikes, digits and symbols as the letters it shows.
func (l *amLexicon) latin(s string, leet2 bool) string {
	// a–z are no look-alike, leet or capital: as they are.
	plain := true
	for i := 0; i < len(s) && plain; i++ {
		plain = s[i] >= 'a' && s[i] <= 'z'
	}
	if plain {
		return s
	}
	var b strings.Builder
	b.Grow(len(s))
	for _, c := range s {
		if leet2 {
			if v, ok := l.leet2.get(c); ok {
				b.WriteString(v)
				continue
			}
		}
		if v, ok := l.lookalike(c); ok {
			b.WriteString(v)
		} else if v, ok := l.leet.get(c); ok {
			b.WriteString(v)
		} else {
			b.WriteRune(lower(c))
		}
	}
	return b.String()
}

func (l *amLexicon) respelled(s string) string {
	for _, p := range l.respell {
		s = strings.ReplaceAll(s, p[0], p[1])
	}
	return s
}

// Only restore digits in long, unambiguous slurs, with the first letter and at least three letters shown.
// Keep the surrounding text so the usual allow list, substring and whole-word rules still apply.
func (l *amLexicon) restoreVowels(token string) string {
	if len(token) < 6 || !hasDigit(token) {
		return ""
	}
	tr := runsOf(l.respelled(token))
	var restored []amRun
	var matched []rune
	for _, x := range l.holding {
		if x.c != AutomodSlur || x.s != 4 || x.size < 6 {
			continue
		}
		mr := x.word.r
	nextStart:
		for i := 0; i+len(mr) <= len(tr); i++ {
			if tr[i].c != mr[0].c {
				continue
			}
			matched = matched[:0]
			var shown int32
			masked := false
			for _, m := range mr {
				// A double letter may span two runs, as in "g9".
				for need := m.n; need > 0; {
					j := i + len(matched)
					if j == len(tr) {
						continue nextStart
					}
					t := tr[j]
					if t.c == m.c {
						shown += min(t.n, need)
					} else if !isDigit(t.c) {
						continue nextStart
					} else if v, _ := l.leet.get(t.c); v != string(m.c) {
						if !strings.ContainsRune("aeiou", m.c) {
							continue nextStart
						}
						masked = true
					}
					matched = append(matched, m.c)
					need -= t.n
				}
			}
			if !masked || shown < 3 {
				continue
			}
			if restored == nil {
				restored = slices.Clone(tr)
			}
			for k, c := range matched {
				restored[i+k].c = c
			}
		}
	}
	var b strings.Builder
	for _, r := range restored {
		for range r.n {
			b.WriteRune(r.c)
		}
	}
	return b.String()
}

// loosened answers s with each of the lexicon's loose letters replaced.
func (l *amLexicon) loosened(s string) string {
	any := false
	for _, c := range s {
		if _, ok := l.loose.get(c); ok {
			any = true
			break
		}
	}
	if !any {
		return s
	}
	var b strings.Builder
	for _, c := range s {
		if v, ok := l.loose.get(c); ok {
			b.WriteString(v)
		} else {
			b.WriteRune(c)
		}
	}
	return b.String()
}

// apartOf answers letters set apart by one symbol each ("n*i*g*g*a"): the letters.
func (l *amLexicon) apartOf(s string) (string, bool) {
	if len(s) < 5 {
		return "", false
	}
	_, n := utf8.DecodeRuneInString(s)
	if c1, _ := utf8.DecodeRuneInString(s[n:]); !strings.ContainsRune(l.apart, c1) {
		return "", false
	}
	c := []rune(s)
	if len(c) < 5 || len(c)%2 == 0 {
		return "", false
	}
	var b strings.Builder
	for i, ch := range c {
		if i%2 == 1 {
			if ch != c[1] {
				return "", false
			}
		} else {
			if strings.ContainsRune(l.apart, ch) {
				return "", false
			}
			b.WriteRune(ch)
		}
	}
	return b.String(), true
}

// word answers the readings of a piece of text between spaces and hidden letters: with its markup ("**", "||") gone
// and the stars and bars at its ends trimmed, the likeliest; then with only stars trimmed, and as written, for a bar
// may be an l and a star a hidden letter ("hei|", "*ll"). nil where it reads as nothing.
func (l *amLexicon) word(raw string, min int) *amWord {
	forms := make([]amForm, 0, 3)
	add := func(t string, m int) {
		m = max(m, min)
		if t == "" {
			return
		}
		for i := range forms {
			if forms[i].s == t && forms[i].min <= m {
				return
			}
		}
		forms = append(forms, l.form(t, m))
	}
	variants := [3]string{strings.Trim(strings.ReplaceAll(strings.ReplaceAll(raw, "**", ""), "||", ""), "*|"),
		strings.Trim(raw, "*"), raw}
	for k, v := range variants {
		// A variant read already adds nothing.
		if v == "" || slices.Contains(variants[:k], v) {
			continue
		}
		s := v
		if a, ok := l.apartOf(v); ok {
			s = a
		}
		if hasLatin(s) {
			plain := l.latin(s, false)
			add(plain, 1)
			if hasDigit(s) {
				var b strings.Builder
				for _, c := range s {
					if g, ok := l.lookalike(c); ok {
						b.WriteString(g)
					} else {
						b.WriteRune(lower(c))
					}
				}
				add(b.String(), 1)
				add(l.restoreVowels(b.String()), 3)
			}
			if strings.IndexByte(s, '*') >= 0 {
				add(l.latin(strings.ReplaceAll(s, "*", ""), false), 3)
			}
			add(l.respelled(l.latin(s, true)), 3)
			add(l.loosened(plain), 4)
		} else {
			var b strings.Builder
			for _, c := range s {
				if !l.symbol.has(c) {
					b.WriteRune(lower(c))
				}
			}
			plain := b.String()
			add(plain, 1)
			if plain != "" && !l.allow[plain] {
				var g strings.Builder
				all := true
				for _, c := range s {
					v, ok := l.lookalike(c)
					if !ok {
						all = false
						break
					}
					g.WriteString(v)
				}
				if all {
					add(g.String(), 4)
				}
			}
		}
	}
	if len(forms) == 0 {
		return nil
	}
	return &amWord{forms: forms}
}

// amRead is a text as the automod reads it.
type amRead struct {
	// tokens are its words, in order.
	tokens []*amWord
	// alt is the same, with each word hidden behind marks ("n-gger", "k.i.l.l") one word, and letters written apart
	// ("n i c e") too; nil where it is no different. Its words that are the text's own are the same *amWord.
	alt []*amWord
	// linked are the words of its web addresses.
	linked []*amWord
	// pairs are each two words side by side run together ("nig ger"), for the worst words only.
	pairs    []*amWord
	links    int
	mentions int
	// What the forms of its words, other sequence and linked words start with; those of seven characters or more; and
	// whether any is starred.
	firsts, longFirsts amRuneSet
	starry             bool
}

type amRunItem struct {
	c rune
	w *amWord
}

func (l *amLexicon) read(text string, reversed bool) *amRead {
	s, links := linksOut(l.mapped(text, reversed))
	r := &amRead{links: len(links)}
	var alt []*amWord
	changed := false
	var run []amRunItem
	var pieces []string
	var words []*amWord
	closeRun := func() {
		if len(run) >= 3 {
			var a, b strings.Builder
			for _, x := range run {
				a.WriteString(l.latin(string(x.c), false))
				b.WriteRune(lower(x.c))
			}
			w := &amWord{forms: []amForm{l.form(a.String(), 1)}}
			if b.String() != a.String() {
				w.forms = append(w.forms, l.form(b.String(), 1))
			}
			if restored := l.restoreVowels(b.String()); restored != "" && restored != w.plain() {
				w.forms = append(w.forms, l.form(restored, 3))
			}
			alt = append(alt, w)
			changed = true
		} else {
			for _, x := range run {
				alt = append(alt, x.w)
			}
		}
		run = run[:0]
	}
	chunk := func(c string) {
		if c[0] == '@' {
			c = strings.TrimLeft(c, "@")
			if c == "" {
				return
			}
			r.mentions++
		}
		a := strings.TrimRight(strings.Trim(c, l.hiders), "!")
		if a == "" {
			return
		}
		pieces = pieces[:0]
		from := -1
		for i, ch := range a {
			if l.hider.has(ch) {
				if from >= 0 {
					pieces = append(pieces, a[from:i])
				}
				from = -1
			} else if from < 0 {
				from = i
			}
		}
		if from >= 0 {
			pieces = append(pieces, a[from:])
		}
		if len(pieces) == 0 {
			return
		}
		words = words[:0]
		for _, p := range pieces {
			w := l.word(p, 1)
			words = append(words, w)
			if w != nil {
				r.tokens = append(r.tokens, w)
			}
		}
		if len(pieces) > 1 {
			closeRun()
			var forms []amForm
			if g := l.word(strings.Join(pieces, ""), 3); g != nil {
				forms = append(forms, g.forms...)
			}
			starred := strings.Map(func(ch rune) rune {
				if l.hider.has(ch) {
					return '*'
				}
				return ch
			}, a)
			if st := l.word(starred, 3); st != nil {
				forms = append(forms, st.forms...)
			}
			if len(forms) > 0 {
				alt = append(alt, &amWord{forms: forms})
			}
			changed = true
		} else if words[0] != nil {
			one := pieces[0]
			c0, size := utf8.DecodeRuneInString(one)
			_, leet := l.leet.get(c0)
			if size == len(one) && (leet || isDigit(c0) || isLatin(c0) || c0 >= 0xc0) {
				run = append(run, amRunItem{c0, words[0]})
			} else {
				closeRun()
				alt = append(alt, words[0])
			}
		}
	}
	start := -1
	for i, ch := range s {
		if l.tokenChar(ch) {
			if start < 0 {
				start = i
			}
		} else if start >= 0 {
			chunk(s[start:i])
			start = -1
		}
	}
	if start >= 0 {
		chunk(s[start:])
	}
	closeRun()
	// The lexicon's allowed phrases: their words are looked for in no term.
	for _, phrase := range l.allowPhrases {
		for i := 0; i+len(phrase) <= len(r.tokens); i++ {
			if wordsAre(r.tokens[i:i+len(phrase)], phrase) {
				for k := range phrase {
					r.tokens[i+k].cleared = true
				}
			}
		}
	}
	for _, link := range links {
		for _, piece := range strings.FieldsFunc(link, func(c rune) bool { return !isLatin(c) && !isDigit(c) }) {
			if w := l.word(piece, 4); w != nil {
				r.linked = append(r.linked, w)
			}
		}
	}
	// Each two words side by side, run together.
	seqs := [][]*amWord{r.tokens}
	if changed {
		r.alt = alt
		seqs = append(seqs, alt)
	}
	for _, seq := range [][]*amWord{r.tokens, r.alt, r.linked} {
		for _, w := range seq {
			for k := range w.forms {
				f := &w.forms[k]
				r.firsts.add(f.first)
				if f.size >= gluedPhrase {
					r.longFirsts.add(f.first)
				}
				r.starry = r.starry || f.star
			}
		}
	}
	for _, seq := range seqs {
		for i := 0; i+1 < len(seq); i++ {
			a, b := seq[i], seq[i+1]
			if a.cleared || b.cleared {
				continue
			}
			w := &amWord{forms: []amForm{l.form(a.plain()+b.plain(), 4)}}
			da, db := a.withDigits(), b.withDigits()
			if da != "" || db != "" {
				if da == "" {
					da = a.plain()
				}
				if db == "" {
					db = b.plain()
				}
				if restored := l.restoreVowels(da + db); restored != "" && restored != w.plain() {
					w.forms = append(w.forms, l.form(restored, 4))
				}
			}
			r.pairs = append(r.pairs, w)
		}
	}
	return r
}

// wordsAre says whether the plain forms of ws are words.
func wordsAre(ws []*amWord, words []string) bool {
	for k, w := range words {
		if ws[k].plain() != w {
			return false
		}
	}
	return true
}

// --- matching ------------------------------------------------------------------------------------------------------

func fits(tr []amRun, at int, mr []amRun) bool {
	for k, m := range mr {
		if t := tr[at+k]; t.c != m.c || t.n < m.n {
			return false
		}
	}
	return true
}

// isWord says whether f is p, its letters repeated or not, with nothing after it but one of suffixes.
func isWord(f *amForm, p *amPat, suffixes []string) bool {
	if f.first != p.first || p.s == "" || f.allowed {
		return false
	}
	tr, mr := f.runs(), p.r
	if len(tr) < len(mr) || !fits(tr, 0, mr) {
		return false
	}
	return len(tr) == len(mr) || slices.Contains(suffixes, f.s[tr[len(mr)].at:])
}

// holds says whether p is somewhere in f, its letters repeated or not.
func holds(f *amForm, p *amPat) bool {
	if f.allowed {
		return false
	}
	tr, mr := f.runs(), p.r
	for i := 0; i+len(mr) <= len(tr); i++ {
		if fits(tr, i, mr) {
			return true
		}
	}
	return false
}

// starredRunes says whether a is b with some of its letters starred out ("n*gger"), two letters at least showing.
func starredRunes(a, b []rune) bool {
	if len(a) != len(b) {
		return false
	}
	shown, star := 0, false
	for i, c := range a {
		if c == '*' {
			star = true
			continue
		}
		if c != b[i] {
			return false
		}
		shown++
	}
	return star && shown >= 2
}

func starred(f *amForm, p *amPat) bool {
	return f.star && f.size == len(p.rs) && starredRunes(f.runes(), p.rs)
}

// starredInside says whether f holds p with some of its letters starred out.
func starredInside(f *amForm, p *amPat) bool {
	if !f.star {
		return false
	}
	fr, n := f.runes(), len(p.rs)
	for i := 0; i+n <= len(fr); i++ {
		if starredRunes(fr[i:i+n], p.rs) {
			return true
		}
	}
	return false
}

// negated says whether the words just before at say the opposite ("don't", "never").
func (l *amLexicon) negated(seq []*amWord, at int) bool {
	for _, n := range l.negations {
		if at >= len(n) && wordsAre(seq[at-len(n):at], n) {
			return true
		}
	}
	return false
}

// gluedPhraseFrom: form, from its code point i, holds x's words k onward run together; the phrase from from to its end
// seven code points at least and, unless inside, followed by nothing but one of x's suffixes.
func gluedPhraseFrom(form []rune, x *amTerm, inside bool, from, i, k int) bool {
	if k == len(x.phrase) {
		return i-from >= gluedPhrase && (inside || i == len(form) || slices.Contains(x.sx, string(form[i:])))
	}
	// Each choice that may come here starts with form[i].
	if i >= len(form) {
		return false
	}
	for _, w := range x.phrase[k].startingWith(form[i]) {
		if n := len(w.rs); n > 0 && i+n <= len(form) && slices.Equal(form[i:i+n], w.rs) &&
			gluedPhraseFrom(form, x, inside, from, i+n, k+1) {
			return true
		}
	}
	return false
}

// gluedPhrase is the shortest a word run together from a phrase's words is read as that phrase.
const gluedPhrase = 7

// isGluedPhrase says whether form is the words of phrase x run together ("killyourself"), with nothing after them but
// one of its suffixes; or, inside, holds them somewhere.
func isGluedPhrase(form []rune, x *amTerm, inside bool) bool {
	if !x.glue {
		return false
	}
	if !inside {
		return len(form) > 0 && (x.firsts == nil || x.firsts.has(form[0])) && gluedPhraseFrom(form, x, false, 0, 0, 0)
	}
	for i := 0; i+gluedPhrase <= len(form); i++ {
		if (x.firsts == nil || x.firsts.has(form[i])) && gluedPhraseFrom(form, x, true, i, i, 0) {
			return true
		}
	}
	return false
}

// How a sequence of words is looked in: a text's own (where a "don't" before takes a find back), or for the worst only.
const (
	amText = iota
	amLinked
	amPairs
)

type amSeq struct {
	ws   []*amWord
	kind int
}

// amHits are the terms found in a text, each with what to show for it.
type amHits struct {
	found []uint64 // by the term's place in the lexicon
	list  []amHit
}

type amHit struct {
	i int
	m string
}

func (h *amHits) has(i int) bool { return h.found[i>>6]&(1<<(i&63)) != 0 }

func (h *amHits) set(i int, m string) {
	h.found[i>>6] |= 1 << (i & 63)
	h.list = append(h.list, amHit{i, m})
}

// wordsFound adds to hit each one-word term found in r, with what to show for it.
func (l *amLexicon) wordsFound(r *amRead, hit *amHits) {
	seqs := [4]amSeq{{r.tokens, amText}, {r.alt, amText}, {r.linked, amLinked}, {r.pairs, amPairs}}
	for _, q := range seqs {
		kind := q.kind
		may := func(x *amTerm, f *amForm) bool {
			return !hit.has(x.i) && f.min <= x.s &&
				(kind == amText || (x.s >= 4 && (kind == amLinked || (x.x && x.size >= 6))))
		}
		for i, w := range q.ws {
			if w.cleared {
				continue
			}
			take := func(x *amTerm) {
				if kind == amText && x.negatable && l.negated(q.ws, i) {
					return
				}
				hit.set(x.i, x.hidden)
			}
			for k := range w.forms {
				f := &w.forms[k]
				for _, x := range l.byFirstOf(f.first) {
					if may(x, f) && isWord(f, &x.word, x.sx) {
						take(x)
					}
				}
				if kind == amText && f.min < 4 {
					for _, x := range l.holding {
						if may(x, f) && holds(f, &x.word) {
							take(x)
						}
					}
				}
				if f.star {
					for _, x := range l.byLength[f.size] {
						if may(x, f) && starred(f, &x.word) {
							take(x)
						}
					}
				}
			}
		}
	}
}

// wordMay says whether w may be one of c's choices in a term of severity s.
func (l *amLexicon) wordMay(w *amWord, c *amChoice, s int) bool {
	if w.cleared {
		return false
	}
	for k := range w.forms {
		f := &w.forms[k]
		if f.min > s {
			continue
		}
		if c.any {
			return true
		}
		// A choice is only ever this word where it starts as the word does, or the word is starred.
		alts := c.alts
		if !f.star {
			alts = c.startingWith(f.first)
		}
		for a := range alts {
			if isWord(f, &alts[a], l.suffixes) || starred(f, &alts[a]) {
				return true
			}
		}
	}
	return false
}

// phraseFound answers phrase x in r, as it was found there.
func (l *amLexicon) phraseFound(r *amRead, x *amTerm) (string, bool) {
	// A phrase can only start at a word one of whose forms starts as its first word may, or is starred; and is only
	// read run together from a form of seven characters or more.
	if x.firsts != nil && !r.starry && !x.firsts.meets(&r.firsts) {
		return "", false
	}
	s := x.s
	type seqOf struct {
		ws  []*amWord
		neg bool
	}
	seqs := [3]seqOf{{r.tokens, x.negatable}, {r.alt, x.negatable}}
	if s >= 4 {
		seqs[2] = seqOf{r.linked, false}
	}
	starts := func(w *amWord) bool {
		if x.firsts == nil {
			return true
		}
		for k := range w.forms {
			if f := &w.forms[k]; f.min <= s && (x.firsts.has(f.first) || f.star) {
				return true
			}
		}
		return false
	}
	n := len(x.phrase)
	for _, q := range seqs {
		for i := 0; i+n <= len(q.ws); i++ {
			if !starts(q.ws[i]) {
				continue
			}
			all := true
			for k := 0; k < n && all; k++ {
				all = l.wordMay(q.ws[i+k], &x.phrase[k], s)
			}
			if !all || (q.neg && l.negated(q.ws, i)) {
				continue
			}
			words := make([]string, n)
			for k := range words {
				words[k] = q.ws[i+k].plain()
			}
			return strings.Join(words, " "), true
		}
	}
	if s < 3 || !x.glue || (x.firsts != nil && !x.firsts.meets(&r.longFirsts)) {
		return "", false
	}
	for _, q := range seqs {
		for i, w := range q.ws {
			if w.cleared {
				continue
			}
			for k := range w.forms {
				f := &w.forms[k]
				// (The JavaScript counts UTF-16 units here, only to pass over forms too short; it comes to the same.)
				if f.min > s || f.size < gluedPhrase || (x.firsts != nil && !x.firsts.has(f.first)) {
					continue
				}
				if isGluedPhrase(f.runes(), x, false) && !(q.neg && l.negated(q.ws, i)) {
					return f.s, true
				}
			}
		}
	}
	return "", false
}

// hidden answers a word with its middle letters hidden: "n****r".
func hidden(word string) string {
	c := []rune(word)
	if len(c) <= 2 {
		return word
	}
	return string(c[0]) + strings.Repeat("*", len(c)-2) + string(c[len(c)-1])
}

// ownFound answers one of a space's own words or phrases in r, read as a message's are.
func (l *amLexicon) ownFound(r *amRead, phrase string) (string, bool) {
	tokens := l.read(phrase, false).tokens
	if len(tokens) == 0 {
		return "", false
	}
	w := make([]amPat, len(tokens))
	for i, t := range tokens {
		w[i] = patOf(t.plain())
	}
	seqs := [][]*amWord{r.tokens}
	if r.alt != nil {
		seqs = append(seqs, r.alt)
	}
	anyForm := func(x *amWord, p *amPat, suffixes []string) bool {
		for k := range x.forms {
			if isWord(&x.forms[k], p, suffixes) {
				return true
			}
		}
		return false
	}
	if len(w) == 1 {
		for _, seq := range seqs {
			for _, x := range seq {
				if anyForm(x, &w[0], l.suffixes) {
					return hidden(w[0].s), true
				}
			}
		}
		return "", false
	}
	for _, seq := range seqs {
		for i := 0; i+len(w) <= len(seq); i++ {
			all := true
			for k := 0; k < len(w) && all; k++ {
				all = anyForm(seq[i+k], &w[k], nil)
			}
			if all {
				words := make([]string, len(w))
				for k := range w {
					words[k] = w[k].s
				}
				return strings.Join(words, " "), true
			}
		}
	}
	return "", false
}

// AutomodCheck answers what becomes of text under rules ([AutomodDefault] for a space that has set none).
func AutomodCheck(text string, rules AutomodRules) AutomodVerdict {
	if rules.Level == AutomodOff {
		return AutomodVerdict{Action: AutomodAllow}
	}
	l := automodLexicon()
	v := l.checked(l.read(text, false), rules)
	// A right-to-left override shows what follows it the other way round: read so too, and the harder verdict holds.
	if !strings.ContainsRune(text, rlOverride) {
		return v
	}
	w := l.checked(l.read(text, true), rules)
	if actionRank(w.Action) > actionRank(v.Action) || (w.Action == v.Action && w.Severity > v.Severity) {
		return w
	}
	return v
}

func (l *amLexicon) checked(r *amRead, rules AutomodRules) AutomodVerdict {
	var reasons []AutomodReason
	add := func(category AutomodCategory, severity int, match string) {
		if severity > 0 {
			reasons = append(reasons, AutomodReason{category, severity, match})
		}
	}
	// Each term found, with what to show for it, added in the lexicon's order.
	hit := &amHits{found: make([]uint64, (len(l.terms)+63)/64)}
	l.wordsFound(r, hit)
	for _, x := range l.phrases {
		if m, ok := l.phraseFound(r, x); ok {
			hit.set(x.i, m)
		}
	}
	slices.SortFunc(hit.list, func(a, b amHit) int { return a.i - b.i })
	for _, h := range hit.list {
		add(l.terms[h.i].c, l.terms[h.i].s, h.m)
	}
	anyOf := func(group []amPat) bool {
		for _, w := range r.tokens {
			for k := range group {
				if isWord(&w.forms[0], &group[k], l.suffixes) {
					return true
				}
			}
		}
		return false
	}
	for _, combo := range l.combos {
		if !slices.ContainsFunc(combo.all, func(g []amPat) bool { return !anyOf(g) }) &&
			!slices.ContainsFunc(combo.none, anyOf) {
			add(combo.c, combo.s, "scam")
		}
	}
	if r.links >= l.links {
		add(AutomodSpam, 2, "links")
	}
	if r.mentions >= l.mentions {
		add(AutomodSpam, 3, "mentions")
	}
	seen := map[string]int{}
	for _, w := range r.tokens {
		if w.forms[0].size >= 2 {
			seen[w.plain()]++
		}
	}
	for _, n := range seen {
		if n >= l.repeat {
			add(AutomodSpam, 2, "repeat")
			break
		}
	}
	for _, own := range []struct {
		words    []string
		severity int
	}{{rules.Hold, 3}, {rules.Block, 4}} {
		for _, w := range own.words {
			if m, ok := l.ownFound(r, w); ok {
				add(AutomodCustom, own.severity, m)
			}
		}
	}
	// Abuse aimed at someone ("you", "ur", an @mention) weighs one more, up to held; never less.
	if r.mentions > 0 || slices.ContainsFunc(r.tokens, func(w *amWord) bool { return l.you[w.plain()] }) {
		for i := range reasons {
			if reasons[i].Category == AutomodHarassment {
				reasons[i].Severity = max(reasons[i].Severity, min(reasons[i].Severity+1, 3))
			}
		}
	}
	sort.SliceStable(reasons, func(i, j int) bool { return reasons[i].Severity > reasons[j].Severity })
	severity := 0
	if len(reasons) > 0 {
		severity = reasons[0].Severity
	}
	lv, ok := l.levels[rules.Level]
	if !ok {
		lv = l.levels[AutomodStandard]
	}
	// Each thing found is weighed by its kind's own setting where the owner chose one, else by the level; the message
	// goes the hardest way any of them does.
	action := AutomodAllow
	for _, x := range reasons {
		a, set := rules.Kinds[x.Category]
		if !set || !validAction(string(a)) {
			a = AutomodAllow
			if x.Severity >= lv.block {
				a = AutomodBlock
			} else if x.Severity >= lv.hold {
				a = AutomodHold
			}
		}
		if actionRank(a) > actionRank(action) {
			action = a
		}
	}
	return AutomodVerdict{Action: action, Severity: severity, Reasons: reasons}
}

// AutomodCheckName answers whether name is one to show under rules ([AutomodDefault] for a space that has set none).
func AutomodCheckName(name string, rules AutomodRules) AutomodNameVerdict {
	fine := AutomodNameVerdict{OK: true}
	if rules.Level == AutomodOff || !rules.Names {
		return fine
	}
	l := automodLexicon()
	v := l.nameChecked(l.read(name, false), rules)
	if v.OK && strings.ContainsRune(name, rlOverride) {
		return l.nameChecked(l.read(name, true), rules)
	}
	return v
}

func (l *amLexicon) nameChecked(r *amRead, rules AutomodRules) AutomodNameVerdict {
	fine := AutomodNameVerdict{OK: true}
	if len(r.tokens) == 0 {
		return fine
	}
	// The name's words each way they read, and all of them run together.
	var forms []amForm
	addForm := func(f amForm) {
		if f.s == "" {
			return
		}
		for i := range forms {
			if forms[i].s == f.s && forms[i].min <= f.min {
				return
			}
		}
		forms = append(forms, f)
	}
	// A word an allowed phrase cleared ("maine coon") is left out, as in a message.
	for _, seq := range [][]*amWord{r.tokens, r.alt, r.linked} {
		for _, w := range seq {
			if w.cleared {
				continue
			}
			for _, f := range w.forms {
				addForm(f)
			}
		}
	}
	joined := func(pick func(w *amWord) *amForm) string {
		var b strings.Builder
		for _, w := range r.tokens {
			if !w.cleared {
				b.WriteString(pick(w).s)
			}
		}
		return b.String()
	}
	addForm(l.form(joined(func(w *amWord) *amForm { return &w.forms[0] }), 1))
	alternate := joined(func(w *amWord) *amForm {
		for k := 1; k < len(w.forms); k++ {
			if w.forms[k].min <= 1 {
				return &w.forms[k]
			}
		}
		return &w.forms[0]
	})
	addForm(l.form(alternate, 1))
	addForm(l.form(l.restoreVowels(alternate), 3))
	addForm(l.form(joined(func(w *amWord) *amForm {
		for k := range w.forms {
			if w.forms[k].min == 3 {
				return &w.forms[k]
			}
		}
		return &w.forms[0]
	}), 3))
	var firsts amRuneSet
	starry := false
	for i := range forms {
		firsts.add(forms[i].first)
		starry = starry || forms[i].star
	}
	hit := func(x *amTerm) bool {
		s := max(x.s, 1)
		if x.n == "sub" && len(x.flat.rs) >= 4 {
			for i := range forms {
				f := &forms[i]
				if f.min > s {
					continue
				}
				if f.min < 4 {
					if holds(f, &x.flat) || (x.s >= 3 && starredInside(f, &x.flat)) {
						return true
					}
				} else if isWord(f, &x.flat, x.sx) {
					return true
				}
			}
			return false
		}
		if !firsts.has(x.flat.first) && !starry {
			return false
		}
		for i := range forms {
			f := &forms[i]
			if f.min <= s && (isWord(f, &x.flat, x.sx) || (x.s >= 3 && starred(f, &x.flat))) {
				return true
			}
		}
		return false
	}
	for i := range l.terms {
		x := &l.terms[i]
		if rules.Kinds[x.c] == AutomodAllow {
			continue
		}
		if x.n != "" && !x.set && hit(x) {
			return AutomodNameVerdict{Category: x.c, Match: x.flatShow}
		}
		if x.s >= 4 && x.phrase != nil && x.glue {
			for k := range forms {
				if f := &forms[k]; f.min <= x.s && f.size >= gluedPhrase && f.chars().meets(x.firsts) &&
					isGluedPhrase(f.runes(), x, true) {
					return AutomodNameVerdict{Category: x.c, Match: hidden(f.s)}
				}
			}
		}
	}
	for _, w := range rules.Block {
		var b strings.Builder
		for _, t := range l.read(w, false).tokens {
			b.WriteString(t.plain())
		}
		if flat := patOf(b.String()); flat.s != "" {
			for i := range forms {
				if holds(&forms[i], &flat) {
					return AutomodNameVerdict{Category: AutomodCustom, Match: hidden(flat.s)}
				}
			}
		}
	}
	return fine
}

// AutomodStandIn answers what a name not fit to show is shown as: "Member" and the first four letters of the id.
func AutomodStandIn(id string) string { return "Member " + firstRunes(id, 4) }

// --- the signed pieces ---------------------------------------------------------------------------------------------
//
// Kept beside the roster as a space's description is, never in it: an older build rebuilds a roster's signed bytes
// from the fields it knows, so a new field there would have it refuse every roster.

func isLowerHex(s string, n int) bool {
	if len(s) != n {
		return false
	}
	for i := 0; i < len(s); i++ {
		if c := s[i]; !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return false
		}
	}
	return true
}

// isObject says whether v is what JavaScript calls an object (an array too), and not null.
func isObject(v any) bool {
	switch v.(type) {
	case Obj, map[string]any, []any:
		return true
	}
	return false
}

// utf16Len answers a string's length as JavaScript counts it.
func utf16Len(s string) int {
	n := 0
	for _, r := range s {
		if r >= 0x10000 {
			n += 2
		} else {
			n++
		}
	}
	return n
}

func signedBy(keyHex, by string, message []byte, sigHex string) bool {
	k, err1 := hex.DecodeString(keyHex)
	sig, err2 := hex.DecodeString(sigHex)
	return err1 == nil && err2 == nil && IDOf(k) == by && Verify(k, message, sig)
}

// SpaceAutomod is a space's automod rules as its owner or an admin set them, numbered and signed. On the wire:
// {t: "automod", a: {r, v, by, k, s}}.
type SpaceAutomod struct {
	Rules AutomodRules
	// Version: the newest wins; at the same version, the signature that sorts last.
	Version int64
	// By, ByKey and Sig are who signed it, their public key and the signature.
	By, ByKey, Sig string
	// Epoch is 0 for the rules an admin set before the owner ever did. Only the owner starts one, and rules of a later
	// one win whatever the versions, so no admin's version can keep the owner from setting them.
	Epoch int64
	// EpochSig is the owner's signature over the epoch (128 hex), where the epoch is above 0; "" where it is 0.
	EpochSig string
}

// SpaceAutomodEpochMessage answers the message an owner (their key, hex) signs to start an epoch of the rules of the
// space whose chat room is room.
func SpaceAutomodEpochMessage(owner, room string, epoch int64) []byte {
	return []byte("ghost-hangout automod epoch|" + owner + "|" + room + "|" + strconv.FormatInt(epoch, 10))
}

// SignSpaceAutomod signs rules (as every reader will read them) as version, for the space whose chat room is room.
func SignSpaceAutomod(room string, rules AutomodRules, version int64, keys *Keys) *SpaceAutomod {
	return signSpaceAutomodIn(room, rules, version, 0, "", keys)
}

func signSpaceAutomodIn(room string, rules AutomodRules, version, epoch int64, epochSig string, keys *Keys) *SpaceAutomod {
	a := &SpaceAutomod{Rules: rules.normalized(), Version: version, By: keys.ID(), ByKey: keys.PublicHex(), Epoch: epoch, EpochSig: epochSig}
	a.Sig = hex.EncodeToString(keys.Sign(a.SignedBytes(room)))
	return a
}

// NextSpaceAutomod signs the rules to follow before (nil: none): the owner starts a new epoch, numbered by the clock
// (now, in milliseconds) so that it is later than any they began and no longer hold; an admin goes on in the one held.
// nil where an admin would have to go past the highest version: only the owner can set them then.
func NextSpaceAutomod(room string, rules AutomodRules, before *SpaceAutomod, owner bool, keys *Keys, now uint64) *SpaceAutomod {
	if before == nil {
		before = &SpaceAutomod{}
	}
	if owner {
		epoch := max(int64(now), before.Epoch+1)
		es := keys.Sign(SpaceAutomodEpochMessage(keys.PublicHex(), room, epoch))
		return signSpaceAutomodIn(room, rules, 1, epoch, hex.EncodeToString(es), keys)
	}
	if before.Version >= TimeMost {
		return nil
	}
	return signSpaceAutomodIn(room, rules, before.Version+1, before.Epoch, before.EpochSig, keys)
}

// SignedBytes answers what it signs in the space whose chat room is room: "ghost-hangout automod|" and
// {c, r, v, by, k}, then e and es where there is an epoch, naming the room so rules can't be carried to another space.
func (a *SpaceAutomod) SignedBytes(room string) []byte {
	body := Obj{{"c", room}, {"r", a.Rules.JSON()}, {"v", a.Version}, {"by", a.By}, {"k", a.ByKey}}
	if a.Epoch > 0 {
		body = append(body, Obj{{"e", a.Epoch}, {"es", a.EpochSig}}...)
	}
	return append([]byte("ghost-hangout automod|"), JSON(body)...)
}

// JSON answers it as said: {r, v, by, k, s}, and e and es where there is an epoch.
func (a *SpaceAutomod) JSON() Obj {
	o := Obj{{"r", a.Rules.JSON()}, {"v", a.Version}, {"by", a.By}, {"k", a.ByKey}, {"s", a.Sig}}
	if a.Epoch > 0 {
		o = append(o, Obj{{"e", a.Epoch}, {"es", a.EpochSig}}...)
	}
	return o
}

// SpaceAutomodFromJSON reads it from the wire; nil where a field is missing or the version is below 1. Not yet checked:
// [SpaceAutomod.TrustedFor].
func SpaceAutomodFromJSON(j any) *SpaceAutomod {
	o, ok := j.(Obj)
	if !ok {
		return nil
	}
	v, ok := intIn(o, "v", 1, TimeMost)
	by, ok2 := o.Str("by")
	k, _ := o.Str("k")
	s, _ := o.Str("s")
	if !ok || !ok2 || !isLowerHex(k, 66) || !isLowerHex(s, 128) || !isObject(o.Get("r")) {
		return nil
	}
	a := &SpaceAutomod{Rules: AutomodRulesFromJSON(o.Get("r")), Version: v, By: by, ByKey: k, Sig: s}
	// An epoch is above 0 and signed, or not there at all.
	if slices.ContainsFunc(o, func(f Field) bool { return f.Key == "e" || f.Key == "es" }) {
		e, ok := intIn(o, "e", 1, TimeMost)
		es, _ := o.Str("es")
		if !ok || !isLowerHex(es, 128) {
			return nil
		}
		a.Epoch, a.EpochSig = e, es
	}
	return a
}

// SignedIn says whether it is signed by the key it names, in the space whose chat room is room, and its epoch by the
// owner of roster.
func (a *SpaceAutomod) SignedIn(room string, roster *Roster) bool {
	if !signedBy(a.ByKey, a.By, a.SignedBytes(room), a.Sig) {
		return false
	}
	if a.Epoch == 0 {
		return a.EpochSig == ""
	}
	owner, err := hex.DecodeString(roster.Owner)
	es, err2 := hex.DecodeString(a.EpochSig)
	return a.Epoch > 0 && err == nil && err2 == nil && Verify(owner, SpaceAutomodEpochMessage(roster.Owner, room, a.Epoch), es)
}

// TrustedFor says whether it is signed rightly ([SpaceAutomod.SignedIn]), by the space's owner or an admin
// ([Roster.CanManage]).
func (a *SpaceAutomod) TrustedFor(room string, roster *Roster) bool {
	return roster.CanManage(a.By) && a.SignedIn(room, roster)
}

func (a *SpaceAutomod) clone() *SpaceAutomod {
	c := *a
	c.Rules = a.Rules.clone()
	return &c
}

// AutomodWords answers what an approval holds of a message's words ([AutomodText]): their SHA-256, in hex.
func AutomodWords(text string) string {
	h := sha256.Sum256([]byte(text))
	return hex.EncodeToString(h[:])
}

// AutomodApproval is a moderator letting a held message through, as it stood when edited at Edited (0: never edited),
// with the words it had then: other words under the same id and time are not let through.
// On the wire: {t: "amok", a: {m, e, by, k, h, s}}.
type AutomodApproval struct {
	ID     string
	Edited uint64
	// By, ByKey and Sig are who signed it, their public key and the signature.
	By, ByKey, Sig string
	// Words is the SHA-256 of what the automod read of it ([AutomodWords]), 64 hex.
	Words string
}

// SignAutomodApproval signs letting message id through as it stood when edited at edited, in the space whose chat
// room is room. text is what the automod read of it: [AutomodText].
func SignAutomodApproval(room, id string, edited uint64, text string, keys *Keys) *AutomodApproval {
	a := &AutomodApproval{ID: id, Edited: edited, By: keys.ID(), ByKey: keys.PublicHex(), Words: AutomodWords(text)}
	a.Sig = hex.EncodeToString(keys.Sign(a.SignedBytes(room)))
	return a
}

// SignedBytes answers what it signs in the space whose chat room is room: "ghost-hangout automod ok|" and
// {c, m, e, by, k, h}.
func (a *AutomodApproval) SignedBytes(room string) []byte {
	body := Obj{{"c", room}, {"m", a.ID}, {"e", a.Edited}, {"by", a.By}, {"k", a.ByKey}, {"h", a.Words}}
	return append([]byte("ghost-hangout automod ok|"), JSON(body)...)
}

// JSON answers it as said: {m, e, by, k, h, s}.
func (a *AutomodApproval) JSON() Obj {
	return Obj{{"m", a.ID}, {"e", a.Edited}, {"by", a.By}, {"k", a.ByKey}, {"h", a.Words}, {"s", a.Sig}}
}

// Covers says whether it is of a message that says text (what the automod reads of it) and was last edited at edited.
func (a *AutomodApproval) Covers(edited uint64, text string) bool {
	return a.Edited >= edited && a.Words == AutomodWords(text)
}

// AutomodApprovalFromJSON reads it from the wire; nil where a field is missing or wrong.
func AutomodApprovalFromJSON(j any) *AutomodApproval {
	o, ok := j.(Obj)
	if !ok {
		return nil
	}
	m, ok := o.Str("m")
	if !ok || m == "" || utf8.RuneCountInString(m) > 64 {
		return nil
	}
	e, ok := timeIn(o, "e")
	by, ok2 := o.Str("by")
	k, _ := o.Str("k")
	s, _ := o.Str("s")
	h, _ := o.Str("h")
	if !ok || !ok2 || !isLowerHex(k, 66) || !isLowerHex(h, 64) || !isLowerHex(s, 128) {
		return nil
	}
	return &AutomodApproval{ID: m, Edited: e, By: by, ByKey: k, Words: h, Sig: s}
}

// SignedIn says whether it is signed by the key it names, in the space whose chat room is room.
func (a *AutomodApproval) SignedIn(room string) bool {
	return signedBy(a.ByKey, a.By, a.SignedBytes(room), a.Sig)
}

// CountsFor says whether its signer may let writer's messages through: the owner, or one who manages messages above
// them.
func (a *AutomodApproval) CountsFor(writer string, roster *Roster) bool {
	return roster.IsOwner(a.By) || (roster.Can(a.By, PermManageMessages) && roster.Outranks(a.By, writer))
}
