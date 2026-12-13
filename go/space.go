package uplink

import (
	"encoding/base64"
	"encoding/hex"
	"errors"
	"regexp"
	"strings"
	"unicode/utf8"
)

// A space: 32 random bytes, its seed, and everything made from it (lib/voice/voice.dart, VoiceChannel). The room's
// name on the hub, the token that lets one in and the key everything in it is sealed with are each derived from the
// seed under a label of its own, so whoever holds a space's link holds all three and the relay holds none.

// SpaceKind is what a space is for. Its word on the wire is the string.
type SpaceKind string

const (
	// KindVoice is chat and voice: talk any time, with a chat beside it.
	KindVoice SpaceKind = "voice"
	// KindText is texting: a chat, no voice.
	KindText SpaceKind = "text"
	// KindFiles is files: share files, with a chat beside them.
	KindFiles SpaceKind = "files"
	// KindOpen is an open space: a call you walk around in.
	KindOpen SpaceKind = "open"
)

// SpaceKindOf answers the kind a word names; voice for anything else, as the app reads it.
func SpaceKindOf(wire string) SpaceKind {
	switch k := SpaceKind(wire); k {
	case KindText, KindFiles, KindOpen:
		return k
	}
	return KindVoice
}

// Site is where links are opened: Uplink's site.
const Site = "https://satellite.im"

// ErrBadLink is answered for what is not a space's link.
var ErrBadLink = errors.New("uplink: not a space link")

// Space is a space.
type Space struct {
	// Seed is 32 bytes as 64 lowercase hex digits: everything else comes from it.
	Seed string
	// Name is what it is called.
	Name string
	// Owner is the public key (33 bytes as hex) of whoever made it: its owner, whose signed roster decides its roles.
	// Empty for a space with no owner, where everyone is a member.
	Owner string
	// Kind is what it is for.
	Kind SpaceKind
	// Relay is the relay it lives on, where its link names one ("…@relay.example.com"); empty for Uplink's own.
	Relay string
	// MembersOnly says only those on its signed member list may read it (members.go): it has no link, people are let in
	// by their public key, and what is said is sealed with keys that change when anyone is removed. It needs an owner.
	MembersOnly bool
	// ChannelOf says what channel of a group this space is ([ChannelSpace]); its ID is "" for any other space.
	ChannelOf ChannelOf
}

// ChannelOf is what makes a channel's room: its group's chat room, the base of a members-only group's room ("" in any
// other), and its id.
type ChannelOf struct {
	Group string
	Base  string
	ID    string
}

// IsChannel answers whether the space is a channel of a group.
func (s Space) IsChannel() bool { return s.ChannelOf.ID != "" }

// ChannelSpace answers channel id of group (PROTOCOL.md, "Groups and channels"), called name: its seed is made from the
// group's, its room from the group's chat room, and its roster is the group's. A channel of a members-only group is
// members-only, with the group's list. A channel's chat is opened from its group's: [SpaceChat.OpenChannel].
func ChannelSpace(group Space, id, name string) (Space, error) {
	if !IsChannelID(id) {
		return Space{}, errors.New("uplink: not a channel id: 1 to 32 of a-z, 0-9, _ and -")
	}
	if group.IsChannel() {
		return Space{}, errors.New("uplink: a channel has no channels")
	}
	c := Space{Seed: ChannelSeed(group.Seed, id), Name: name, Owner: group.Owner, Kind: KindText, Relay: group.Relay,
		MembersOnly: group.MembersOnly, ChannelOf: ChannelOf{Group: group.ChatRoom(), ID: id}}
	if group.MembersOnly {
		c.ChannelOf.Base = MembersBase(group.Seed)
	}
	return c, nil
}

// RosterRoom answers the chat room the space's roster is bound to: a channel's group's, any other space's own.
func (s Space) RosterRoom() string {
	if s.IsChannel() {
		return s.ChannelOf.Group
	}
	return s.ChatRoom()
}

// CreateMembersOnlySpace makes a new members-only texting space owned by owner: no link opens it; its owner (or an
// admin) lets people in by their public key ([SpaceChat.AddMembers]).
func CreateMembersOnlySpace(name string, owner *Keys) Space {
	return Space{Seed: hex.EncodeToString(RandomBytes(32)), Name: name, Kind: KindText, Owner: owner.PublicHex(), MembersOnly: true}
}

// InviteJSON answers what an invite says of the space: {s, n, o, kd, rl?, mo}.
func (s Space) InviteJSON() Obj {
	kind := s.Kind
	if kind == "" {
		kind = KindVoice
	}
	j := Obj{{"s", s.Seed}, {"n", s.Name}, {"o", s.Owner}, {"kd", string(kind)}}
	if s.Relay != "" {
		j = append(j, Field{"rl", s.Relay})
	}
	return append(j, Field{"mo", s.MembersOnly})
}

// SpaceFromInviteJSON answers the space an invite says.
func SpaceFromInviteJSON(v any) (Space, bool) {
	o, ok := v.(Obj)
	if !ok {
		return Space{}, false
	}
	seed, ok1 := o.Str("s")
	name, ok2 := o.Str("n")
	owner, ok3 := o.Str("o")
	kind, ok4 := o.Str("kd")
	relay, okR := o.Str("rl")
	if !ok1 || !ok2 || !ok3 || !ok4 || (o.Has("rl") && !okR) || !isHex(seed, 64) {
		return Space{}, false
	}
	s := Space{Seed: seed, Name: name, Owner: owner, Kind: SpaceKindOf(kind), Relay: relay, MembersOnly: o.Get("mo") == true}
	if s.MembersOnly && !isPublicKey(owner) {
		return Space{}, false
	}
	return s, true
}

// MembersJoin answers what a members-only room is made from, which the hub is told on joining it (mo); nil in any
// other space.
func (s Space) MembersJoin() Obj {
	if !s.MembersOnly {
		return nil
	}
	if s.IsChannel() {
		return Obj{{"base", s.ChannelOf.Base}, {"owner", s.Owner}, {"g", s.ChannelOf.Group}, {"c", s.ChannelOf.ID}}
	}
	return Obj{{"base", MembersBase(s.Seed)}, {"owner", s.Owner}}
}

// CreateSpace makes a new texting space called name, owned by owner where one is given (a platform's key, say: its
// owner decides who may write, moderate and ban).
func CreateSpace(name string, owner *Keys) Space {
	s := Space{Seed: hex.EncodeToString(RandomBytes(32)), Name: name, Kind: KindText}
	if owner != nil {
		s.Owner = owner.PublicHex()
	}
	return s
}

// WithKind answers the same space with another kind.
func (s Space) WithKind(k SpaceKind) Space { s.Kind = k; return s }

// OnRelay answers the same space on another relay (its host, as a link names it).
func (s Space) OnRelay(host string) Space { s.Relay = strings.ToLower(host); return s }

func (s Space) seedBytes() []byte {
	b, _ := hex.DecodeString(s.Seed)
	return b
}

func (s Space) hexOf(label string, first int) string {
	return hex.EncodeToString(Derive(s.seedBytes(), label)[:first])
}

// Room answers the call's room on the hub (16 bytes as hex).
func (s Space) Room() string { return s.hexOf("voice room", 16) }

// Token answers the call room's token (32 bytes as hex).
func (s Space) Token() string { return s.hexOf("voice token", 32) }

// Key answers the key everything said in the space is sealed with (32 bytes).
func (s Space) Key() []byte { return Derive(s.seedBytes(), "voice key") }

// ChatRoom answers the space's chat room: a room of its own beside the call's, which anyone looking at the space is in.
// In a members-only space it is bound to the owner ([MembersRoom]), so nobody else can open it first on the hub.
func (s Space) ChatRoom() string {
	if s.IsChannel() {
		return ChannelRoom(s.ChannelOf.Group, s.ChannelOf.ID)
	}
	if s.MembersOnly {
		return MembersRoom(MembersBase(s.Seed), s.Owner)
	}
	return s.hexOf("hangout room", 16)
}

// ChatToken answers the chat room's token.
func (s Space) ChatToken() string { return s.hexOf("hangout token", 32) }

// OwnerID answers the owner's name on the hub, or "" for a space with no owner.
func (s Space) OwnerID() string {
	k, err := hex.DecodeString(s.Owner)
	if s.Owner == "" || err != nil {
		return ""
	}
	return IDOf(k)
}

// Link answers a link anyone can open to join: in a browser at satellite.im/join, or in the app. The seed is after the
// "#", which a browser never sends to a server. A members-only space has none: "", nor has a channel: share its group.
func (s Space) Link() string {
	if s.MembersOnly || s.IsChannel() {
		return ""
	}
	out := Site + "/join/#" + s.Seed + "." + base64.RawURLEncoding.EncodeToString([]byte(s.Name))
	if s.Owner != "" {
		out += "." + s.Owner
	}
	if s.Kind != KindVoice && s.Kind != "" {
		out += "." + string(s.Kind)
	}
	if s.Relay != "" {
		out += "@" + s.Relay
	}
	return out
}

var linkPattern = regexp.MustCompile(`^([0-9a-f]{64})(?:\.([A-Za-z0-9_-]*))?(?:\.(0[23][0-9a-f]{64}))?(?:\.(voice|text|files|open))?$`)

// SpaceFromLink answers the space a link is (or just the part after its "#").
func SpaceFromLink(link string) (Space, error) {
	relay := ""
	at, hash := strings.LastIndex(link, "@"), strings.Index(link, "#")
	if at >= 0 && (hash < 0 || at > hash) {
		relay = strings.ToLower(link[at+1:])
		link = link[:at]
	}
	if h := strings.Index(link, "#"); h >= 0 {
		link = link[h+1:]
	}
	m := linkPattern.FindStringSubmatch(link)
	if m == nil {
		return Space{}, ErrBadLink
	}
	name := "Space"
	if b, err := base64.RawURLEncoding.Strict().DecodeString(m[2]); err == nil && len(b) > 0 && utf8.Valid(b) {
		name = string(b)
	}
	kind := KindVoice
	if m[4] != "" {
		kind = SpaceKindOf(m[4])
	}
	return Space{Seed: m[1], Name: name, Owner: m[3], Kind: kind, Relay: relay}, nil
}

// ReadOnlyRoom answers the space's room on the relay where only its owner and the admins the owner named may post: the
// relay itself keeps everyone else from writing. Its name is bound to the owner's key, so nobody else can open it
// first. Nil for a space with no owner.
func (s Space) ReadOnlyRoom() *ReadOnlyRoom {
	owner, err := hex.DecodeString(s.Owner)
	if err != nil || len(owner) != 33 {
		return nil
	}
	base := Derive(s.seedBytes(), "read-only room")[:16]
	data := append(append([]byte("ghost-ro|"), base...), owner...)
	return &ReadOnlyRoom{
		Room:   hex.EncodeToString(SHA256(data)[:16]),
		Base:   hex.EncodeToString(base),
		Owner:  s.Owner,
		Grants: map[string]string{},
	}
}

// ReadOnlyRoom is a read-only room ([Space.ReadOnlyRoom]).
type ReadOnlyRoom struct {
	Room, Base, Owner string
	GrantsVersion     int64
	// Grants maps an admin's id to the owner's signature (128 hex) over "ghost-circle admin|<owner hex>|<id>".
	Grants    map[string]string
	GrantsSig string
}

// Grant names adminID an admin who may post, signed by owner (whose key must be this room's).
func (r *ReadOnlyRoom) Grant(owner *Keys, adminID string) error {
	if owner.PublicHex() != r.Owner {
		return ErrNotAllowed("only the owner names admins")
	}
	if r.Grants == nil {
		r.Grants = map[string]string{}
	}
	r.Grants[adminID] = hex.EncodeToString(owner.Sign([]byte("ghost-circle admin|" + r.Owner + "|" + adminID)))
	r.GrantsVersion++
	msg := "ghost-circle grants|" + r.Owner + "|" + itoa(r.GrantsVersion) + "|" + string(JSON(r.Grants))
	r.GrantsSig = hex.EncodeToString(owner.Sign([]byte(msg)))
	return nil
}

// JoinJSON answers what a join says of it (the "ro" of [Hub.Join]).
func (r *ReadOnlyRoom) JoinJSON() Obj {
	o := Obj{{"base", r.Base}, {"owner", r.Owner}, {"gv", r.GrantsVersion}, {"g", r.Grants}}
	if r.GrantsSig != "" {
		o.Set("gs", r.GrantsSig)
	}
	return o
}

// ErrNotAllowed is what is answered where a space's roles don't allow something.
type ErrNotAllowed string

func (e ErrNotAllowed) Error() string { return "uplink: not allowed: " + string(e) }
