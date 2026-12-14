package uplink

// --- moderation (moderation.go) ------------------------------------------------------------------------------------
//
// Hiding for review, timeouts, a moderator's ban, kicks and reports, said and heard (PROTOCOL.md, "Moderation"), and
// the may* checks each mutator calls. As js/src/chat.ts.
//
// Locks: a group's timeouts, bans and report keys (modBooks) are its channels' too, under their own lock, taken after a
// chat's c.mu and never the other way round. What one chat changes of them is looked at again in the others once its
// c.mu is let go.

import (
	"encoding/hex"
	"errors"
	"fmt"
	"slices"
	"sort"
	"sync"
	"time"
)

// modBooks are a group's timeouts, bans and the keys reports go to, shared with its channels.
type modBooks struct {
	mu         sync.Mutex
	timeouts   timeoutBook
	bans       banBook
	reportKeys reportKeysBook
}

// hiddenVerdict is why a message a moderator hid is held.
func hiddenVerdict() AutomodVerdict {
	return AutomodVerdict{Action: AutomodHold, Reasons: []AutomodReason{{Category: AutomodModerator}}}
}

// heldAsHidden says whether m is held because a moderator hid it.
func heldAsHidden(m *Message) bool {
	return m.Automod != nil && len(m.Automod.Reasons) == 1 && m.Automod.Reasons[0].Category == AutomodModerator
}

// root answers the group this is a channel of, or this chat: where timeouts, bans and where reports go are said.
func (c *SpaceChat) root() *SpaceChat {
	if c.group != nil {
		return c.group
	}
	return c
}

// heldOrShown answers the message with id, shown or held; nil where neither. Holds c.mu.
func (c *SpaceChat) heldOrShown(id string) *Message {
	if m, ok := c.byID[id]; ok {
		return m
	}
	return c.held[id]
}

// --- who may -------------------------------------------------------------------------------------------------------

// RoleOf answers the role memberID holds, by the roster held: for a badge.
func (c *SpaceChat) RoleOf(memberID string) Role {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.roster.RoleOf(memberID).clone()
}

// MayDelete says whether this install may delete message id: its own, or the owner, or one who manages messages above
// its writer.
func (c *SpaceChat) MayDelete(id string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	m := c.heldOrShown(id)
	return m != nil && MayDeleteBy(c.roster, c.me, m.From)
}

// MayHide says whether this install may hide message id for review: as [SpaceChat.MayDelete], never its own.
func (c *SpaceChat) MayHide(id string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	m := c.heldOrShown(id)
	return m != nil && MayHideBy(c.roster, c.me, m.From)
}

// MayApprove says whether this install may let held message id through: the owner, or one who manages messages above
// its writer.
func (c *SpaceChat) MayApprove(id string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.mayApprove(id)
}

// mayApprove is MayApprove. Holds c.mu.
func (c *SpaceChat) mayApprove(id string) bool {
	m, ok := c.held[id]
	return ok && above(c.roster, c.me, m.From)
}

// MayTimeout says whether this install may time memberID out: the owner, or one above them who may mute others.
func (c *SpaceChat) MayTimeout(memberID string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return MayTimeoutBy(c.roster, c.me, memberID)
}

// MayRemove says whether this install may put memberID out ([SpaceChat.Kick]): one above them who may remove members,
// and in a members-only space one who may change the member list too.
func (c *SpaceChat) MayRemove(memberID string) bool {
	c.mu.Lock()
	may := MayRemoveBy(c.roster, c.me, memberID)
	c.mu.Unlock()
	return may && c.mayManageList()
}

// mayManageList says whether this install may change the member list; true in a space with none.
func (c *SpaceChat) mayManageList() bool {
	if c.mo == nil {
		return true
	}
	c.mo.mu.Lock()
	defer c.mo.mu.Unlock()
	return c.mo.st.MayManage(c.me)
}

// MayBan says whether this install may ban memberID: the owner, or one above them who may ban.
func (c *SpaceChat) MayBan(memberID string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.mayBan(memberID)
}

// mayBan is MayBan. Holds c.mu.
func (c *SpaceChat) mayBan(memberID string) bool {
	r := c.roster
	return MayBanBy(r, c.me, memberID) && (r.IsOwner(c.me) || !r.IsBanned(c.me))
}

// MaySetRole says whether this install may give memberID role ([SpaceChat.SetRole]): the owner, or an admin; admin only
// the owner gives. Nobody changes the owner's.
func (c *SpaceChat) MaySetRole(memberID, role string) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return MaySetRoleBy(c.roster, c.me, memberID, role)
}

// AssignableRoles answers the roles this install may give memberID, highest first.
func (c *SpaceChat) AssignableRoles(memberID string) []Role {
	c.mu.Lock()
	defer c.mu.Unlock()
	all := c.roster.Roles
	if len(all) == 0 {
		all = DefaultRoles(c.space.Kind)
	}
	out := []Role{}
	for _, x := range all {
		if MaySetRoleBy(c.roster, c.me, memberID, x.ID) {
			out = append(out, x.clone())
		}
	}
	slices.SortStableFunc(out, func(a, b Role) int {
		switch {
		case a.Rank > b.Rank:
			return -1
		case a.Rank < b.Rank:
			return 1
		}
		return 0
	})
	return out
}

// --- putting out and banning ---------------------------------------------------------------------------------------

// KickResult is what [SpaceChat.Kick] did.
type KickResult struct {
	// RemovedFromList is whether they are off the member list now: false in a space with none.
	RemovedFromList bool
}

// BanResult is what [SpaceChat.BanMember] did.
type BanResult struct {
	// RemovedFromList is whether they are off the member list now; nil in a space that has none. A ban takes them off
	// it only where this install may change it, or a backend that may does ([SpaceChat.KeepBannedOffList]).
	RemovedFromList *bool
}

// Kick puts memberID out now; they may be invited again, or ask again. In a space open to anyone with its link they
// are put out of the room; in a members-only space they are taken off the member list too, so only the owner and the
// list's admins may.
func (c *SpaceChat) Kick(memberID string) (KickResult, error) {
	c.mu.Lock()
	may := MayRemoveBy(c.roster, c.me, memberID)
	c.mu.Unlock()
	if !may {
		return KickResult{}, ErrNotAllowed("you can't remove them")
	}
	if !c.mayManageList() {
		return KickResult{}, ErrNotAllowed("only the owner and the list's admins remove members")
	}
	off, err := c.offTheList(memberID)
	if err != nil {
		return KickResult{}, err
	}
	if _, err := c.saySigned("kick", Obj{{"to", memberID}}, false); err != nil {
		return KickResult{}, err
	}
	return KickResult{off != nil && *off}, nil
}

// Ban bans id for good and puts them out now: [SpaceChat.BanMember] with no reason.
func (c *SpaceChat) Ban(id string) error {
	_, err := c.BanMember(id, "")
	return err
}

// BanMember bans id for good and puts them out now. An admin is one no longer, also once the ban is lifted. Where this
// install may change the roster the ban is written in it; where not (a moderator), it goes as a signed "ban" packet,
// which every library takes as the roster's own, with reason ("" for none).
func (c *SpaceChat) BanMember(id, reason string) (BanResult, error) {
	c.mu.Lock()
	may, manage := c.mayBan(id), c.roster.CanManage(c.me)
	c.mu.Unlock()
	if !may {
		return BanResult{}, ErrNotAllowed("you can't ban them")
	}
	if manage {
		if _, err := c.UpdateRoster(func(r *Roster) { r.Banned[id] = true; r.DropAdmin(id) }); err != nil {
			return BanResult{}, err
		}
	} else if err := c.sayBan(id, true, reason); err != nil {
		return BanResult{}, err
	}
	if _, err := c.saySigned("kick", Obj{{"to", id}}, false); err != nil {
		return BanResult{}, err
	}
	off, err := c.offTheList(id)
	return BanResult{off}, err
}

// offTheList takes id off the member list where this install may; answers whether they are off it now (nil: no list).
func (c *SpaceChat) offTheList(id string) (*bool, error) {
	if c.mo == nil {
		return nil, nil
	}
	c.mo.mu.Lock()
	_, member := c.mo.st.Members[id]
	known, may := c.mo.st.Members != nil, c.mo.st.MayManage(c.me)
	c.mo.mu.Unlock()
	off := false
	if !member {
		return &known, nil
	}
	if !may {
		return &off, nil
	}
	if _, err := c.RemoveMembers([]string{id}); err != nil {
		return &off, err
	}
	off = true
	return &off, nil
}

// Unban lets id back in, as an admin only where the owner lifts a ban that left them one. A ban in the roster is lifted
// by those who may change it; a "ban" packet's, by anyone who may ban them.
func (c *SpaceChat) Unban(id string) error {
	c.mu.Lock()
	r := c.roster
	c.mod.mu.Lock()
	byPacket := c.mod.bans.current(r, id) != nil
	c.mod.mu.Unlock()
	manage, inRoster, may := r.CanManage(c.me), r.Banned[id], MayBanBy(r, c.me, id)
	c.mu.Unlock()
	if manage {
		if _, err := c.UpdateRoster(func(r *Roster) {
			delete(r.Banned, id)
			if !r.IsOwner(c.hub.Keys().ID()) {
				r.DropAdmin(id)
			}
		}); err != nil {
			return err
		}
		if byPacket {
			return c.sayBan(id, false, "")
		}
		return nil
	}
	if inRoster || !byPacket || !may {
		return ErrNotAllowed("you can't lift that ban")
	}
	return c.sayBan(id, false, "")
}

// Banned answers everyone banned here, sorted: by the roster, and by "ban" packets that count.
func (c *SpaceChat) Banned() []string {
	c.mu.Lock()
	defer c.mu.Unlock()
	all := sortedKeys(c.roster.Banned)
	for id, on := range c.roster.AlsoBanned {
		if on && !slices.Contains(all, id) {
			all = append(all, id)
		}
	}
	slices.Sort(all)
	return all
}

// sayBan says a "ban" packet, in the group's room.
func (c *SpaceChat) sayBan(to string, on bool, reason string) error {
	root := c.root()
	at := nowMs()
	c.mod.mu.Lock()
	if b := c.mod.bans.newest(to); b != nil {
		at = max(at, b.at+1)
	}
	c.mod.mu.Unlock()
	rs := reasonOf(reason, ReasonMost)
	fields := Obj{{"mb", to}, {"on", on}, {"at", at}}
	if rs != "" {
		fields = append(fields, Field{"rs", rs})
	}
	packet, err := root.saySigned("ban", fields, true)
	if err != nil {
		return err
	}
	c.mod.mu.Lock()
	took := c.mod.bans.take(&banSwitch{to: to, on: on, at: at, by: c.me, reason: rs, packet: packet})
	c.mod.mu.Unlock()
	if took {
		root.bansChanged()
	}
	return nil
}

// applyBans bans by the "ban" packets whoever they ban now, by the roster held, in a group (or a space with no
// channels); was is who they banned before. Holds c.mu.
func (c *SpaceChat) applyBans(was map[string]bool) []ChatEvent {
	c.mod.mu.Lock()
	now := c.mod.bans.banned(c.roster)
	c.mod.mu.Unlock()
	if !sameSet(now, c.roster.AlsoBanned) {
		// A roster held may be a channel's too: never changed, only replaced.
		r := c.roster.Clone()
		r.AlsoBanned = now
		c.roster = r
	}
	var out []ChatEvent
	for _, id := range sortedKeys(now) {
		if !was[id] {
			out = append(out, BannedEvent{id, true})
		}
	}
	for _, id := range sortedKeys(was) {
		if !now[id] {
			out = append(out, BannedEvent{id, false})
		}
	}
	return out
}

// bansChanged looks again, in a group, at who the "ban" packets ban, and hands it to its channels.
func (c *SpaceChat) bansChanged() {
	c.mu.Lock()
	out := c.applyBans(c.roster.AlsoBanned)
	now := c.roster.AlsoBanned
	c.mu.Unlock()
	for _, ch := range c.channelChats() {
		ch.mu.Lock()
		if !sameSet(ch.roster.AlsoBanned, now) {
			r := ch.roster.Clone()
			r.AlsoBanned = cloneMap(now)
			ch.roster = r
		}
		ch.mu.Unlock()
	}
	c.emit(out)
}

func sameSet(a, b map[string]bool) bool {
	return slices.Equal(sortedKeys(a), sortedKeys(b))
}

// --- hiding for review ---------------------------------------------------------------------------------------------

// Hide hides message id for review, for everyone but its writer, until it is shown again ([SpaceChat.Unhide]).
func (c *SpaceChat) Hide(id string) error { return c.hideOrShow(id, true) }

// Unhide shows message id again after [SpaceChat.Hide]. The automod may still hold it.
func (c *SpaceChat) Unhide(id string) error { return c.hideOrShow(id, false) }

func (c *SpaceChat) hideOrShow(id string, on bool) error {
	c.mu.Lock()
	m := c.heldOrShown(id)
	if m == nil {
		c.mu.Unlock()
		return ErrNoSuchMessage
	}
	if !MayHideBy(c.roster, c.me, m.From) {
		c.mu.Unlock()
		return ErrNotAllowed("you can't hide that message")
	}
	out, err := c.sayHide(m, on)
	c.mu.Unlock()
	c.emit(out)
	return err
}

// sayHide says a switch hiding m, or showing it again. Holds c.mu.
func (c *SpaceChat) sayHide(m *Message, on bool) ([]ChatEvent, error) {
	// Later than every switch on it, so this one is the newest.
	at := nowMs()
	for _, s := range c.hides.of[m.ID] {
		at = max(at, s.at+1)
	}
	packet, err := c.saySigned("hide", Obj{{"id", m.ID}, {"on", on}, {"at", at}}, true)
	if err != nil {
		return nil, err
	}
	return c.takeHide(&hideSwitch{id: m.ID, by: c.me, on: on, at: at, packet: packet}), nil
}

// hiddenBy answers the switch that hides m now; nil where none does. Holds c.mu.
func (c *SpaceChat) hiddenBy(m *Message) *hideSwitch {
	if s := c.hides.current(c.roster, m.ID, m.From); s != nil && s.on {
		return s
	}
	return nil
}

// takeHide keeps s where it is its signer's newest on its message, and looks again at the message. Holds c.mu.
func (c *SpaceChat) takeHide(s *hideSwitch) []ChatEvent {
	if !c.hides.take(s) {
		return nil
	}
	return c.lookAgainHidden(s.id)
}

// lookAgainHidden looks again at whether message id is hidden: taken out of sight (what is under it waiting for it),
// or shown again. Holds c.mu.
func (c *SpaceChat) lookAgainHidden(id string) []ChatEvent {
	shown := c.byID[id]
	held := c.held[id]
	m := shown
	if m == nil {
		m = held
	}
	if m == nil {
		return nil
	}
	h := c.hiddenBy(m)
	by := c.hides.lastBy(id)
	if h != nil {
		by = h.by
	}
	told := HiddenEvent{id, m.From, h != nil, by}
	if m.From == c.me {
		// The writer's own: still shown to them, marked.
		was := m.Hidden != nil
		m.Hidden = nil
		if h != nil {
			m.Hidden = &Hidden{h.by, h.at}
		}
		if was != (h != nil) {
			return []ChatEvent{told}
		}
		return nil
	}
	var out []ChatEvent
	switch {
	case shown != nil && h != nil:
		// Replies under it wait for it, as under a held message: deepest first, so no placeholder is left.
		var under []*Message
		for _, x := range c.messages {
			if c.hangsFrom(x, id) {
				under = append(under, x)
			}
		}
		slices.SortFunc(under, func(a, b *Message) int {
			if a.Depth != b.Depth {
				return b.Depth - a.Depth
			}
			return order(b, a)
		})
		for _, x := range under {
			if c.drop(x.ID) {
				out = append(out, DeletedEvent{x.ID, x.From})
			}
			parent := x.Parent
			if parent == "" {
				parent = x.Thread
			}
			c.wait(parent, x)
		}
		c.drop(id)
		v := hiddenVerdict()
		out = append(out, DeletedEvent{id, m.From})
		out = append(out, c.hold(m, &v)...)
		out = append(out, told)
	case held != nil:
		was := heldAsHidden(held)
		if v := c.verdict(m); v == nil {
			out = append(out, c.release(id, by)...)
		} else {
			m.Automod = v
		}
		if was != (h != nil) {
			out = append(out, told)
		}
	}
	return out
}

// hangsFrom says whether x is under message id in its thread, at any depth. Holds c.mu.
func (c *SpaceChat) hangsFrom(x *Message, id string) bool {
	p := x.Parent
	if p == "" {
		p = x.Thread
	}
	for i := 0; p != "" && i <= ThreadDepthMost; i++ {
		if p == id {
			return true
		}
		if up, ok := c.byID[p]; ok {
			p = up.Parent
			if p == "" {
				p = up.Thread
			}
		} else if g, ok := c.gone[p]; ok {
			p = g.parent
			if p == "" {
				p = g.thread
			}
		} else {
			p = ""
		}
	}
	return false
}

// Reject takes held message id away, for everyone: [SpaceChat.Delete] of a held message.
func (c *SpaceChat) Reject(id string) error {
	c.mu.Lock()
	_, ok := c.held[id]
	c.mu.Unlock()
	if !ok {
		return ErrNoSuchHeldMessage
	}
	return c.Delete(id)
}

// HeldCount answers how many messages are held for review here: for a badge.
func (c *SpaceChat) HeldCount() int {
	c.mu.Lock()
	defer c.mu.Unlock()
	return len(c.held)
}

// --- timeouts ------------------------------------------------------------------------------------------------------

// TimeoutOptions say how long a timeout lasts, and where.
type TimeoutOptions struct {
	// Until is when it ends, in milliseconds since 1970, or [TimeoutForever].
	Until uint64
	// Channel is the one channel of the group it holds in; "" for everywhere.
	Channel string
	// Reason is said with it; "" for none.
	Reason string
}

// Timeout times memberID out until o.Until: what they write, react or edit from now until then isn't taken, everywhere
// in the group or in one channel of it. In a channel, said through its group. Only the owner, and those above them who
// may mute others, can.
func (c *SpaceChat) Timeout(memberID string, o TimeoutOptions) error {
	if !c.MayTimeout(memberID) {
		return ErrNotAllowed("you can't time them out")
	}
	return c.sayTimeout(memberID, o.Until, o.Channel, o.Reason)
}

// EndTimeout ends memberID's timeout, everywhere or in channel (""). What they wrote while it lasted stays out.
func (c *SpaceChat) EndTimeout(memberID, channel string) error {
	if !c.MayTimeout(memberID) {
		return ErrNotAllowed("you can't time them out")
	}
	return c.sayTimeout(memberID, 0, channel, "")
}

// TimedOut answers memberID's timeout now, where they have one: until when, and who said it. In channel (in a channel's
// chat, "" is its own), one of the whole group or of that channel.
func (c *SpaceChat) TimedOut(memberID, channel string) (Timeout, bool) {
	if channel == "" {
		channel = c.space.ChannelOf.ID
	}
	c.mu.Lock()
	r := c.roster
	c.mu.Unlock()
	c.mod.mu.Lock()
	defer c.mod.mu.Unlock()
	if t := c.mod.timeouts.at(r, memberID, channel, nowMs()); t != nil {
		return *t, true
	}
	return Timeout{}, false
}

// sayTimeout says a "tmo" packet, in the group's room.
func (c *SpaceChat) sayTimeout(to string, until uint64, ch, reason string) error {
	root := c.root()
	if ch != "" {
		root.mu.Lock()
		listed := root.groupList != nil && slices.ContainsFunc(root.groupList.channels, func(x Channel) bool { return x.ID == ch })
		root.mu.Unlock()
		if !listed {
			return ErrNoSuchChannel
		}
	}
	at := nowMs()
	c.mod.mu.Lock()
	if t := c.mod.timeouts.newest(to, ch); t != nil {
		at = max(at, t.At+1)
	}
	c.mod.mu.Unlock()
	if until != 0 && (until > TimeMost || until <= at) {
		return errors.New("not a timeout: it ends after it starts")
	}
	rs := reasonOf(reason, ReasonMost)
	// "mb", not "to": a packet with a "to" is for that one reader alone.
	fields := Obj{{"mb", to}, {"u", until}, {"at", at}}
	if ch != "" {
		fields = append(fields, Field{"ch", ch})
	}
	if rs != "" {
		fields = append(fields, Field{"rs", rs})
	}
	packet, err := root.saySigned("tmo", fields, true)
	if err != nil {
		return err
	}
	t := &Timeout{Member: to, Channel: ch, Until: until, At: at, By: c.me, Reason: rs, packet: packet}
	c.mod.mu.Lock()
	took := c.mod.timeouts.take(t)
	c.mod.mu.Unlock()
	if took {
		root.timeoutsChanged(t, nil)
	}
	return nil
}

// timedOutAt answers the timeout that held who at time at here; nil where none did. Holds c.mu.
func (c *SpaceChat) timedOutAt(who string, at uint64) *Timeout {
	c.mod.mu.Lock()
	defer c.mod.mu.Unlock()
	return c.mod.timeouts.at(c.roster, who, c.space.ChannelOf.ID, at)
}

// mustNotBeTimedOut answers the refusal where this install is timed out now; nil where it isn't. Holds c.mu.
func (c *SpaceChat) mustNotBeTimedOut() error {
	t := c.timedOutAt(c.me, nowMs())
	if t == nil {
		return nil
	}
	until := "it is lifted"
	if t.Until < TimeoutForever && t.Until <= 8_640_000_000_000_000 {
		until = time.UnixMilli(int64(t.Until)).UTC().Format("2006-01-02T15:04:05.000Z")
	}
	return ErrNotAllowed("you are timed out until " + until)
}

// timeoutsChanged looks again, in a group and every channel open from it but except, at what t's member wrote.
func (c *SpaceChat) timeoutsChanged(t *Timeout, except *SpaceChat) {
	for _, x := range append([]*SpaceChat{c}, c.channelChats()...) {
		if x == except {
			continue
		}
		x.mu.Lock()
		out := x.lookHereTimedOut(t)
		x.mu.Unlock()
		x.emit(out)
	}
}

// lookHereTimedOut looks again at what t's member wrote here, and tells of their timeout where t is about here. Holds
// c.mu.
func (c *SpaceChat) lookHereTimedOut(t *Timeout) []ChatEvent {
	out := c.lookAgainTimedOut(t.Member)
	ch := c.space.ChannelOf.ID
	if t.Channel != "" && t.Channel != ch {
		return out
	}
	var until uint64
	if now := c.timedOutAt(t.Member, nowMs()); now != nil {
		until = now.Until
	}
	return append(out, TimeoutEvent{t.Member, until, ch})
}

// asideTimedOut keeps m aside, written while its writer was timed out. Holds c.mu.
func (c *SpaceChat) asideTimedOut(m *Message) {
	c.timedAside = append(slices.DeleteFunc(c.timedAside, func(x *Message) bool { return x.ID == m.ID }), m)
	if len(c.timedAside) > timedOutAsideMost {
		c.timedAside = c.timedAside[len(c.timedAside)-timedOutAsideMost:]
	}
}

// lookAgainTimedOut takes out of sight what to wrote while timed out, deepest and latest first, and takes again what no
// timeout holds now. Holds c.mu.
func (c *SpaceChat) lookAgainTimedOut(to string) []ChatEvent {
	var out []ChatEvent
	var gone []*Message
	for _, x := range c.messages {
		if x.From == to && c.timedOutAt(to, x.At) != nil {
			gone = append(gone, x)
		}
	}
	for _, x := range c.held {
		if x.From == to && c.timedOutAt(to, x.At) != nil {
			gone = append(gone, x)
		}
	}
	slices.SortFunc(gone, func(a, b *Message) int {
		if a.Depth != b.Depth {
			return b.Depth - a.Depth
		}
		return order(b, a)
	})
	for _, x := range gone {
		if c.drop(x.ID) {
			out = append(out, DeletedEvent{x.ID, x.From})
		}
		x.Automod = nil
		c.asideTimedOut(x)
	}
	var back []*Message
	c.timedAside = slices.DeleteFunc(c.timedAside, func(x *Message) bool {
		if x.From == to && c.timedOutAt(to, x.At) == nil {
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
	return out
}

// --- reports -------------------------------------------------------------------------------------------------------

// ReportKeys answers the keys (66 hex) reports here go to: the newest list the owner or an admin said
// ([SpaceChat.SetReportKeys]), else the owner's key. Empty in a space with no owner.
func (c *SpaceChat) ReportKeys() []string {
	c.mu.Lock()
	r := c.roster
	c.mu.Unlock()
	c.mod.mu.Lock()
	l := c.mod.reportKeys.current(r)
	c.mod.mu.Unlock()
	switch {
	case l != nil:
		return slices.Clone(l.keys)
	case c.space.Owner != "":
		return []string{c.space.Owner}
	}
	return []string{}
}

// SetReportKeys says, signed, where reports here go: [ReportKeysMost] keys at most. Only the owner and admins can.
func (c *SpaceChat) SetReportKeys(keys []string) error {
	c.mu.Lock()
	r := c.roster
	may := MaySetReportKeysBy(r, c.me)
	c.mu.Unlock()
	if !may {
		return ErrNotAllowed("only the owner and admins say where reports go")
	}
	ks := make([]any, len(keys))
	for i, k := range keys {
		ks[i] = k
	}
	list, ok := reportKeysOf(ks)
	if !ok {
		return fmt.Errorf("not a list of report keys: %d public keys at most, each once", ReportKeysMost)
	}
	at := nowMs()
	c.mod.mu.Lock()
	if held := c.mod.reportKeys.current(r); held != nil {
		at = max(at, held.at+1)
	}
	c.mod.mu.Unlock()
	packet, err := c.root().saySigned("rkeys", Obj{{"ks", ks}, {"at", at}}, true)
	if err != nil {
		return err
	}
	c.mod.mu.Lock()
	c.mod.reportKeys.take(&reportKeysList{keys: list, at: at, by: c.me, packet: packet})
	c.mod.mu.Unlock()
	return nil
}

// ReportOptions say why a report is made.
type ReportOptions struct {
	// Reason is one of [ReportReasons].
	Reason ReportReason
	// Note is the reporter's words, cut to [NoteMost]; "" for none.
	Note string
}

// Report reports a message or a member to those reports here go to ([SpaceChat.ReportKeys]), sealed to each, so
// nobody else reads it. A message's report carries what it said, signed by its writer ([SpaceChat.ReportEvidence]).
// [ReportsPerMinute] a minute at most.
func (c *SpaceChat) Report(target ReportTarget, o ReportOptions) error {
	mine := c.hub.Keys().PublicHex()
	keys := slices.DeleteFunc(c.ReportKeys(), func(k string) bool { return k == mine })
	if len(keys) == 0 {
		return errors.New("uplink: no one takes reports here")
	}
	if !slices.Contains(ReportReasons, o.Reason) {
		return fmt.Errorf("not a reason: one of %s", reasonsSaid())
	}
	var tg Obj
	ev := ""
	c.mu.Lock()
	if target.Message != "" {
		m := c.heldOrShown(target.Message)
		if m == nil {
			c.mu.Unlock()
			return ErrNoSuchMessage
		}
		ev = EvidenceOf(*m)
		tg = Obj{{"m", target.Message}}
	} else {
		if !isID(target.Member) {
			c.mu.Unlock()
			return errors.New("uplink: no such member")
		}
		tg = Obj{{"u", target.Member}}
	}
	now := nowMs()
	c.reportsSent = slices.DeleteFunc(c.reportsSent, func(t uint64) bool { return now-t >= reportsMinuteMs })
	if len(c.reportsSent) >= ReportsPerMinute {
		c.mu.Unlock()
		return errors.New("uplink: too many reports")
	}
	c.reportsSent = append(c.reportsSent, now)
	c.mu.Unlock()
	j := Obj{{"t", "report"}, {"rm", c.room}}
	if ch := c.space.ChannelOf.ID; ch != "" {
		j = append(j, Field{"ch", ch})
	}
	j = append(j, Field{"tg", tg}, Field{"r", string(o.Reason)})
	if nt := reasonOf(o.Note, NoteMost); nt != "" {
		j = append(j, Field{"nt", nt})
	}
	if ev != "" {
		j = append(j, Field{"ev", ev})
	}
	j = append(j, Field{"at", now})
	for _, k := range keys {
		p, err := SealReport(c.hub.Keys(), k, j)
		if err != nil {
			return err
		}
		if _, err := c.hub.SendTo(idOfKey(k), p); err != nil {
			return err
		}
	}
	return nil
}

// idOfKey answers the name of a public key (66 hex).
func idOfKey(k string) string {
	b, _ := hex.DecodeString(k)
	return IDOf(b)
}

// ReportEvidence answers what message id said, signed by its writer: its packet and latest edit, as a report carries
// it. "" where it is unsigned or not held.
func (c *SpaceChat) ReportEvidence(id string) string {
	c.mu.Lock()
	defer c.mu.Unlock()
	if m := c.heldOrShown(id); m != nil {
		return EvidenceOf(*m)
	}
	return ""
}

// Reports answers the reports that reached this install about this room, newest first: one for each reporter and
// target.
func (c *SpaceChat) Reports() []Report {
	c.mu.Lock()
	defer c.mu.Unlock()
	out := make([]Report, 0, len(c.reportsOrder))
	for _, k := range c.reportsOrder {
		out = append(out, c.reportsHeard[k])
	}
	slices.Reverse(out)
	sort.SliceStable(out, func(i, j int) bool { return out[i].At > out[j].At })
	return out
}

// takeReport keeps r, where none is kept from its reporter on its target. Holds c.mu.
func (c *SpaceChat) takeReport(r Report) []ChatEvent {
	key := reportDedupeKey(r)
	if _, ok := c.reportsHeard[key]; ok {
		return nil
	}
	c.reportsHeard[key] = r
	c.reportsOrder = append(c.reportsOrder, key)
	for len(c.reportsOrder) > reportsKeptMost {
		delete(c.reportsHeard, c.reportsOrder[0])
		c.reportsOrder = c.reportsOrder[1:]
	}
	return []ChatEvent{ReportEvent{r}}
}

// ReadReport answers the report in a packet the hub handed keys from from (a [PacketEvent]); false where it isn't one.
func ReadReport(keys *Keys, from string, payload []byte) (Report, bool) {
	return OpenReport(keys, from, payload)
}

// OnReport calls fn with every report hub hands over from now on, whichever room it is about: for a backend that takes
// the reports of many spaces. One for each reporter, room and target. Answers the function that stops it.
func OnReport(hub *Hub, fn func(Report)) (off func()) {
	var mu sync.Mutex
	seen := map[string]bool{}
	var order []string
	return hub.On(func(e HubEvent) {
		p, ok := e.(PacketEvent)
		if !ok {
			return
		}
		r, ok := OpenReport(hub.Keys(), p.From, p.Payload)
		if !ok {
			return
		}
		key := reportDedupeKey(r)
		mu.Lock()
		if seen[key] {
			mu.Unlock()
			return
		}
		seen[key] = true
		if order = append(order, key); len(order) > reportsKeptMost {
			delete(seen, order[0])
			order = order[1:]
		}
		mu.Unlock()
		fn(r)
	})
}

// --- what a member wrote -------------------------------------------------------------------------------------------

// MessagesByOptions say which of a member's messages [SpaceChat.MessagesBy] answers.
type MessagesByOptions struct {
	// Limit is how many at most; 0 for 50.
	Limit int
	// IncludeHeld takes in what is held for review too.
	IncludeHeld bool
	// AcrossChannels, in a group, takes in the group's room and its channels open here.
	AcrossChannels bool
}

// MessagesBy answers memberID's messages held here, newest first. Only what this device holds: the hub keeps a room's
// newest packets.
func (c *SpaceChat) MessagesBy(memberID string, o MessagesByOptions) []Message {
	limit := o.Limit
	if limit == 0 {
		limit = 50
	}
	chats := []*SpaceChat{c}
	if o.AcrossChannels {
		root := c.root()
		chats = append([]*SpaceChat{root}, root.channelChats()...)
	}
	var out []Message
	for _, x := range chats {
		x.mu.Lock()
		for _, m := range x.messages {
			if m.From == memberID {
				out = append(out, m.copy())
			}
		}
		if o.IncludeHeld {
			for _, m := range x.held {
				if m.From == memberID {
					out = append(out, m.copy())
				}
			}
		}
		x.mu.Unlock()
	}
	slices.SortFunc(out, func(a, b Message) int { return order(&b, &a) })
	return out[:max(0, min(limit, len(out)))]
}

// --- heard, handed on, and a new roster ----------------------------------------------------------------------------

// readModeration reads a signed "hide", "tmo", "ban" or "rkeys" by writer. Holds c.mu.
func (c *SpaceChat) readModeration(t string, m Obj, writer, packet string, out *heardOutcome) {
	at, okAt := timeIn(m, "at")
	if !okAt || at > nowMs()+aheadMost {
		return
	}
	switch t {
	case "hide":
		id, _ := m.Str("id")
		on, isBool := m.Get("on").(bool)
		if isMessageID(m.Get("id")) && isBool {
			out.events = append(out.events, c.takeHide(&hideSwitch{id: id, by: writer, on: on, at: at, packet: packet})...)
		}
	case "tmo":
		mb, _ := m.Str("mb")
		until, okU := timeIn(m, "u")
		ch, _ := m.Str("ch")
		if !isID(mb) || !okU || (m.Has("ch") && !IsChannelID(ch)) || (until != 0 && until <= at) {
			return
		}
		// Said in the group's room, for every channel: one heard in a channel is the group's.
		tmo := &Timeout{Member: mb, Channel: ch, Until: until, At: at, By: writer, Reason: reasonOf(m.Get("rs"), ReasonMost), packet: packet}
		c.mod.mu.Lock()
		took := c.mod.timeouts.take(tmo)
		c.mod.mu.Unlock()
		if took {
			out.events = append(out.events, c.lookHereTimedOut(tmo)...)
			root := c.root()
			out.replies = append(out.replies, func() { root.timeoutsChanged(tmo, c) })
		}
	case "ban":
		mb, _ := m.Str("mb")
		on, isBool := m.Get("on").(bool)
		if !isID(mb) || !isBool {
			return
		}
		c.mod.mu.Lock()
		took := c.mod.bans.take(&banSwitch{to: mb, on: on, at: at, by: writer, reason: reasonOf(m.Get("rs"), ReasonMost), packet: packet})
		c.mod.mu.Unlock()
		if took {
			out.replies = append(out.replies, c.root().bansChanged)
		}
	case "rkeys":
		if keys, ok := reportKeysOf(m.Get("ks")); ok {
			c.mod.mu.Lock()
			c.mod.reportKeys.take(&reportKeysList{keys: keys, at: at, by: writer, packet: packet})
			c.mod.mu.Unlock()
		}
	}
}

// moderationMarks answers what "marks" hands on with all: the hide switches on them, and in a group's room (or a space
// with no channels), the timeouts, bans and the list of where reports go that counts by roster. Holds c.mu.
func (c *SpaceChat) moderationMarks(all []*Message, roster *Roster) []any {
	var marks []any
	for _, x := range all {
		for _, s := range c.hides.of[x.ID] {
			marks = append(marks, s.packet)
		}
	}
	if c.group != nil {
		return marks
	}
	c.mod.mu.Lock()
	defer c.mod.mu.Unlock()
	for _, t := range c.mod.timeouts.all() {
		marks = append(marks, t.packet)
	}
	for _, b := range c.mod.bans.all() {
		marks = append(marks, b.packet)
	}
	if l := c.mod.reportKeys.current(roster); l != nil {
		marks = append(marks, l.packet)
	}
	return marks
}

// moderationRosterTaken looks again, by a roster just taken, at what is hidden and who is timed out (who the "ban"
// packets ban is looked at as it is taken: holdRoster). Holds c.mu.
func (c *SpaceChat) moderationRosterTaken() []ChatEvent {
	var out []ChatEvent
	for _, id := range slices.Clone(c.hides.order) {
		out = append(out, c.lookAgainHidden(id)...)
	}
	c.mod.mu.Lock()
	members := c.mod.timeouts.members()
	c.mod.mu.Unlock()
	for _, to := range members {
		out = append(out, c.lookAgainTimedOut(to)...)
	}
	return out
}

// --- a backend that runs a members-only space's list ---------------------------------------------------------------

// KeepBannedOffList takes everyone banned here off the member list, now and whenever the roster, the "ban" packets or
// the list change: for a backend that runs a members-only space's list (as the owner or one of the list's admins),
// where a host or a moderator who may ban but may not change the list bans. A refusal is passed over. Answers the
// function that stops it.
func (c *SpaceChat) KeepBannedOffList() (stop func()) {
	off := c.On(func(e ChatEvent) {
		switch e.(type) {
		case RosterEvent, BannedEvent, MembersEvent:
			// Not on the goroutine that tells: taking them off says more.
			go c.removeBanned()
		}
	})
	c.removeBanned()
	return off
}

// removeBanned takes everyone banned here off the member list, in one update.
func (c *SpaceChat) removeBanned() {
	members := c.Members()
	if members == nil {
		return
	}
	on := map[string]bool{}
	for _, m := range members {
		on[m.ID] = true
	}
	out := slices.DeleteFunc(c.Banned(), func(id string) bool { return !on[id] })
	if len(out) == 0 {
		return
	}
	// Not the list's owner or one of its admins: nothing to do here.
	_, _ = c.RemoveMembers(out)
}
