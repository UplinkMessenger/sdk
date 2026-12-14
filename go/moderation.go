package uplink

// Moderation (PROTOCOL.md, "Moderation"): who may act on whom by the roster held, and what a reader keeps of the signed
// packets that hide a message for review ("hide"), time a member out ("tmo"), ban without signing the roster ("ban")
// and say where reports go ("rkeys"). The chat ([SpaceChat]) says and hears them. As js/src/moderation.ts.

import (
	"encoding/hex"
	"errors"
	"math"
	"slices"
	"strings"
)

const (
	// TimeoutForever is a timeout that lasts until it is lifted: 2^53 − 1.
	TimeoutForever uint64 = TimeMost
	// ReportKeysMost is the most keys reports go to.
	ReportKeysMost = 8
	// ReportsPerMinute is the most reports a library sends in a minute, in one space.
	ReportsPerMinute = 10
	// ReasonMost is the most characters of a reason given with a timeout or a ban.
	ReasonMost = 200
	// NoteMost is the most characters of a report's note.
	NoteMost = 500
	// The most signers whose hide switches are kept on one message; messages whose hide switches are kept; "tmo" (or
	// "ban") packets kept for one member and scope; members (and scopes) whose are kept; messages kept aside because
	// their writer was timed out when they wrote them; reports a receiver keeps; signers whose report key lists are
	// kept.
	hideSignersMost    = 20
	hideMessagesMost   = 5000
	modPacketsMost     = 64
	modMembersMost     = 10_000
	timedOutAsideMost  = 1000
	reportsKeptMost    = 5000
	reportSignersMost  = 64
	reportsMinuteMs    = 60_000
	reportKeyLabel     = "uplink report"
	reportHeaderLength = 33
)

// ReportReason is what a report says is wrong.
type ReportReason string

// The reasons.
const (
	ReportSpam          ReportReason = "spam"
	ReportAbuse         ReportReason = "abuse"
	ReportScam          ReportReason = "scam"
	ReportImpersonation ReportReason = "impersonation"
	ReportOther         ReportReason = "other"
)

// ReportReasons are the reasons a report may give, in order.
var ReportReasons = []ReportReason{ReportSpam, ReportAbuse, ReportScam, ReportImpersonation, ReportOther}

// --- who may -------------------------------------------------------------------------------------------------------

// MayDeleteBy says whether by may delete a message writer wrote: its writer, the owner, or one above the writer who
// manages messages.
func MayDeleteBy(r *Roster, by, writer string) bool {
	return by == writer || above(r, by, writer)
}

// MayHideBy says whether by may hide a message writer wrote for review: as deleting, never one's own.
func MayHideBy(r *Roster, by, writer string) bool {
	return by != writer && above(r, by, writer)
}

// MayTimeoutBy says whether by may time to out: the owner, or one above them who may mute others.
func MayTimeoutBy(r *Roster, by, to string) bool {
	return by != to && !r.IsOwner(to) && (r.IsOwner(by) || (r.Can(by, PermMuteOthers) && r.Outranks(by, to)))
}

// MayBanBy says whether by may ban to: the owner, or one above them who may ban. Judged by the roster's own bans alone
// (not by "ban" packets), so that two "ban" packets never decide each other.
func MayBanBy(r *Roster, by, to string) bool {
	if by == to || r.IsOwner(to) {
		return false
	}
	if r.IsOwner(by) {
		return true
	}
	return r.HasOwner() && !r.Banned[by] && r.RoleOf(by).Perms[PermBan] && r.Outranks(by, to)
}

// MayRemoveBy says whether by may put to out of a room open to anyone with its link: one above them who may remove
// members.
func MayRemoveBy(r *Roster, by, to string) bool {
	return r.Can(by, PermRemoveMembers) && r.Outranks(by, to)
}

// MaySetRoleBy says whether by may give to role: the owner or an admin; admin only the owner gives; nobody changes the
// owner's.
func MaySetRoleBy(r *Roster, by, to, role string) bool {
	if !r.CanManage(by) || r.IsOwner(to) {
		return false
	}
	return role != RoleAdmin || r.IsOwner(by)
}

// MaySetReportKeysBy says whether by may say where reports go: the owner, or an admin.
func MaySetReportKeysBy(r *Roster, by string) bool { return r.CanManage(by) }

// --- what a reader keeps -------------------------------------------------------------------------------------------

// hideSwitch is a signed switch hiding message id for review (on), or showing it again.
type hideSwitch struct {
	id, by string
	on     bool
	at     uint64
	packet string
}

// Timeout is a signed timeout of Member, in Channel ("" everywhere), until Until (0: lifted).
type Timeout struct {
	Member string
	// Channel is the channel it holds in; "" for the whole group, or a space with no channels.
	Channel string
	// Until is when it ends, in milliseconds since 1970 ([TimeoutForever]: when it is lifted); 0 where it lifts one.
	Until uint64
	At    uint64
	By    string
	// Reason is as its signer gave it; "" where none.
	Reason string
	packet string
}

func (t *Timeout) stamp() (uint64, string) { return t.At, t.packet }

// banSwitch is a signed ban of member to (on), or its lifting, by one who may ban but may not sign the roster.
type banSwitch struct {
	to     string
	on     bool
	at     uint64
	by     string
	reason string
	packet string
}

func (b *banSwitch) stamp() (uint64, string) { return b.at, b.packet }

// reportKeysList is a signed list of the keys reports go to.
type reportKeysList struct {
	keys   []string
	at     uint64
	by     string
	packet string
}

// hideBook keeps, for each message and signer, the newest hide switch; messages and signers the one heard longest ago
// first.
type hideBook struct {
	order []string
	of    map[string][]*hideSwitch
}

// take keeps s where it is the newest of its signer's on its message; false where it isn't.
func (b *hideBook) take(s *hideSwitch) bool {
	if b.of == nil {
		b.of = map[string][]*hideSwitch{}
	}
	of := b.of[s.id]
	if i := slices.IndexFunc(of, func(h *hideSwitch) bool { return h.by == s.by }); i >= 0 {
		if !later(s.at, s.packet, of[i].at, of[i].packet) {
			return false
		}
		of = slices.Delete(slices.Clone(of), i, i+1)
	}
	of = append(of, s)
	if len(of) > hideSignersMost {
		of = of[len(of)-hideSignersMost:]
	}
	b.of[s.id] = of
	b.order = append(slices.DeleteFunc(b.order, func(id string) bool { return id == s.id }), s.id)
	for len(b.order) > hideMessagesMost {
		delete(b.of, b.order[0])
		b.order = b.order[1:]
	}
	return true
}

// current answers the newest switch on message id (by writer) that counts by r; nil where none does.
func (b *hideBook) current(r *Roster, id, writer string) *hideSwitch {
	var best *hideSwitch
	for _, s := range b.of[id] {
		if MayHideBy(r, s.by, writer) && (best == nil || later(s.at, s.packet, best.at, best.packet)) {
			best = s
		}
	}
	return best
}

// lastBy answers who signed the switch on message id heard last; "" where none.
func (b *hideBook) lastBy(id string) string {
	if of := b.of[id]; len(of) > 0 {
		return of[len(of)-1].by
	}
	return ""
}

// stamped is a signed packet kept in lots: its time and its text.
type stamped interface{ stamp() (uint64, string) }

// lots keeps signed packets about members, one lot for each member and scope ("tmo": member and channel; "ban":
// member), the oldest heard going first: what counts at a time is the latest that counts no later than it.
type lots[T stamped] struct {
	order []string
	of    map[string][]T
}

func (l *lots[T]) take(key string, x T) bool {
	if l.of == nil {
		l.of = map[string][]T{}
	}
	_, packet := x.stamp()
	lot := l.of[key]
	if slices.ContainsFunc(lot, func(y T) bool { _, p := y.stamp(); return p == packet }) {
		return false
	}
	lot = append(slices.Clone(lot), x)
	if len(lot) > modPacketsMost {
		lot = lot[len(lot)-modPacketsMost:]
	}
	l.of[key] = lot
	l.order = append(slices.DeleteFunc(l.order, func(k string) bool { return k == key }), key)
	for len(l.order) > modMembersMost {
		delete(l.of, l.order[0])
		l.order = l.order[1:]
	}
	return true
}

func (l *lots[T]) all() []T {
	var out []T
	for _, k := range l.order {
		out = append(out, l.of[k]...)
	}
	return out
}

// latest answers the latest of key's lot no later than at for which counts holds; false where none.
func (l *lots[T]) latest(key string, at uint64, counts func(T) bool) (T, bool) {
	var best T
	var bestAt uint64
	var bestPacket string
	found := false
	for _, x := range l.of[key] {
		xAt, xPacket := x.stamp()
		if xAt > at || !counts(x) {
			continue
		}
		if !found || later(xAt, xPacket, bestAt, bestPacket) {
			best, bestAt, bestPacket, found = x, xAt, xPacket, true
		}
	}
	return best, found
}

// newest answers the newest of key's lot, counting or not; false where none.
func (l *lots[T]) newest(key string) (T, bool) {
	return l.latest(key, math.MaxUint64, func(T) bool { return true })
}

func scopeKey(to, ch string) string { return to + "|" + ch }

// timeoutBook keeps the timeouts heard.
type timeoutBook struct{ lots lots[*Timeout] }

func (b *timeoutBook) take(t *Timeout) bool { return b.lots.take(scopeKey(t.Member, t.Channel), t) }

// all answers every timeout kept, to hand on.
func (b *timeoutBook) all() []*Timeout { return b.lots.all() }

// in answers the timeout of scope ch that holds to at time at by r; nil where none.
func (b *timeoutBook) in(r *Roster, to, ch string, at uint64) *Timeout {
	t, ok := b.lots.latest(scopeKey(to, ch), at, func(x *Timeout) bool { return MayTimeoutBy(r, x.By, to) })
	if ok && t.Until > at {
		return t
	}
	return nil
}

// at answers the timeout that holds to at time at in channel ch ("": the group's own room, or a space with no
// channels): one of the whole group, or one of that channel. Nil where neither does.
func (b *timeoutBook) at(r *Roster, to, ch string, at uint64) *Timeout {
	all := b.in(r, to, "", at)
	var one *Timeout
	if ch != "" {
		one = b.in(r, to, ch, at)
	}
	if all == nil {
		return one
	}
	if one != nil && one.Until > all.Until {
		return one
	}
	return all
}

// newest answers the newest timeout of to in scope ch (lifted or not), for stamping the next; nil where none.
func (b *timeoutBook) newest(to, ch string) *Timeout {
	t, _ := b.lots.newest(scopeKey(to, ch))
	return t
}

// members answers the members with timeouts kept.
func (b *timeoutBook) members() []string {
	var out []string
	for _, t := range b.all() {
		if !slices.Contains(out, t.Member) {
			out = append(out, t.Member)
		}
	}
	return out
}

// banBook keeps the "ban" packets heard.
type banBook struct{ lots lots[*banSwitch] }

func (b *banBook) take(s *banSwitch) bool { return b.lots.take(s.to, s) }

func (b *banBook) all() []*banSwitch { return b.lots.all() }

// current answers the "ban" packet that bans to by r: the latest that counts, where it says so; nil where none.
func (b *banBook) current(r *Roster, to string) *banSwitch {
	s, ok := b.lots.latest(to, math.MaxUint64, func(x *banSwitch) bool { return MayBanBy(r, x.by, to) })
	if ok && s.on {
		return s
	}
	return nil
}

func (b *banBook) newest(to string) *banSwitch {
	s, _ := b.lots.newest(to)
	return s
}

// banned answers everyone banned by a "ban" packet that counts by r.
func (b *banBook) banned(r *Roster) map[string]bool {
	out := map[string]bool{}
	for _, to := range b.lots.order {
		if b.current(r, to) != nil {
			out[to] = true
		}
	}
	return out
}

// reportKeysBook keeps each signer's newest list of report keys, the one heard longest ago first.
type reportKeysBook struct{ lists []*reportKeysList }

func (b *reportKeysBook) take(l *reportKeysList) bool {
	if i := slices.IndexFunc(b.lists, func(h *reportKeysList) bool { return h.by == l.by }); i >= 0 {
		if !later(l.at, l.packet, b.lists[i].at, b.lists[i].packet) {
			return false
		}
		b.lists = slices.Delete(b.lists, i, i+1)
	}
	b.lists = append(b.lists, l)
	if len(b.lists) > reportSignersMost {
		b.lists = b.lists[len(b.lists)-reportSignersMost:]
	}
	return true
}

// current answers the newest list from one who may say where reports go; nil where none.
func (b *reportKeysBook) current(r *Roster) *reportKeysList {
	var best *reportKeysList
	for _, l := range b.lists {
		if MaySetReportKeysBy(r, l.by) && (best == nil || later(l.at, l.packet, best.at, best.packet)) {
			best = l
		}
	}
	return best
}

// --- reading the packets -------------------------------------------------------------------------------------------

// reasonOf answers a reason as written: a string, trimmed and cut to most characters; "" for anything else.
func reasonOf(v any, most int) string {
	s, _ := v.(string)
	return cutText(s, most)
}

// reportKeysOf answers a list of report keys: 0 to [ReportKeysMost] public keys (66 lowercase hex), each once; false
// for anything else.
func reportKeysOf(v any) ([]string, bool) {
	list, ok := v.([]any)
	if !ok || len(list) > ReportKeysMost {
		return nil, false
	}
	out := make([]string, 0, len(list))
	for _, x := range list {
		s, ok := x.(string)
		if !ok || !isPublicKey(s) || slices.Contains(out, s) {
			return nil, false
		}
		out = append(out, s)
	}
	return out, true
}

// --- reports -------------------------------------------------------------------------------------------------------

// ReportTarget is what a report is about: one message, or one member. One of the two is set.
type ReportTarget struct {
	// Message is the id of the message reported; "" where a member is.
	Message string
	// Member is the id of the member reported; "" where a message is.
	Member string
}

// Report is a report as its receiver reads it.
type Report struct {
	// From and FromKey are the reporter's id and key (66 hex).
	From, FromKey string
	// Room is the space's chat room; Channel the channel's id, where it was said in one ("" where not).
	Room, Channel string
	Target        ReportTarget
	Reason        ReportReason
	// Note is the reporter's words; "" where none.
	Note string
	// Evidence is what the message said, signed by its writer ([VerifyEvidence]); "" where none was sent.
	Evidence string
	At       uint64
}

// Evidence is what evidence shows, checked: the message's writer, its id and its words as last edited.
type Evidence struct {
	From, ID, Text string
}

func reportKey(mine *Keys, theirs []byte) ([]byte, error) {
	k, err := ConversationKey(mine, theirs)
	if err != nil {
		return nil, err
	}
	return Derive(k, reportKeyLabel), nil
}

// SealReport answers a report: the reporter's key (33 bytes), then j sealed to to (66 hex). Sent to to's name on the
// hub.
func SealReport(from *Keys, to string, j Obj) ([]byte, error) {
	tb, err := hex.DecodeString(to)
	if err != nil || !isPublicKey(to) {
		return nil, ErrBadKey
	}
	key, err := reportKey(from, tb)
	if err != nil {
		return nil, err
	}
	sealed, err := Seal(key, JSON(j))
	if err != nil {
		return nil, err
	}
	return append(from.Public(), sealed...), nil
}

// EvidenceOf answers the evidence for a message: its signed packet, and its latest signed edit where it has one, as a
// JSON list of their texts. "" for a message that isn't signed.
func EvidenceOf(m Message) string {
	if m.Packet == "" {
		return ""
	}
	list := []any{m.Packet}
	if m.EditPacket != "" {
		list = append(list, m.EditPacket)
	}
	return string(JSON(list))
}

// VerifyEvidence checks evidence ([EvidenceOf]) for a message said in room: its packet signed by its writer, and its
// edit, where there is one, by the same writer of the same message. False where it doesn't check out.
func VerifyEvidence(text, room string) (Evidence, bool) {
	v, err := ParseJSON([]byte(text))
	if err != nil {
		return Evidence{}, false
	}
	list, ok := v.([]any)
	if !ok || len(list) < 1 || len(list) > 2 {
		return Evidence{}, false
	}
	texts := make([]string, len(list))
	for i, x := range list {
		if texts[i], ok = x.(string); !ok {
			return Evidence{}, false
		}
	}
	msg, writer, ok := OpenSigned(texts[0], "msg", room)
	if !ok || !isMessageID(msg.Get("id")) {
		return Evidence{}, false
	}
	id, _ := msg.Str("id")
	words, _ := msg.Str("x")
	if len(texts) == 2 {
		ed, by, ok := OpenSigned(texts[1], "edit", room)
		eid, _ := ed.Str("id")
		x, isStr := ed.Str("x")
		if !ok || by != writer || eid != id || !isStr {
			return Evidence{}, false
		}
		words = x
	}
	return Evidence{From: writer, ID: id, Text: words}, true
}

// OpenReport answers the report in a packet the hub handed me from from; false where it isn't one.
func OpenReport(me *Keys, from string, payload []byte) (Report, bool) {
	if len(payload) < reportHeaderLength+28 {
		return Report{}, false
	}
	by := payload[:reportHeaderLength]
	byHex := hex.EncodeToString(by)
	if !isPublicKey(byHex) || IDOf(by) != from {
		return Report{}, false
	}
	key, err := reportKey(me, by)
	if err != nil {
		return Report{}, false
	}
	clear := Open(key, payload[reportHeaderLength:])
	if clear == nil {
		return Report{}, false
	}
	v, err := ParseJSON(clear)
	if err != nil {
		return Report{}, false
	}
	return ReportOf(v, from, byHex)
}

// ReportOf reads a report's JSON ([ParseJSON]), sent by from (whose key is fromKey); false where it isn't one. A reason
// not known is read as [ReportOther].
func ReportOf(j any, from, fromKey string) (Report, bool) {
	o, ok := j.(Obj)
	if !ok || o.Get("t") != "report" {
		return Report{}, false
	}
	room, _ := o.Str("rm")
	at, okAt := timeIn(o, "at")
	if !isHex(room, 32) || !okAt {
		return Report{}, false
	}
	r := Report{From: from, FromKey: fromKey, Room: room, At: at, Reason: ReportOther}
	tg, _ := o.Get("tg").(Obj)
	m, _ := tg.Str("m")
	u, _ := tg.Str("u")
	switch {
	case tg != nil && isMessageID(tg.Get("m")) && !tg.Has("u"):
		r.Target.Message = m
	case tg != nil && isID(u) && !tg.Has("m"):
		r.Target.Member = u
	default:
		return Report{}, false
	}
	if o.Has("ch") {
		ch, _ := o.Str("ch")
		if !IsChannelID(ch) {
			return Report{}, false
		}
		r.Channel = ch
	}
	if s, ok := o.Str("r"); ok && slices.Contains(ReportReasons, ReportReason(s)) {
		r.Reason = ReportReason(s)
	}
	r.Note = reasonOf(o.Get("nt"), NoteMost)
	r.Evidence, _ = o.Str("ev")
	return r, true
}

// reportDedupeKey is the key a receiver keeps one report under: its reporter, its room and its target.
func reportDedupeKey(r Report) string {
	target := "u:" + r.Target.Member
	if r.Target.Message != "" {
		target = "m:" + r.Target.Message
	}
	return r.From + "|" + r.Room + "|" + target
}

// reasonsSaid answers the reasons, as a report's error says them.
func reasonsSaid() string {
	s := make([]string, len(ReportReasons))
	for i, r := range ReportReasons {
		s[i] = string(r)
	}
	return strings.Join(s, ", ")
}

// ErrNoSuchHeldMessage is the answer for letting through or rejecting a message that isn't held here. It is
// [ErrNoSuchMessage] too, to errors.Is.
var ErrNoSuchHeldMessage error = noSuchHeld{}

type noSuchHeld struct{}

func (noSuchHeld) Error() string        { return "uplink: no such held message" }
func (noSuchHeld) Is(target error) bool { return target == ErrNoSuchMessage }

// ErrNoSuchChannel is the answer for a timeout in a channel the group doesn't list.
var ErrNoSuchChannel = errors.New("uplink: no such channel")
