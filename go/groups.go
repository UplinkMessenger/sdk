package uplink

// Groups and channels, and group profiles (PROTOCOL.md, "Groups and channels" and "Group profiles"): a group is a space
// whose chat room also holds a signed list of channels, each a room of its own sharing the group's roster and, in a
// members-only group, its member list and keys. What a reader makes of each signed packet is here; the chat
// ([SpaceChat]) says and hears them. As js/src/groups.ts.

import (
	"encoding/hex"
	"fmt"
	"slices"
	"strings"
	"unicode/utf8"
)

const (
	// ChannelsMost is the most channels a group lists.
	ChannelsMost = 50
	// ChannelAboutMost is the most characters of a channel's line about it.
	ChannelAboutMost = 200
	// ProfileTextMost is the most characters of a group profile's description and about.
	ProfileTextMost = 1000
	// The most links, topics and request keys a group profile holds, and the most characters of a topic.
	ProfileLinksMost       = 8
	ProfileTopicsMost      = 16
	ProfileTopicMost       = 32
	ProfileRequestKeysMost = 8
	placeMost              = 2_147_483_647
)

// Channel is a channel of a group, as its list says it.
type Channel struct {
	// ID is 1 to 32 of a–z, 0–9, _ and -: its room is made from it, so it never changes.
	ID string
	// Name is its name, 64 characters at most.
	Name string
	// Kind is what it is for: "chat" (anyone who may chat posts) or "posts" (only those who lead the group post); a
	// kind a reader doesn't know is read as "posts".
	Kind string
	// Emoji is shown beside it; "" for none.
	Emoji string
	// About is a line about it, 200 characters at most; "" for none.
	About string
	// Place orders the channels: by place, then id.
	Place int64
	// NoComments says every post in it has comments off from the start.
	NoComments bool
}

// NewChannel answers a channel to list: "chat", place 0, comments on.
func NewChannel(id, name string) Channel { return Channel{ID: id, Name: name, Kind: "chat"} }

// Value answers it as the vectors write it.
func (c Channel) Value() Obj {
	opt := func(s string) any {
		if s == "" {
			return nil
		}
		return s
	}
	return Obj{{"id", c.ID}, {"name", c.Name}, {"kind", c.Kind}, {"emoji", opt(c.Emoji)}, {"about", opt(c.About)},
		{"place", c.Place}, {"noComments", c.NoComments}}
}

// IsChannelID answers whether s is a channel id.
func IsChannelID(s string) bool {
	if len(s) < 1 || len(s) > 32 {
		return false
	}
	for i := 0; i < len(s); i++ {
		if b := s[i]; (b < 'a' || b > 'z') && (b < '0' || b > '9') && b != '_' && b != '-' {
			return false
		}
	}
	return true
}

// ChannelRoom answers a channel's chat room: sha256("ghost-channel|" ‖ group room ‖ id), its first 16 bytes, as hex.
func ChannelRoom(groupRoom, id string) string {
	g, _ := hex.DecodeString(groupRoom)
	b := append(append([]byte("ghost-channel|"), g...), id...)
	return hex.EncodeToString(SHA256(b)[:16])
}

// ChannelSeed answers a channel's seed: derive(group seed, "channel|<id>"), as hex.
func ChannelSeed(groupSeed, id string) string {
	s, _ := hex.DecodeString(groupSeed)
	return hex.EncodeToString(Derive(s, "channel|"+id))
}

// ChannelEpochKey answers a channel's key for an epoch of a members-only group: derive(the group's key of that epoch,
// "channel|<id>").
func ChannelEpochKey(groupKey []byte, id string) []byte { return Derive(groupKey, "channel|"+id) }

func runes(s string) int { return utf8.RuneCountInString(s) }

// channelOf answers a channel as an entry of a list says it; false where it isn't one.
func channelOf(v any) (Channel, bool) {
	j, ok := v.(Obj)
	if !ok {
		return Channel{}, false
	}
	id, ok1 := j.Str("id")
	n, ok2 := j.Str("n")
	kind, ok3 := j.Str("k")
	name := cutText(n, 64)
	if !ok1 || !ok2 || !ok3 || !IsChannelID(id) || name == "" || runes(kind) < 1 || runes(kind) > 16 {
		return Channel{}, false
	}
	c := Channel{ID: id, Name: name, Kind: kind, NoComments: j.Get("nc") == true}
	if e, ok := j.Str("e"); ok && IsEmoji(e) {
		c.Emoji = e
	}
	if ds, ok := j.Str("ds"); ok {
		c.About = cutText(ds, ChannelAboutMost)
	}
	if o, ok := intIn(j, "o", 0, placeMost); ok {
		c.Place = o
	}
	return c, true
}

// channelsOf answers the channels a list's ch names, by place and then id; false where it is no list.
func channelsOf(ch any) ([]Channel, bool) {
	a, ok := ch.([]any)
	if !ok || len(a) > ChannelsMost {
		return nil, false
	}
	out := []Channel{}
	for _, j := range a {
		if c, ok := channelOf(j); ok && !slices.ContainsFunc(out, func(x Channel) bool { return x.ID == c.ID }) {
			out = append(out, c)
		}
	}
	slices.SortStableFunc(out, func(a, b Channel) int {
		if a.Place != b.Place {
			return int(a.Place - b.Place)
		}
		return strings.Compare(a.ID, b.ID)
	})
	return out, true
}

// channelJSON answers a channel as its list says it: {id, n, k, e?, ds?, o?, nc?}.
func channelJSON(c Channel) Obj {
	j := Obj{{"id", c.ID}, {"n", c.Name}, {"k", c.Kind}}
	if c.Emoji != "" {
		j = append(j, Field{"e", c.Emoji})
	}
	if c.About != "" {
		j = append(j, Field{"ds", c.About})
	}
	if c.Place != 0 {
		j = append(j, Field{"o", c.Place})
	}
	if c.NoComments {
		j = append(j, Field{"nc", true})
	}
	return j
}

// checkChannels refuses a list of channels a reader would read otherwise.
func checkChannels(cs []Channel) error {
	if len(cs) > ChannelsMost {
		return fmt.Errorf("uplink: a group has %d channels at most", ChannelsMost)
	}
	for i, c := range cs {
		switch {
		case !IsChannelID(c.ID):
			return fmt.Errorf("uplink: not a channel id: 1 to 32 of a-z, 0-9, _ and -: %q", c.ID)
		case slices.ContainsFunc(cs[:i], func(x Channel) bool { return x.ID == c.ID }):
			return fmt.Errorf("uplink: channel %s is listed twice", c.ID)
		case cutText(c.Name, 64) == "":
			return fmt.Errorf("uplink: channel %s has no name", c.ID)
		case runes(c.Kind) < 1 || runes(c.Kind) > 16:
			return fmt.Errorf("uplink: channel %s: a kind is 1 to 16 characters", c.ID)
		case c.Emoji != "" && !IsEmoji(c.Emoji):
			return fmt.Errorf("uplink: channel %s: not an emoji", c.ID)
		case c.Place < 0 || c.Place > placeMost:
			return fmt.Errorf("uplink: channel %s: a place is 0 to %d", c.ID, placeMost)
		}
	}
	return nil
}

// signedVersion is what orders a group's signed packets: a greater v, then a greater at, then the packet whose text
// sorts last.
type signedVersion struct {
	v, at  uint64
	packet string
}

func (s signedVersion) newerThan(held *signedVersion) bool {
	if held == nil {
		return true
	}
	if s.v != held.v {
		return s.v > held.v
	}
	if s.at != held.at {
		return s.at > held.at
	}
	return s.packet > held.packet
}

// versionOf answers v and at of a group packet's fields; false where either is not as the protocol says.
func versionOf(f Obj) (uint64, uint64, bool) {
	v, ok1 := intIn(f, "v", 1, TimeMost)
	at, ok2 := timeIn(f, "at")
	return uint64(v), at, ok1 && ok2
}

// groupList is a group's list of channels, held.
type groupList struct {
	signedVersion
	channels []Channel
}

// ProfileLink is a link in a group profile.
type ProfileLink struct {
	// Kind is what it is: "web", "x", "telegram", "discord", "youtube"… 1 to 16 characters.
	Kind string
	URL  string
}

// GroupProfile is what is shown of a group to anyone ([SpaceChat.Profile]). "" and nil are none.
type GroupProfile struct {
	Name string
	// Description is what the group is.
	Description string
	// About is about who runs it.
	About string
	// Avatar and Banner are its picture and banner: https:// links.
	Avatar string
	Banner string
	Links  []ProfileLink
	// Topics are what it is about: words or tags, as the app shows them.
	Topics []string
	// RequestKeys are the keys (66 hex) a request to join goes to.
	RequestKeys []string
}

// Value answers it as the vectors write it.
func (p GroupProfile) Value() Obj {
	opt := func(s string) any {
		if s == "" {
			return nil
		}
		return s
	}
	links := []any{}
	for _, l := range p.Links {
		links = append(links, Obj{{"kind", l.Kind}, {"url", l.URL}})
	}
	strs := func(a []string) []any {
		out := []any{}
		for _, s := range a {
			out = append(out, s)
		}
		return out
	}
	return Obj{{"name", opt(p.Name)}, {"description", opt(p.Description)}, {"about", opt(p.About)},
		{"avatar", opt(p.Avatar)}, {"banner", opt(p.Banner)}, {"links", links}, {"topics", strs(p.Topics)},
		{"requestKeys", strs(p.RequestKeys)}}
}

// HeldProfile is a group profile held: what it says, and the signed packet it came in.
type HeldProfile struct {
	V, At   uint64
	Profile GroupProfile
	// Packet is the signed packet, to hand on.
	Packet string
}

func (h *HeldProfile) version() *signedVersion {
	if h == nil {
		return nil
	}
	return &signedVersion{h.V, h.At, h.Packet}
}

// profileOf answers a profile as a gprof packet's fields say it: each field passed over where not as the protocol says.
func profileOf(f Obj) GroupProfile {
	text := func(k string, most int) string {
		s, _ := f.Str(k)
		return cutText(s, most)
	}
	link := func(k string) string {
		s, _ := f.Str(k)
		return EmbedLink(s)
	}
	list := func(k string) []any {
		a, _ := f.Get(k).([]any)
		return a
	}
	p := GroupProfile{
		Name: text("n", 64), Description: text("ds", ProfileTextMost), About: text("ab", ProfileTextMost),
		Avatar: link("av"), Banner: link("bn"),
	}
	for _, x := range list("ln") {
		if len(p.Links) >= ProfileLinksMost {
			break
		}
		l, ok := x.(Obj)
		if !ok {
			continue
		}
		k, _ := l.Str("k")
		u, _ := l.Str("u")
		k, u = strings.TrimSpace(k), EmbedLink(u)
		if u != "" && runes(k) >= 1 && runes(k) <= 16 {
			p.Links = append(p.Links, ProfileLink{k, u})
		}
	}
	for _, x := range list("tp") {
		if len(p.Topics) >= ProfileTopicsMost {
			break
		}
		s, _ := x.(string)
		if c := cutText(s, ProfileTopicMost); c != "" && !slices.Contains(p.Topics, c) {
			p.Topics = append(p.Topics, c)
		}
	}
	for _, x := range list("rq") {
		if len(p.RequestKeys) >= ProfileRequestKeysMost {
			break
		}
		if k, _ := x.(string); isPublicKey(k) && !slices.Contains(p.RequestKeys, k) {
			p.RequestKeys = append(p.RequestKeys, k)
		}
	}
	return p
}

// profileJSON answers a profile's fields as said (without v and at): only what is set, as every reader will read it.
func profileJSON(p GroupProfile) (Obj, error) {
	j := Obj{}
	put := func(k, v string, most int) {
		if c := cutText(v, most); c != "" {
			j = append(j, Field{k, c})
		}
	}
	put("n", p.Name, 64)
	put("ds", p.Description, ProfileTextMost)
	put("ab", p.About, ProfileTextMost)
	for _, x := range []struct{ k, v, what string }{{"av", p.Avatar, "avatar"}, {"bn", p.Banner, "banner"}} {
		if x.v == "" {
			continue
		}
		u := EmbedLink(x.v)
		if u == "" {
			return nil, fmt.Errorf("uplink: a profile's %s is an https:// link, %d characters at most", x.what, EmbedLinkMost)
		}
		j = append(j, Field{x.k, u})
	}
	if len(p.Links) > 0 {
		if len(p.Links) > ProfileLinksMost {
			return nil, fmt.Errorf("uplink: a profile has %d links at most", ProfileLinksMost)
		}
		ln := []any{}
		for _, l := range p.Links {
			k, u := strings.TrimSpace(l.Kind), EmbedLink(l.URL)
			if u == "" || runes(k) < 1 || runes(k) > 16 {
				return nil, fmt.Errorf("uplink: not a profile link: %v", l)
			}
			ln = append(ln, Obj{{"k", k}, {"u", u}})
		}
		j = append(j, Field{"ln", ln})
	}
	tp := []any{}
	var seen []string
	for _, t := range p.Topics {
		if c := cutText(t, ProfileTopicMost); c != "" && !slices.Contains(seen, c) {
			seen = append(seen, c)
			tp = append(tp, c)
		}
	}
	if len(tp) > ProfileTopicsMost {
		return nil, fmt.Errorf("uplink: a profile has %d topics at most", ProfileTopicsMost)
	}
	if len(tp) > 0 {
		j = append(j, Field{"tp", tp})
	}
	if len(p.RequestKeys) > 0 {
		if len(p.RequestKeys) > ProfileRequestKeysMost {
			return nil, fmt.Errorf("uplink: a profile names %d request keys at most", ProfileRequestKeysMost)
		}
		rq := []any{}
		seen = nil
		for _, k := range p.RequestKeys {
			if !isPublicKey(k) {
				return nil, fmt.Errorf("uplink: not a public key: %s", k)
			}
			if !slices.Contains(seen, k) {
				seen = append(seen, k)
				rq = append(rq, k)
			}
		}
		j = append(j, Field{"rq", rq})
	}
	return j, nil
}

// OpenGroupProfile reads a group profile from its signed packet's text alone, as a directory or a page to join from hands
// it on: checked against the group's chat room and its owner's key (66 hex). False where it isn't one, or isn't the
// owner's.
func OpenGroupProfile(packet, groupRoom, owner string) (*HeldProfile, bool) {
	f, _, ok := OpenSigned(packet, "gprof", groupRoom)
	if !ok {
		return nil, false
	}
	if k, _ := f.Str("k"); k != owner {
		return nil, false
	}
	v, at, ok := versionOf(f)
	if !ok {
		return nil, false
	}
	return &HeldProfile{V: v, At: at, Profile: profileOf(f), Packet: packet}, true
}
