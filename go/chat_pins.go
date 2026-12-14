package uplink

import (
	"errors"
	"fmt"
	"math"
	"slices"
)

// --- pinned messages and comments turned off (pins.go) -------------------------------------------------------------

// ErrNoSuchPost is the answer for turning comments on or off on a message that isn't a post held here.
var ErrNoSuchPost = errors.New("uplink: no such post")

// Pins answers the ids of the pinned messages, pinned message #1 first: the newest list from someone who may pin.
func (c *SpaceChat) Pins() []string {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.pins()
}

// pins is Pins. Holds c.mu.
func (c *SpaceChat) pins() []string {
	if l := c.pinBook.current(c.roster); l != nil {
		return slices.Clone(l.ids)
	}
	return []string{}
}

// Pinned answers the pinned messages held here, in order: an id whose message isn't held (yet) is left out.
func (c *SpaceChat) Pinned() []Message {
	c.mu.Lock()
	defer c.mu.Unlock()
	var out []Message
	for _, id := range c.pins() {
		if m, ok := c.byID[id]; ok {
			out = append(out, m.copy())
		}
	}
	return out
}

// MayPin says whether this install may pin: the owner, or someone who may manage messages.
func (c *SpaceChat) MayPin() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return mayPin(c.roster, c.me)
}

// Pin pins message id as pinned message #1; the rest move down, the last going past [PinsMost].
func (c *SpaceChat) Pin(id string) error {
	c.mu.Lock()
	if _, ok := c.byID[id]; !ok {
		c.mu.Unlock()
		return ErrNoSuchMessage
	}
	ids := append([]string{id}, slices.DeleteFunc(c.pins(), func(x string) bool { return x == id })...)
	c.mu.Unlock()
	return c.SetPins(ids[:min(len(ids), PinsMost)])
}

// Unpin unpins message id.
func (c *SpaceChat) Unpin(id string) error {
	return c.SetPins(slices.DeleteFunc(c.Pins(), func(x string) bool { return x == id }))
}

// SetPins sets the whole list of pinned messages, #1 first, signed: [PinsMost] at most, each once.
func (c *SpaceChat) SetPins(ids []string) error {
	list := make([]any, len(ids))
	for i, id := range ids {
		list[i] = id
	}
	read, ok := pinIDsOf(list)
	if !ok {
		return fmt.Errorf("not a pin list: %d message ids at most, each once", PinsMost)
	}
	c.mu.Lock()
	if !mayPin(c.roster, c.me) {
		c.mu.Unlock()
		return ErrNotAllowed("only the owner and those who manage messages pin")
	}
	// Later than the list that counts, or no reader would take it in its place.
	at := nowMs()
	if l := c.pinBook.current(c.roster); l != nil {
		at = max(at, l.at+1)
	}
	// Said before c.mu is let go, so two are said in the order of their times.
	packet, err := c.saySigned("pins", Obj{{"ids", list}, {"at", at}}, true)
	if err != nil {
		c.mu.Unlock()
		return err
	}
	out := c.takePins(&pinList{by: c.me, ids: read, at: at, packet: packet})
	c.mu.Unlock()
	c.emit(out)
	return nil
}

// takePins keeps l where it is its signer's newest. Holds c.mu.
func (c *SpaceChat) takePins(l *pinList) []ChatEvent {
	if !c.pinBook.take(l, c.roster) {
		return nil
	}
	return c.pinsMayHaveChanged()
}

// pinsMayHaveChanged tells of the pins where they changed. Holds c.mu.
func (c *SpaceChat) pinsMayHaveChanged() []ChatEvent {
	now := c.pins()
	if slices.Equal(now, c.pinsSaid) || (len(now) == 0 && len(c.pinsSaid) == 0) {
		return nil
	}
	c.pinsSaid = now
	return []ChatEvent{PinsEvent{slices.Clone(now)}}
}

// CommentsOpen says whether comments on post id are on, by the newest switch that counts. True for a post not held.
func (c *SpaceChat) CommentsOpen(id string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.commentsOpen(id)
}

// commentsOpen is CommentsOpen. Holds c.mu.
func (c *SpaceChat) commentsOpen(id string) bool {
	p, ok := c.byID[id]
	return !ok || c.openAt(p, math.MaxUint64)
}

// openAt says whether comments on post are open at time at. Holds c.mu.
func (c *SpaceChat) openAt(post *Message, at uint64) bool {
	return c.openAtIn(post, at, c.channel != nil && c.channel.NoComments)
}

// openAtIn is openAt, where the channel's comments are off or not as channelOff says. Holds c.mu.
func (c *SpaceChat) openAtIn(post *Message, at uint64, channelOff bool) bool {
	return commentsOpenAt(post.From, post.At, post.NoComments, c.switches.of[post.ID], c.roster, at, channelOff)
}

// MayTurnComments says whether this install may turn comments on post id on or off: its writer, the owner, or a
// moderator above them.
func (c *SpaceChat) MayTurnComments(id string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	p, ok := c.byID[id]
	return ok && p.Thread == "" && mayTurnComments(c.roster, c.me, p.From)
}

// SetComments turns comments on post id on (open) or off, for everyone, signed.
func (c *SpaceChat) SetComments(id string, open bool) error {
	c.mu.Lock()
	post, ok := c.byID[id]
	if !ok || post.Thread != "" {
		c.mu.Unlock()
		return ErrNoSuchPost
	}
	if !mayTurnComments(c.roster, c.me, post.From) {
		c.mu.Unlock()
		return ErrNotAllowed("only its writer and those above them who manage messages turn a post's comments on or off")
	}
	// Later than every switch on it, so this one is the newest.
	at := nowMs()
	if post.NoComments {
		at = max(at, post.At+1)
	}
	for _, s := range c.switches.of[id] {
		at = max(at, s.at+1)
	}
	// And later than every comment shown under it: one as late would be judged by this switch, and turned away.
	for _, m := range c.messages {
		if m.Thread == id {
			at = max(at, m.At+1)
		}
	}
	packet, err := c.saySigned("cmts", Obj{{"id", id}, {"on", open}, {"at", at}}, true)
	if err != nil {
		c.mu.Unlock()
		return err
	}
	out := c.takeSwitch(&commentSwitch{id: id, by: c.me, on: open, at: at, packet: packet})
	c.mu.Unlock()
	c.emit(out)
	return nil
}

// takeSwitch keeps s where it is its signer's newest on its post, and looks again under the post. Holds c.mu.
func (c *SpaceChat) takeSwitch(s *commentSwitch) []ChatEvent {
	was := c.commentsOpen(s.id)
	if !c.switches.take(s) {
		return nil
	}
	return c.lookAgainUnder(s.id, was)
}

// setAside keeps aside a comment written while comments on its post were off. Holds c.mu.
func (c *SpaceChat) setAside(m *Message) {
	c.aside = append(slices.DeleteFunc(c.aside, func(x *Message) bool { return x.ID == m.ID }), m)
	if len(c.aside) > asideMost {
		c.aside = c.aside[len(c.aside)-asideMost:]
	}
}

// lookAgainUnder looks again at what is under post id after its switches or the roster changed: what is now closed is
// taken out of sight (deepest and latest first, so no placeholder is left), and what is now open is taken again. Tells
// of a change from was. Holds c.mu.
func (c *SpaceChat) lookAgainUnder(id string, was bool) []ChatEvent {
	post, ok := c.byID[id]
	if !ok {
		return nil
	}
	var out []ChatEvent
	var shut []*Message
	for _, x := range c.messages {
		if x.Thread == id && !c.openAt(post, x.At) {
			shut = append(shut, x)
		}
	}
	for _, x := range c.held {
		if x.Thread == id && !c.openAt(post, x.At) {
			shut = append(shut, x)
		}
	}
	slices.SortFunc(shut, func(a, b *Message) int {
		if a.Depth != b.Depth {
			return b.Depth - a.Depth
		}
		return order(b, a)
	})
	for _, x := range shut {
		if c.drop(x.ID) {
			out = append(out, DeletedEvent{x.ID, x.From})
		}
		x.Automod = nil
		c.setAside(x)
	}
	var back []*Message
	c.aside = slices.DeleteFunc(c.aside, func(x *Message) bool {
		if x.Thread == id && c.openAt(post, x.At) {
			back = append(back, x)
			return true
		}
		return false
	})
	slices.SortFunc(back, func(a, b *Message) int {
		if a.Depth != b.Depth {
			return a.Depth - b.Depth
		}
		return order(a, b)
	})
	for _, x := range back {
		out = append(out, c.take(x)...)
	}
	if open := c.commentsOpen(id); open != was {
		out = append(out, CommentsEvent{id, open})
	}
	return out
}
