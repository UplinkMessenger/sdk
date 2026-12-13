package uplink

// Members-only spaces (PROTOCOL.md, "Members-only spaces"): a signed member list, keys that change with every removal
// (epochs), each handed to each member alone, and a history policy that says which old epochs a newcomer is given. As
// js/src/members.ts, byte for byte (vectors/members.json).

import (
	"bytes"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"math"
	"slices"
	"sort"
	"strings"
)

const (
	// MembersMost is the most members a list holds.
	MembersMost = 20_000
	// PageMost is the members in one page of a list.
	PageMost = 400
	// OutMost is the most removed in one update.
	OutMost = 1_000
	// DaysMost is the most days a lastDays policy reaches back.
	DaysMost = 36_500
	// DayMs is a day in milliseconds.
	DayMs = 86_400_000
	// BoxesAtOnce is the boxes in one mkeys packet.
	BoxesAtOnce = 200
	// InviteBoxesMost is the most boxes in an invite: the newest.
	InviteBoxesMost = 200
)

// HistoryPolicy says which old epochs a newcomer is given: "all", "fromJoin", or "lastDays" with Days.
type HistoryPolicy struct {
	Kind string
	Days int64
}

// Member is one on a list: their public key (66 hex), their name, the epoch they joined in and when (ms).
type Member struct {
	Key       string
	ID        string
	JoinEpoch int64
	JoinedAt  uint64
}

// EpochKey is an epoch's key and when it began.
type EpochKey struct {
	Key []byte
	At  uint64
}

// EpochStart is an epoch's number and start.
type EpochStart struct {
	E  int64
	At uint64
}

func isPublicKey(s string) bool { return isHex(s, 66) && (s[:2] == "02" || s[:2] == "03") }

// MembersBase answers the 16 bytes a members-only chat room is made from, as hex.
func MembersBase(seed string) string {
	b, _ := hex.DecodeString(seed)
	return hex.EncodeToString(Derive(b, "hangout room")[:16])
}

// MembersRoom answers a members-only space's chat room, bound to its owner: sha256("ghost-members|" ‖ base ‖ owner),
// its first 16 bytes as hex.
func MembersRoom(base, owner string) string {
	b, _ := hex.DecodeString(base)
	o, _ := hex.DecodeString(owner)
	return hex.EncodeToString(SHA256(slices.Concat([]byte("ghost-members|"), b, o))[:16])
}

func (m Member) entry() []any { return []any{m.Key, m.JoinEpoch, m.JoinedAt} }

// MemberOf answers the member a page's entry is ([key, joinEpoch, joinedAt]).
func MemberOf(e any) (Member, bool) {
	a, ok := e.([]any)
	if !ok || len(a) != 3 {
		return Member{}, false
	}
	k, ok := a[0].(string)
	if !ok || !isPublicKey(k) {
		return Member{}, false
	}
	j, ok := asInt(a[1])
	if !ok || j < 1 || j > VersionMost {
		return Member{}, false
	}
	at, ok := asCount(a[2])
	if !ok || at > TimeMost {
		return Member{}, false
	}
	kb, _ := hex.DecodeString(k)
	return Member{Key: k, ID: IDOf(kb), JoinEpoch: j, JoinedAt: at}, true
}

func sortMembers(ms []Member) []Member {
	out := slices.Clone(ms)
	slices.SortFunc(out, func(a, b Member) int { return strings.Compare(a.Key, b.Key) })
	return out
}

func entries(ms []Member) []any {
	out := make([]any, 0, len(ms))
	for _, m := range sortMembers(ms) {
		out = append(out, m.entry())
	}
	return out
}

// MembersDigest answers a list's d: the SHA-256 of all its entries, sorted by key, as one JSON array.
func MembersDigest(ms []Member) string { return hex.EncodeToString(SHA256(JSON(entries(ms)))) }

// ParseHistoryPolicy checks a policy.
func ParseHistoryPolicy(p HistoryPolicy) (HistoryPolicy, error) {
	switch p.Kind {
	case "all", "fromJoin":
		return HistoryPolicy{Kind: p.Kind}, nil
	case "lastDays":
		if p.Days >= 1 && p.Days <= DaysMost {
			return p, nil
		}
	}
	return HistoryPolicy{}, errors.New("uplink: a history policy is all, fromJoin, or lastDays of 1 to 36500 days")
}

// OwedEpochs answers the epochs a member is owed, as policy says (manager: every one).
func OwedEpochs(p HistoryPolicy, joinEpoch int64, joinedAt uint64, epochs []EpochStart, manager bool) []int64 {
	sorted := slices.Clone(epochs)
	sorted = slices.DeleteFunc(sorted, func(x EpochStart) bool { return x.E <= 0 })
	slices.SortFunc(sorted, func(a, b EpochStart) int { return int(a.E - b.E) })
	var out []int64
	for i, x := range sorted {
		end := math.Inf(1)
		if i+1 < len(sorted) {
			end = float64(sorted[i+1].At)
		}
		owed := manager || p.Kind == "all" || x.E >= joinEpoch ||
			(p.Kind == "lastDays" && end > float64(joinedAt)-float64(p.Days)*DayMs)
		if owed {
			out = append(out, x.E)
		}
	}
	return out
}

// MemberList is a members-only space's member list, signed.
type MemberList struct {
	Room    string
	Version int64
	// Epoch is the current key epoch; EpochAt when it began.
	Epoch   int64
	EpochAt uint64
	Policy  HistoryPolicy
	Count   int64
	Digest  string
	// Out are those this update removed.
	Out []string
	// Admins are who besides the owner may sign the list: id → the owner's grant (GrantMessageIn).
	Admins map[string]string
	By     string
	ByKey  string
	Sig    string
}

func (l *MemberList) body() Obj {
	b := Obj{{"rm", l.Room}, {"v", l.Version}, {"ke", l.Epoch}, {"ka", l.EpochAt}, {"h", l.Policy.Kind}}
	if l.Policy.Kind == "lastDays" {
		b = append(b, Field{"hd", l.Policy.Days})
	}
	out := l.Out
	if out == nil {
		out = []string{}
	}
	admins := l.Admins
	if admins == nil {
		admins = map[string]string{}
	}
	return append(b, Field{"n", l.Count}, Field{"d", l.Digest}, Field{"out", out}, Field{"a", admins}, Field{"by", l.By}, Field{"k", l.ByKey})
}

// SignedBytes answers what is signed: "ghost-hangout members v1|" and the list's JSON, its signer in it.
func (l *MemberList) SignedBytes() []byte {
	return append([]byte("ghost-hangout members v1|"), JSON(l.body())...)
}

// JSON answers the list as said.
func (l *MemberList) JSON() Obj { return append(l.body(), Field{"s", l.Sig}) }

// SignMemberList signs a list of these members.
func SignMemberList(keys *Keys, room string, version, epoch int64, epochAt uint64, p HistoryPolicy, members []Member, out []string, admins map[string]string) *MemberList {
	o := slices.Clone(out)
	sort.Strings(o)
	o = slices.Compact(o)
	l := &MemberList{Room: room, Version: version, Epoch: epoch, EpochAt: epochAt, Policy: p, Count: int64(len(members)),
		Digest: MembersDigest(members), Out: o, Admins: cloneMap(admins), By: keys.ID(), ByKey: keys.PublicHex()}
	l.Sig = hex.EncodeToString(keys.Sign(l.SignedBytes()))
	return l
}

// MemberListFromJSON reads a list strictly: every field there and in range, nothing else. Not yet checked: Replaces.
func MemberListFromJSON(v any) *MemberList {
	o, ok := v.(Obj)
	if !ok {
		return nil
	}
	for _, f := range o {
		if !slices.Contains([]string{"rm", "v", "ke", "ka", "h", "hd", "n", "d", "out", "a", "by", "k", "s"}, f.Key) {
			return nil
		}
	}
	room, _ := o.Str("rm")
	version, ok1 := intIn(o, "v", 1, TimeMost)
	epoch, ok2 := intIn(o, "ke", 1, VersionMost)
	at, ok3 := timeIn(o, "ka")
	count, ok4 := intIn(o, "n", 0, MembersMost)
	if !isHex(room, 32) || !ok1 || !ok2 || !ok3 || !ok4 {
		return nil
	}
	h, _ := o.Str("h")
	var p HistoryPolicy
	switch h {
	case "all", "fromJoin":
		if o.Has("hd") {
			return nil
		}
		p = HistoryPolicy{Kind: h}
	case "lastDays":
		days, ok := intIn(o, "hd", 1, DaysMost)
		if !ok {
			return nil
		}
		p = HistoryPolicy{Kind: h, Days: days}
	default:
		return nil
	}
	d, _ := o.Str("d")
	by, _ := o.Str("by")
	k, _ := o.Str("k")
	s, _ := o.Str("s")
	if !isHex(d, 64) || !isID(by) || !isPublicKey(k) || !isHex(s, 128) {
		return nil
	}
	list, ok := o.Get("out").([]any)
	if !ok || len(list) > OutMost {
		return nil
	}
	out := make([]string, 0, len(list))
	for i, x := range list {
		id, ok := x.(string)
		if !ok || !isID(id) || (i > 0 && !(out[i-1] < id)) {
			return nil
		}
		out = append(out, id)
	}
	a, ok := o.Get("a").(Obj)
	if !ok {
		return nil
	}
	admins := map[string]string{}
	for _, f := range a {
		g, ok := f.Value.(string)
		if !isID(f.Key) || !ok || !isHex(g, 128) {
			return nil
		}
		if _, dup := admins[f.Key]; dup {
			return nil
		}
		admins[f.Key] = g
	}
	return &MemberList{Room: room, Version: version, Epoch: epoch, EpochAt: at, Policy: p, Count: count, Digest: d, Out: out, Admins: admins, By: by, ByKey: k, Sig: s}
}

func ownerIDOf(owner string) string {
	b, err := hex.DecodeString(owner)
	if err != nil || owner == "" {
		return ""
	}
	return IDOf(b)
}

func verifiedBy(key string, message []byte, sig string) bool {
	k, err1 := hex.DecodeString(key)
	s, err2 := hex.DecodeString(sig)
	return err1 == nil && err2 == nil && Verify(k, message, s)
}

// MayManage answers whether id may sign the list: the owner, or an admin it names with the owner's grant.
func (l *MemberList) MayManage(id, owner string) bool {
	if ownerIDOf(owner) == id {
		return true
	}
	g, ok := l.Admins[id]
	return ok && verifiedBy(owner, GrantMessageIn(owner, l.Room, id), g)
}

// SignedIn answers whether the list checks out by itself for the space owned by owner whose chat room is room.
func (l *MemberList) SignedIn(owner, room string) bool {
	if l.Room != room || !isPublicKey(owner) {
		return false
	}
	kb, _ := hex.DecodeString(l.ByKey)
	if IDOf(kb) != l.By || !verifiedBy(l.ByKey, l.SignedBytes(), l.Sig) {
		return false
	}
	for id, g := range l.Admins {
		if !verifiedBy(owner, GrantMessageIn(owner, l.Room, id), g) {
			return false
		}
	}
	return l.MayManage(l.By, owner)
}

// Replaces answers whether a reader (or the relay) holding held takes this list in its place (PROTOCOL.md).
func (l *MemberList) Replaces(held *MemberList, owner, room string) bool {
	if !l.SignedIn(owner, room) {
		return false
	}
	if held == nil {
		return true
	}
	if l.Version <= held.Version || l.Epoch < held.Epoch {
		return false
	}
	if ownerIDOf(owner) == l.By {
		return true
	}
	return held.MayManage(l.By, owner) && sameStrings(l.Admins, held.Admins) && l.Version <= VersionMost
}

func sameStrings(a, b map[string]string) bool {
	if len(a) != len(b) {
		return false
	}
	for k, v := range a {
		if b[k] != v {
			return false
		}
	}
	return true
}

// MemberListAdmits answers whether the relay lets id into the room: the owner, or one of members.
func MemberListAdmits(id, owner string, members map[string]bool) bool {
	return ownerIDOf(owner) == id || members[id]
}

// Pages answers the list's pages for these members, each {v, d, p, m}.
func (l *MemberList) Pages(members []Member) []Obj {
	all := entries(members)
	var out []Obj
	for i := 0; i*PageMost < len(all); i++ {
		out = append(out, Obj{{"v", l.Version}, {"d", l.Digest}, {"p", i}, {"m", all[i*PageMost : min((i+1)*PageMost, len(all))]}})
	}
	return out
}

// PageCount answers how many pages it has.
func (l *MemberList) PageCount() int { return int((l.Count + PageMost - 1) / PageMost) }

// MembersFrom answers the members from all of its pages; nil until every one is here and they are this list's.
func (l *MemberList) MembersFrom(pages map[int][]any) []Member {
	out := []Member{}
	for i := 0; i < l.PageCount(); i++ {
		p, ok := pages[i]
		if !ok {
			return nil
		}
		for _, e := range p {
			m, ok := MemberOf(e)
			if !ok || (len(out) > 0 && !(out[len(out)-1].Key < m.Key)) {
				return nil
			}
			out = append(out, m)
		}
	}
	if int64(len(out)) != l.Count || MembersDigest(out) != l.Digest {
		return nil
	}
	return out
}

// --- boxes, frames and invites ---

// BoxKey answers the key a box for epoch of room is sealed with, between mine and theirs (33 bytes).
func BoxKey(mine *Keys, theirs []byte, room string, epoch int64) ([]byte, error) {
	c, err := ConversationKey(mine, theirs)
	if err != nil {
		return nil, err
	}
	return Derive(c, "members key|"+room+"|"+string(JSON(epoch))), nil
}

// SealBox answers epoch's key and start sealed by issuer for the member whose key is member (66 hex), as hex. A nil
// nonce is a random one.
func SealBox(issuer *Keys, member, room string, epoch int64, k EpochKey, nonce []byte) (string, error) {
	mb, err := hex.DecodeString(member)
	if err != nil {
		return "", ErrBadKey
	}
	key, err := BoxKey(issuer, mb, room, epoch)
	if err != nil {
		return "", err
	}
	clear := make([]byte, 40)
	copy(clear, k.Key)
	binary.BigEndian.PutUint64(clear[32:], k.At)
	if nonce == nil {
		nonce = RandomBytes(12)
	}
	sealed, err := SealWithNonce(key, nonce, clear)
	return hex.EncodeToString(sealed), err
}

// OpenBox answers what a box from issuer (66 hex) for me holds.
func OpenBox(me *Keys, issuer, room string, epoch int64, box string) (EpochKey, bool) {
	if !isHex(box, 136) || !isPublicKey(issuer) {
		return EpochKey{}, false
	}
	ib, _ := hex.DecodeString(issuer)
	key, err := BoxKey(me, ib, room, epoch)
	if err != nil {
		return EpochKey{}, false
	}
	bb, _ := hex.DecodeString(box)
	clear := Open(key, bb)
	if len(clear) != 40 {
		return EpochKey{}, false
	}
	at := binary.BigEndian.Uint64(clear[32:])
	if at > TimeMost {
		return EpochKey{}, false
	}
	return EpochKey{Key: bytes.Clone(clear[:32]), At: at}, true
}

// SealFrame answers clear as said in a members-only room under epoch, whose key is key: the epoch's 4 bytes, then
// sealed. A nil nonce is a random one.
func SealFrame(epoch int64, key, clear, nonce []byte) ([]byte, error) {
	if nonce == nil {
		nonce = RandomBytes(12)
	}
	sealed, err := SealWithNonce(key, nonce, clear)
	if err != nil {
		return nil, err
	}
	return append(binary.BigEndian.AppendUint32(nil, uint32(epoch)), sealed...), nil
}

// FrameEpoch answers the epoch a frame says it is sealed under; false where it is too short to be one.
func FrameEpoch(payload []byte) (int64, bool) {
	if len(payload) < 4+12+16 {
		return 0, false
	}
	return int64(binary.BigEndian.Uint32(payload)), true
}

// OpenFrame answers what a frame holds, opened with its epoch's key; nil where it doesn't open.
func OpenFrame(key, payload []byte) []byte {
	if len(payload) < 4+12+16 {
		return nil
	}
	return Open(key, payload[4:])
}

func inviteKey(mine *Keys, theirs []byte) ([]byte, error) {
	c, err := ConversationKey(mine, theirs)
	if err != nil {
		return nil, err
	}
	return Derive(c, "members invite"), nil
}

// SealInvite answers an invite: the inviter's key (33 bytes), then j sealed to to (66 hex).
func SealInvite(from *Keys, to string, j Obj) ([]byte, error) {
	tb, err := hex.DecodeString(to)
	if err != nil {
		return nil, ErrBadKey
	}
	key, err := inviteKey(from, tb)
	if err != nil {
		return nil, err
	}
	sealed, err := Seal(key, JSON(j))
	if err != nil {
		return nil, err
	}
	return append(from.Public(), sealed...), nil
}

// OpenInvite answers an invite's JSON and who sealed it (their key), where payload is one for me from from.
func OpenInvite(me *Keys, from string, payload []byte) (Obj, string, bool) {
	if len(payload) < 33+28 {
		return nil, "", false
	}
	by := payload[:33]
	if !isPublicKey(hex.EncodeToString(by)) || IDOf(by) != from {
		return nil, "", false
	}
	key, err := inviteKey(me, by)
	if err != nil {
		return nil, "", false
	}
	clear := Open(key, payload[33:])
	if clear == nil {
		return nil, "", false
	}
	v, err := ParseJSON(clear)
	o, ok := v.(Obj)
	if err != nil || !ok {
		return nil, "", false
	}
	return o, hex.EncodeToString(by), true
}

// --- what a member holds ---

// MembersState is what one install holds of a members-only space: the list believed, its members where all its pages
// have come, and the epoch keys it was given. Keep it between runs (JSON): it holds keys.
type MembersState struct {
	Owner   string
	Room    string
	List    *MemberList
	Members map[string]Member
	Keys    map[int64]EpochKey
	pages   map[int][]any
}

// NewMembersState answers an empty state for the space owned by owner whose chat room is room.
func NewMembersState(owner, room string) *MembersState {
	return &MembersState{Owner: owner, Room: room, Keys: map[int64]EpochKey{}, pages: map[int][]any{}}
}

// NewestKey answers the newest epoch whose key is held; 0 where none is.
func (s *MembersState) NewestKey() int64 {
	var most int64
	for e := range s.Keys {
		most = max(most, e)
	}
	return most
}

// TakeList takes l where it replaces the one held.
func (s *MembersState) TakeList(l *MemberList) bool {
	if !l.Replaces(s.List, s.Owner, s.Room) {
		return false
	}
	same := s.List != nil && s.List.Digest == l.Digest
	s.List = l
	if !same {
		s.pages = map[int][]any{}
		s.Members = nil
		if l.Count == 0 {
			s.Members = map[string]Member{}
		}
	}
	return true
}

// TakePage takes a page of the list held; answers whether the members are all here now (and were not before).
func (s *MembersState) TakePage(p Obj) bool {
	l := s.List
	if l == nil || s.Members != nil {
		return false
	}
	v, _ := p.Int("v")
	d, _ := p.Str("d")
	m, ok := p.Get("m").([]any)
	i, okI := intIn(p, "p", 0, int64(l.PageCount()-1))
	if v != l.Version || d != l.Digest || !ok || !okI || len(m) > PageMost {
		return false
	}
	s.pages[int(i)] = m
	ms := l.MembersFrom(s.pages)
	if ms == nil {
		return false
	}
	s.setMembers(ms)
	s.pages = map[int][]any{}
	return true
}

func (s *MembersState) setMembers(ms []Member) {
	s.Members = make(map[string]Member, len(ms))
	for _, m := range ms {
		s.Members[m.ID] = m
	}
}

// SetOwn sets the list and its members as this install signed them.
func (s *MembersState) SetOwn(l *MemberList, members []Member) {
	s.List = l
	s.setMembers(members)
	s.pages = map[int][]any{}
}

// MayManage answers whether id may sign the list held (the owner, before any list).
func (s *MembersState) MayManage(id string) bool {
	if s.List != nil {
		return s.List.MayManage(id, s.Owner)
	}
	return ownerIDOf(s.Owner) == id
}

// Admits answers whether id is let in (the owner, or a member), and whether that is known (all the members are here).
func (s *MembersState) Admits(id string) (admitted, known bool) {
	if ownerIDOf(s.Owner) == id {
		return true, true
	}
	if s.Members == nil {
		return false, false
	}
	_, ok := s.Members[id]
	return ok, true
}

// Epochs answers every epoch whose key is held, with its start.
func (s *MembersState) Epochs() []EpochStart {
	out := make([]EpochStart, 0, len(s.Keys))
	for e, k := range s.Keys {
		out = append(out, EpochStart{e, k.At})
	}
	return out
}

func (s *MembersState) memberList() []Member {
	out := make([]Member, 0, len(s.Members))
	for _, m := range s.Members {
		out = append(out, m)
	}
	return sortMembers(out)
}

// JSON answers the state to keep: {l, m, x}.
func (s *MembersState) JSON() Obj {
	var l, m any
	if s.List != nil {
		l = s.List.JSON()
	}
	if s.Members != nil {
		m = entries(s.memberList())
	}
	es := make([]int64, 0, len(s.Keys))
	for e := range s.Keys {
		es = append(es, e)
	}
	slices.Sort(es)
	x := []any{}
	for _, e := range es {
		x = append(x, []any{e, hex.EncodeToString(s.Keys[e].Key), s.Keys[e].At})
	}
	return Obj{{"l", l}, {"m", m}, {"x", x}}
}

// MembersStateFromJSON answers what JSON wrote, for the space owned by owner whose chat room is room.
func MembersStateFromJSON(v any, owner, room string) *MembersState {
	s := NewMembersState(owner, room)
	o, ok := v.(Obj)
	if !ok {
		return s
	}
	if l := MemberListFromJSON(o.Get("l")); l != nil && s.TakeList(l) {
		if list, ok := o.Get("m").([]any); ok {
			var ms []Member
			for _, e := range list {
				if m, ok := MemberOf(e); ok {
					ms = append(ms, m)
				}
			}
			if len(ms) == len(list) && int64(len(ms)) == l.Count && MembersDigest(ms) == l.Digest {
				s.setMembers(ms)
			}
		}
	}
	list, _ := o.Get("x").([]any)
	for _, x := range list {
		a, ok := x.([]any)
		if !ok || len(a) != 3 {
			continue
		}
		e, ok1 := asInt(a[0])
		k, ok2 := a[1].(string)
		at, ok3 := asCount(a[2])
		if ok1 && ok2 && ok3 && e >= 1 && e <= VersionMost && isHex(k, 64) && at <= TimeMost {
			kb, _ := hex.DecodeString(k)
			s.Keys[e] = EpochKey{kb, at}
		}
	}
	return s
}

// Box is one box: the member it is for, the epoch, and the box (hex).
type Box struct {
	ID    string
	Epoch int64
	Box   string
}

// MembersUpdate is a list's update: the list, its members and pages, the boxes to hand out, who is new and who went.
type MembersUpdate struct {
	List    *MemberList
	Members []Member
	Pages   []Obj
	Issuer  string
	Boxes   []Box
	Added   []Member
	Removed []string
	NewKey  *EpochStart
	newKey  EpochKey
}

// MembersChange is what an update changes: add are public keys, remove ids.
type MembersChange struct {
	Add    []string
	Remove []string
	Policy *HistoryPolicy
	Rotate bool
	// Admins, from the owner alone: who may sign the list.
	Admins map[string]string
}

// PlanUpdate answers the next list as keys (the owner, or an admin of the list) makes it from s, as js's planUpdate.
// Changes nothing.
func PlanUpdate(s *MembersState, keys *Keys, c MembersChange, now uint64) (*MembersUpdate, error) {
	owner, me := s.Owner, keys.ID()
	isOwner := ownerIDOf(owner) == me
	held := s.List
	if !s.MayManage(me) {
		return nil, ErrNotAllowed("only the owner and the list's admins change who is a member")
	}
	if held != nil && s.Members == nil {
		return nil, errors.New("uplink: the member list isn't all here yet: ask for it (members?) and try again")
	}
	members := map[string]Member{}
	for k, v := range s.Members {
		members[k] = v
	}
	removing := map[string]bool{}
	for _, id := range c.Remove {
		if !isID(id) {
			return nil, errors.New("uplink: not a name: " + id)
		}
		if id == ownerIDOf(owner) {
			return nil, ErrNotAllowed("the owner is always a member")
		}
		removing[id] = true
	}
	var out []string
	for id := range removing {
		if _, ok := members[id]; ok {
			out = append(out, id)
		}
	}
	sort.Strings(out)
	if len(out) > OutMost {
		return nil, errors.New("uplink: at most 1000 are removed in one update")
	}
	for _, id := range out {
		delete(members, id)
	}
	var fresh []string
	seen := map[string]bool{}
	for _, k := range c.Add {
		if !isPublicKey(k) {
			return nil, errors.New("uplink: not a public key: " + k)
		}
		kb, _ := hex.DecodeString(k)
		id := IDOf(kb)
		if _, ok := members[id]; ok || removing[id] || seen[k] {
			continue
		}
		seen[k] = true
		fresh = append(fresh, k)
	}
	policy := HistoryPolicy{Kind: "all"}
	if held != nil {
		policy = held.Policy
	}
	if c.Policy != nil {
		policy = *c.Policy
	}
	rotate := held == nil || len(out) > 0 || c.Rotate || (policy.Kind == "fromJoin" && len(fresh) > 0)
	var epoch int64
	var epochAt uint64
	if held != nil {
		epoch, epochAt = held.Epoch, held.EpochAt
	}
	u := &MembersUpdate{Issuer: keys.PublicHex(), Removed: out}
	if rotate {
		epoch++
		if epoch > VersionMost {
			return nil, ErrNotAllowed("the list's key epoch is at its ceiling")
		}
		epochAt = now
		u.NewKey = &EpochStart{epoch, now}
		u.newKey = EpochKey{RandomBytes(32), now}
	}
	for _, k := range fresh {
		kb, _ := hex.DecodeString(k)
		m := Member{Key: k, ID: IDOf(kb), JoinEpoch: epoch, JoinedAt: now}
		members[m.ID] = m
		u.Added = append(u.Added, m)
	}
	if len(members) > MembersMost {
		return nil, errors.New("uplink: a list holds 20000 members at most")
	}
	admins := map[string]string{}
	if held != nil {
		admins = cloneMap(held.Admins)
	}
	if c.Admins != nil {
		if !isOwner {
			return nil, ErrNotAllowed("only the owner says who may change the member list")
		}
		admins = cloneMap(c.Admins)
	}
	for id := range admins {
		if _, ok := members[id]; !ok {
			delete(admins, id)
		}
	}
	var version int64 = 1
	if held != nil {
		version = held.Version + 1
	}
	if !isOwner && version > VersionMost {
		return nil, ErrNotAllowed("the list's version is at its ceiling: only the owner can go on")
	}
	for _, m := range members {
		u.Members = append(u.Members, m)
	}
	u.Members = sortMembers(u.Members)
	u.List = SignMemberList(keys, s.Room, version, epoch, epochAt, policy, u.Members, out, admins)
	u.Pages = u.List.Pages(u.Members)
	ring := map[int64]EpochKey{}
	for e, k := range s.Keys {
		ring[e] = k
	}
	if u.NewKey != nil {
		ring[epoch] = u.newKey
	}
	var epochs []EpochStart
	for e, k := range ring {
		epochs = append(epochs, EpochStart{e, k.At})
	}
	box := func(memberKey string, e int64) error {
		b, err := SealBox(keys, memberKey, s.Room, e, ring[e], nil)
		if err != nil {
			return err
		}
		kb, _ := hex.DecodeString(memberKey)
		u.Boxes = append(u.Boxes, Box{IDOf(kb), e, b})
		return nil
	}
	if u.NewKey != nil {
		if !isOwner {
			if err := box(owner, epoch); err != nil {
				return nil, err
			}
		}
		for _, m := range u.Members {
			if m.ID != me {
				if err := box(m.Key, epoch); err != nil {
					return nil, err
				}
			}
		}
	}
	for _, m := range u.Added {
		if m.ID == me {
			continue
		}
		_, isAdmin := admins[m.ID]
		for _, e := range OwedEpochs(policy, m.JoinEpoch, m.JoinedAt, epochs, isAdmin) {
			if u.NewKey == nil || e != epoch {
				if err := box(m.Key, e); err != nil {
					return nil, err
				}
			}
		}
	}
	return u, nil
}

// Apply keeps what an update made: its new key, its list and members.
func (s *MembersState) Apply(u *MembersUpdate) {
	if u.NewKey != nil {
		s.Keys[u.NewKey.E] = u.newKey
	}
	s.SetOwn(u.List, u.Members)
}

// BoxesOwed answers the boxes keys owes member now, besides those in have, as the held list's policy says.
func BoxesOwed(s *MembersState, keys *Keys, member Member, have map[int64]bool) []Box {
	l := s.List
	if l == nil {
		return nil
	}
	var out []Box
	for _, e := range OwedEpochs(l.Policy, member.JoinEpoch, member.JoinedAt, s.Epochs(), l.MayManage(member.ID, s.Owner)) {
		if have[e] {
			continue
		}
		if b, err := SealBox(keys, member.Key, s.Room, e, s.Keys[e], nil); err == nil {
			out = append(out, Box{member.ID, e, b})
		}
	}
	return out
}
