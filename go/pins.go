package uplink

// Pinned messages and comments turned off (PROTOCOL.md, "Pinned messages" and "Comments turned off"): what a reader
// keeps of each signed packet, and what counts by the roster held. The chat ([SpaceChat]) says and hears them.

import (
	"slices"
	"unicode/utf8"
)

const (
	// PinsMost is the most messages pinned at once.
	PinsMost = 20
	// The most signers whose pin lists are kept; whose comment switches are kept on one post; posts whose switches
	// are kept.
	pinSignersMost    = 64
	switchSignersMost = 20
	switchPostsMost   = 5000
)

// pinList is a signed pin list: the whole ordered list its signer pinned.
type pinList struct {
	by     string
	ids    []string
	at     uint64
	packet string
}

// commentSwitch is a signed switch turning comments on post id on or off.
type commentSwitch struct {
	id, by string
	on     bool
	at     uint64
	packet string
}

// isMessageID says whether v is a message id as a pin list or a switch names one: 1 to 64 characters.
func isMessageID(v any) bool {
	s, ok := v.(string)
	return ok && s != "" && utf8.RuneCountInString(s) <= 64
}

// pinIDsOf answers a pin list's "ids": 0 to PinsMost message ids, each once; false for anything else.
func pinIDsOf(v any) ([]string, bool) {
	list, ok := v.([]any)
	if !ok || len(list) > PinsMost {
		return nil, false
	}
	out := make([]string, 0, len(list))
	for _, x := range list {
		if !isMessageID(x) || slices.Contains(out, x.(string)) {
			return nil, false
		}
		out = append(out, x.(string))
	}
	return out, true
}

// later says whether (at, packet) comes after (bAt, bPacket): later, or as late and its text sorts last (by bytes,
// which is by scalar values).
func later(at uint64, packet string, bAt uint64, bPacket string) bool {
	return at > bAt || (at == bAt && packet > bPacket)
}

// mayPin says whether id may pin: the owner, or someone not banned who may manage messages.
func mayPin(r *Roster, id string) bool {
	return r.IsOwner(id) || r.Can(id, PermManageMessages)
}

// mayTurnComments says whether by may turn comments on a post by writer on or off: its writer (not banned), the owner,
// or someone above the writer who may manage messages.
func mayTurnComments(r *Roster, by, writer string) bool {
	if by == writer {
		return !r.IsBanned(by)
	}
	return r.IsOwner(by) || (r.Can(by, PermManageMessages) && r.Outranks(by, writer))
}

// pinBook keeps each signer's newest pin list, the one heard longest ago first.
type pinBook struct{ lists []*pinList }

// take keeps l where it is the newest of its signer's; false where it isn't.
func (b *pinBook) take(l *pinList, roster *Roster) bool {
	if i := slices.IndexFunc(b.lists, func(h *pinList) bool { return h.by == l.by }); i >= 0 {
		if !later(l.at, l.packet, b.lists[i].at, b.lists[i].packet) {
			return false
		}
		b.lists = slices.Delete(b.lists, i, i+1)
	}
	b.lists = append(b.lists, l)
	for len(b.lists) > pinSignersMost {
		// One the roster doesn't let pin goes first; only where there is none, the one heard longest ago.
		i := max(slices.IndexFunc(b.lists, func(h *pinList) bool { return !mayPin(roster, h.by) }), 0)
		b.lists = slices.Delete(b.lists, i, i+1)
	}
	return true
}

// current answers the list that counts by roster: the newest from a signer who may pin; nil where none.
func (b *pinBook) current(roster *Roster) *pinList {
	var best *pinList
	for _, l := range b.lists {
		if mayPin(roster, l.by) && (best == nil || later(l.at, l.packet, best.at, best.packet)) {
			best = l
		}
	}
	return best
}

// switchBook keeps, for each post and signer, the newest comment switch; posts and signers the one heard longest ago
// first.
type switchBook struct {
	posts []string
	of    map[string][]*commentSwitch
}

// take keeps s where it is the newest of its signer's on its post; false where it isn't.
func (b *switchBook) take(s *commentSwitch) bool {
	if b.of == nil {
		b.of = map[string][]*commentSwitch{}
	}
	of := b.of[s.id]
	if i := slices.IndexFunc(of, func(h *commentSwitch) bool { return h.by == s.by }); i >= 0 {
		if !later(s.at, s.packet, of[i].at, of[i].packet) {
			return false
		}
		of = slices.Delete(slices.Clone(of), i, i+1)
	}
	of = append(of, s)
	if len(of) > switchSignersMost {
		of = of[len(of)-switchSignersMost:]
	}
	b.of[s.id] = of
	b.posts = append(slices.DeleteFunc(b.posts, func(id string) bool { return id == s.id }), s.id)
	for len(b.posts) > switchPostsMost {
		delete(b.of, b.posts[0])
		b.posts = b.posts[1:]
	}
	return true
}

// commentsOpenAt says whether comments on a post by writer, written at postAt (nc: sent with comments off), are open
// at time at: the switch that counts with the greatest at no later than this one is on, or there is none. nc counts as
// its writer's off switch at the post's own time, and sorts before any packet as late. In a channel whose comments are
// off (channelOff), they start off, before every switch.
func commentsOpenAt(writer string, postAt uint64, nc bool, switches []*commentSwitch, roster *Roster, at uint64, channelOff bool) bool {
	found, on, bestAt, bestPacket, isPacket, floor := channelOff, !channelOff, uint64(0), "", false, channelOff
	if nc && postAt <= at && mayTurnComments(roster, writer, writer) {
		found, on, bestAt, floor = true, false, postAt, false
	}
	for _, s := range switches {
		if s.at > at || !mayTurnComments(roster, s.by, writer) {
			continue
		}
		if !found || floor || s.at > bestAt || (s.at == bestAt && (!isPacket || s.packet > bestPacket)) {
			found, on, bestAt, bestPacket, isPacket, floor = true, s.on, s.at, s.packet, true, false
		}
	}
	return on
}
