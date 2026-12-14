package uplink

// A members-only space's chat (members.go): sealing under epoch keys, reading the list, its pages and boxes, asking for
// what is missing, and the admin's side. As js/src/chat.ts.

import (
	"encoding/hex"
	"errors"
	"math"
	"slices"
	"sync"
	"time"
)

// memberKinds are what is said in a members-only room under the seed's key (epoch 0), about the list. Nothing else is
// read there, and none of these anywhere else.
var memberKinds = map[string]bool{"members": true, "mpage": true, "mkeys": true, "mkeys?": true, "members?": true}

const (
	stalledMost = 1000
	askAgain    = 10 * time.Second
)

type stalledFrame struct {
	from    string
	payload []byte
}

// chatMembers is what a chat holds of a members-only space. Its own lock: taken after c.mu, never before.
type chatMembers struct {
	// mu is shared by a group and its channels, which hold the same list and keys (st).
	mu    *sync.Mutex
	space Space
	st    *MembersState
	// channel is, in a channel of a members-only group, its id: its keys are made from the group's
	// ([ChannelEpochKey]), and nothing is read under epoch 0, where the group's list is said in the group's room.
	channel     string
	relayChecks bool
	stalled     []stalledFrame
	askedKeys   time.Time
	askedList   time.Time
	answered    map[string][]time.Time
}

func newChatMembers(space Space, room string, st *MembersState) *chatMembers {
	if st == nil {
		st = NewMembersState(space.Owner, room)
	}
	return &chatMembers{mu: &sync.Mutex{}, space: space, st: st, answered: map[string][]time.Time{}}
}

// channelMembers answers what channel space of a members-only group holds: the group's list and keys, under its lock.
func channelMembers(group *chatMembers, space Space) *chatMembers {
	return &chatMembers{mu: group.mu, space: space, st: group.st, channel: space.ChannelOf.ID, answered: map[string][]time.Time{}}
}

// key answers epoch e's key here: the list's, or in a channel, made from its group's for this channel; nil where it
// isn't held. Holds m.mu.
func (m *chatMembers) key(e int64) []byte {
	k, ok := m.st.Keys[e]
	if !ok {
		return nil
	}
	if m.channel != "" {
		return ChannelEpochKey(k.Key, m.channel)
	}
	return k.Key
}

// WithMembers opens a members-only space from what was kept of it ([SpaceChat.MembersState], or an [Invite]'s).
func WithMembers(s *MembersState) ChatOption { return func(o *chatOptions) { o.members = s } }

// seal answers clear sealed for the room: about the list under the seed's key, anything else under the newest epoch held.
func (m *chatMembers) seal(clear []byte, aboutMembers bool) ([]byte, error) {
	if aboutMembers {
		return SealFrame(0, m.space.Key(), clear, nil)
	}
	m.mu.Lock()
	e := m.st.NewestKey()
	k := m.key(e)
	behind := m.st.List != nil && e < m.st.List.Epoch
	m.mu.Unlock()
	if e == 0 {
		return nil, ErrNotAllowed("this install holds no key of this members-only space yet")
	}
	if behind {
		// A list naming a newer epoch has come, its key not yet: what is said now would be read by whoever it removed.
		return nil, ErrNotAllowed("this install holds no key of the space's newest epoch yet")
	}
	return SealFrame(e, k, clear, nil)
}

// open answers a frame's epoch and what it holds; where its epoch's key isn't here, keeps it and says so.
func (m *chatMembers) open(from string, payload []byte) (int64, []byte, bool) {
	e, ok := FrameEpoch(payload)
	if !ok {
		return -1, nil, false
	}
	if e == 0 {
		// In a channel, nothing: what is about the list is said in the group's room.
		if m.channel != "" {
			return 0, nil, false
		}
		return 0, OpenFrame(m.space.Key(), payload), false
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	k := m.key(e)
	if k == nil {
		m.stalled = append(m.stalled, stalledFrame{from, slices.Clone(payload)})
		if len(m.stalled) > stalledMost {
			m.stalled = m.stalled[1:]
		}
		return e, nil, true
	}
	return e, OpenFrame(k, payload), false
}

func (m *chatMembers) admits(id string) (bool, bool) {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.st.Admits(id)
}

func (m *chatMembers) mayRemove(me, id string) bool {
	m.mu.Lock()
	defer m.mu.Unlock()
	_, member := m.st.Members[id]
	return member && m.st.MayManage(me)
}

// RelayChecksMembers answers whether the hub said it lets only the list's members into this room.
func (c *SpaceChat) RelayChecksMembers() bool { return c.mo != nil && c.mo.relayChecks }

// MemberList answers the member list believed; nil in a space that isn't members-only, or before one has come.
func (c *SpaceChat) MemberList() *MemberList {
	if c.mo == nil {
		return nil
	}
	c.mo.mu.Lock()
	defer c.mo.mu.Unlock()
	return c.mo.st.List
}

// Members answers the members where the whole list is here; nil otherwise.
func (c *SpaceChat) Members() []Member {
	if c.mo == nil {
		return nil
	}
	c.mo.mu.Lock()
	defer c.mo.mu.Unlock()
	if c.mo.st.Members == nil {
		return nil
	}
	return c.mo.st.memberList()
}

// MembersState answers what this install holds of a members-only space, as JSON to keep between runs and pass back
// with [WithMembers] (read with [MembersStateFromJSON]). It holds the space's keys: keep it as safe as the install's own
// key. Nil in any other space.
func (c *SpaceChat) MembersState() Obj {
	if c.mo == nil {
		return nil
	}
	c.mo.mu.Lock()
	defer c.mo.mu.Unlock()
	return c.mo.st.JSON()
}

// AddMembers lets in those whose public keys (66 hex) these are, as one signed update, and sends each an invite.
func (c *SpaceChat) AddMembers(keys []string) (*MemberList, error) {
	return c.updateMembers(MembersChange{Add: keys})
}

// AddMember lets in the one whose public key this is, and sends them an invite.
func (c *SpaceChat) AddMember(key string) (*MemberList, error) { return c.AddMembers([]string{key}) }

// RemoveMembers puts these (ids) out, as one signed update, and starts a new epoch whose key only those left are given.
func (c *SpaceChat) RemoveMembers(ids []string) (*MemberList, error) {
	return c.updateMembers(MembersChange{Remove: ids})
}

// RemoveMember puts id out of a members-only space for good: they read nothing said from now on.
func (c *SpaceChat) RemoveMember(id string) (*MemberList, error) {
	return c.RemoveMembers([]string{id})
}

// SetHistoryPolicy sets which old epochs whoever joins from now on is given.
func (c *SpaceChat) SetHistoryPolicy(p HistoryPolicy) (*MemberList, error) {
	p, err := ParseHistoryPolicy(p)
	if err != nil {
		return nil, err
	}
	return c.updateMembers(MembersChange{Policy: &p})
}

// RotateKeys starts a new epoch, its key given to every member.
func (c *SpaceChat) RotateKeys() (*MemberList, error) {
	return c.updateMembers(MembersChange{Rotate: true})
}

// Tick starts a new epoch where the policy is lastDays and the current one began every (a day) or more ago. Answers
// whether it did.
func (c *SpaceChat) Tick(now uint64, every uint64) (bool, error) {
	l := c.MemberList()
	if l == nil || l.Policy.Kind != "lastDays" || now-l.EpochAt < every {
		return false, nil
	}
	_, err := c.RotateKeys()
	return err == nil, err
}

func (c *SpaceChat) updateMembers(ch MembersChange) (*MemberList, error) {
	if c.mo == nil {
		return nil, errors.New("uplink: not a members-only space")
	}
	// A channel's list is its group's.
	if c.group != nil {
		return c.group.updateMembers(ch)
	}
	c.mu.Lock()
	r := c.roster
	if r.IsOwner(c.me) && r.Room != "" {
		// The owner names the list's admins: the roster's.
		ch.Admins = map[string]string{}
		for id, g := range r.AdminGrants {
			if r.CanManage(id) {
				ch.Admins[id] = g
			}
		}
	}
	c.mu.Unlock()
	c.mo.mu.Lock()
	u, err := PlanUpdate(c.mo.st, c.hub.Keys(), ch, nowMs())
	if err == nil {
		c.mo.st.Apply(u)
	}
	c.mo.mu.Unlock()
	if err != nil {
		return nil, err
	}
	if err := c.sayList(u.List, u.Pages, ""); err != nil {
		return u.List, err
	}
	if err := c.sayBoxes(u.Issuer, u.Boxes, ""); err != nil {
		return u.List, err
	}
	for _, m := range u.Added {
		c.invite(m, u)
	}
	if u.NewKey != nil {
		c.followPushKey()
		c.keysTaken()
	}
	c.events.emit(MembersEvent{u.List})
	return u.List, nil
}

// sayList says the list (kept) and its pages, and gives both to a hub that checks.
func (c *SpaceChat) sayList(l *MemberList, pages []Obj, to string) error {
	j := Obj{{"t", "members"}}
	if to != "" {
		j = append(j, Field{"to", to})
	}
	if err := c.say(append(j, Field{"l", l.JSON()}), to == "", to); err != nil {
		return err
	}
	for _, p := range pages {
		j := Obj{{"t", "mpage"}}
		if to != "" {
			j = append(j, Field{"to", to})
		}
		if err := c.say(append(j, p...), false, to); err != nil {
			return err
		}
	}
	if to == "" && c.mo.relayChecks {
		_ = c.hub.SendJSON(Obj{{"members", c.room}, {"l", l.JSON()}})
		for _, p := range pages {
			_ = c.hub.SendJSON(Obj{{"members", c.room}, {"p", p}})
		}
	}
	return nil
}

// sayBoxes says boxes a lot at a time: kept where there are few.
func (c *SpaceChat) sayBoxes(issuer string, boxes []Box, to string) error {
	lots := (len(boxes) + BoxesAtOnce - 1) / BoxesAtOnce
	for i := 0; i < lots; i++ {
		var x []any
		for _, b := range boxes[i*BoxesAtOnce : min((i+1)*BoxesAtOnce, len(boxes))] {
			x = append(x, []any{b.ID, b.Epoch, b.Box})
		}
		j := Obj{{"t", "mkeys"}}
		if to != "" {
			j = append(j, Field{"to", to})
		}
		if err := c.say(append(j, Field{"k", issuer}, Field{"x", x}), to == "" && lots <= 2, to); err != nil {
			return err
		}
	}
	return nil
}

// invite sends m an invite: the space, the list, their newest boxes.
func (c *SpaceChat) invite(m Member, u *MembersUpdate) {
	var mine []Box
	for _, b := range u.Boxes {
		if b.ID == m.ID {
			mine = append(mine, b)
		}
	}
	slices.SortFunc(mine, func(a, b Box) int { return int(b.Epoch - a.Epoch) })
	x := []any{}
	for _, b := range mine[:min(len(mine), InviteBoxesMost)] {
		x = append(x, []any{b.Epoch, b.Box})
	}
	j := Obj{{"t", "invite"}, {"sp", c.space.InviteJSON()}, {"l", u.List.JSON()}, {"x", x}}
	if p, err := SealInvite(c.hub.Keys(), m.Key, j); err == nil {
		_, _ = c.hub.SendTo(m.ID, p)
	}
}

// Invite is an invite to a members-only space ([ReadInvite]): open it with OpenChat(…, WithMembers(i.Members)).
type Invite struct {
	Space   Space
	From    string
	FromKey string
	Members *MembersState
}

// ReadInvite answers the invite in a packet the hub handed keys from from; false where it isn't one or doesn't check
// out: its list signed for its space, by whoever sealed it, who may sign the list.
func ReadInvite(keys *Keys, from string, payload []byte) (*Invite, bool) {
	o, by, ok := OpenInvite(keys, from, payload)
	if !ok || o.Get("t") != "invite" {
		return nil, false
	}
	space, ok := SpaceFromInviteJSON(o.Get("sp"))
	l := MemberListFromJSON(o.Get("l"))
	if !ok || !space.MembersOnly || l == nil {
		return nil, false
	}
	st := NewMembersState(space.Owner, space.ChatRoom())
	if !st.TakeList(l) || !l.MayManage(from, space.Owner) {
		return nil, false
	}
	list, _ := o.Get("x").([]any)
	for _, x := range list {
		a, ok := x.([]any)
		if !ok || len(a) != 2 {
			continue
		}
		e, ok1 := asInt(a[0])
		b, ok2 := a[1].(string)
		if !ok1 || !ok2 || e < 1 || e > VersionMost {
			continue
		}
		if k, ok := OpenBox(keys, by, space.ChatRoom(), e, b); ok {
			st.Keys[e] = k
		}
	}
	return &Invite{space, from, by, st}, true
}

// OnInvite calls fn with every invite hub hands over from now on. Answers the function that stops it.
func OnInvite(hub *Hub, fn func(*Invite)) (off func()) {
	return hub.On(func(e HubEvent) {
		if p, ok := e.(PacketEvent); ok {
			if i, ok := ReadInvite(hub.Keys(), p.From, p.Payload); ok {
				fn(i)
			}
		}
	})
}

// askMembers asks for what is missing: the whole list, and keys of epochs not held.
func (c *SpaceChat) askMembers() {
	if c.group != nil {
		return
	}
	c.mo.mu.Lock()
	noMembers := c.mo.st.Members == nil
	noKeys := c.mo.st.List == nil || c.mo.st.NewestKey() < c.mo.st.List.Epoch
	c.mo.mu.Unlock()
	if noMembers {
		c.askList()
	}
	if noKeys {
		c.askKeys(false)
	}
}

func (c *SpaceChat) askKeys(now bool) {
	// A channel's keys are its group's: asked for there.
	if c.group != nil {
		c.group.askKeys(now)
		return
	}
	c.mo.mu.Lock()
	if !now && time.Since(c.mo.askedKeys) < askAgain {
		c.mo.mu.Unlock()
		return
	}
	c.mo.askedKeys = time.Now()
	have := []any{}
	es := make([]int64, 0, len(c.mo.st.Keys))
	for e := range c.mo.st.Keys {
		es = append(es, e)
	}
	slices.Sort(es)
	for _, e := range es {
		have = append(have, e)
	}
	c.mo.mu.Unlock()
	_ = c.say(Obj{{"t", "mkeys?"}, {"h", have}}, false, "")
}

func (c *SpaceChat) askList() {
	c.mo.mu.Lock()
	if time.Since(c.mo.askedList) < askAgain {
		c.mo.mu.Unlock()
		return
	}
	c.mo.askedList = time.Now()
	c.mo.mu.Unlock()
	_ = c.say(Obj{{"t", "members?"}}, false, "")
}

func (c *SpaceChat) removedFromList() {
	c.mu.Lock()
	banned := c.roster.IsBanned(c.me)
	c.mu.Unlock()
	// Put out: no more pushes of the space to this device.
	if c.hub != nil && c.hub.Info().Push {
		_ = c.hub.SendJSON(UnregFrame(c.PushKeys().Scope))
	}
	// Out of the group, out of every channel of it.
	for _, ch := range c.channelChats() {
		ch.removedFromList()
	}
	c.events.emit(RemovedEvent{banned})
	_ = c.Close()
}

// outOfList answers whether the list held says this install is out. Holds c.mo.mu.
func (c *SpaceChat) outOfList() bool {
	st := c.mo.st
	if st.List == nil {
		return false
	}
	admitted, known := st.Admits(c.me)
	if admitted {
		return false
	}
	return slices.Contains(st.List.Out, c.me) || known
}

// mayAnswerMembers is mayAnswer for asking for keys or the list. Holds c.mo.mu.
func (c *SpaceChat) mayAnswerMembers(asker string) bool {
	now := time.Now()
	times := slices.DeleteFunc(c.mo.answered[asker], func(t time.Time) bool { return now.Sub(t) >= answersIn })
	if _, ok := c.mo.answered[asker]; !ok && len(c.mo.answered) >= PresentMost {
		return false
	}
	may := len(times) < answersMost
	if may {
		times = append(times, now)
	}
	c.mo.answered[asker] = times
	return may
}

// readMembers reads what is said about the list (under the seed's key).
func (c *SpaceChat) readMembers(m Obj, from string) {
	var after []func()
	removed, tookFirst, took := false, false, false
	c.mo.mu.Lock()
	st := c.mo.st
	t, _ := m.Str("t")
	switch t {
	case "members":
		l := MemberListFromJSON(m.Get("l"))
		if l == nil || !st.TakeList(l) {
			break
		}
		after = append(after, func() { c.events.emit(MembersEvent{l}) })
		if c.outOfList() {
			removed = true
		} else {
			after = append(after, c.askMembers)
		}
	case "mpage":
		if st.TakePage(m) && c.outOfList() {
			removed = true
		}
	case "mkeys":
		issuer, _ := m.Str("k")
		x, ok := m.Get("x").([]any)
		if !isPublicKey(issuer) || !ok {
			break
		}
		ib, _ := hex.DecodeString(issuer)
		if !st.MayManage(IDOf(ib)) {
			break
		}
		tookFirst = st.NewestKey() == 0
		for _, e := range x[:min(len(x), BoxesAtOnce)] {
			a, ok := e.([]any)
			if !ok || len(a) != 3 || a[0] != c.me {
				continue
			}
			ep, ok1 := asInt(a[1])
			b, ok2 := a[2].(string)
			if _, had := st.Keys[ep]; !ok1 || !ok2 || had || ep < 1 || ep > VersionMost {
				continue
			}
			if k, ok := OpenBox(c.hub.Keys(), issuer, c.room, ep, b); ok {
				st.Keys[ep] = k
				took = true
			}
		}
	case "mkeys?":
		who, ok := st.Members[from]
		if from == ownerIDOf(st.Owner) {
			who, ok = Member{Key: st.Owner, ID: from, JoinEpoch: 1}, true
		}
		if !ok || !st.MayManage(c.me) || !c.mayAnswerMembers(from) {
			break
		}
		have := map[int64]bool{}
		list, _ := m.Get("h").([]any)
		for _, x := range list {
			if e, ok := asInt(x); ok {
				have[e] = true
			}
		}
		boxes := BoxesOwed(st, c.hub.Keys(), who, have)
		issuer := c.hub.Keys().PublicHex()
		after = append(after, func() { _ = c.sayBoxes(issuer, boxes, from) })
	case "members?":
		admitted, _ := st.Admits(from)
		if st.List != nil && st.Members != nil && st.MayManage(c.me) && admitted && c.mayAnswerMembers(from) {
			l, pages := st.List, st.List.Pages(st.memberList())
			after = append(after, func() { _ = c.sayList(l, pages, from) })
		}
	}
	var lot []stalledFrame
	if took {
		lot, c.mo.stalled = c.mo.stalled, nil
	}
	c.mo.mu.Unlock()
	if removed {
		c.removedFromList()
		return
	}
	for _, f := range after {
		f()
	}
	if took {
		c.followPushKey()
		c.keysTaken()
		for _, p := range lot {
			c.heard(p.from, p.payload)
		}
		if tookFirst {
			c.greet("", true)
			c.askSync()
		}
	}
}

// historyFrom answers from when asker is handed what was said: in a members-only space, the start of the first epoch
// the history policy owes them of those held here; never (+Inf) where they aren't a member. 0 in any other space.
// Holds c.mu.
func (c *SpaceChat) historyFrom(asker string) float64 {
	if c.mo == nil {
		return 0
	}
	c.mo.mu.Lock()
	defer c.mo.mu.Unlock()
	st := c.mo.st
	isOwner := c.roster.IsOwner(asker)
	who, ok := st.Members[asker]
	if isOwner {
		who, ok = Member{JoinEpoch: 1}, true
	}
	if !ok || st.List == nil {
		return math.Inf(1)
	}
	owed := OwedEpochs(st.List.Policy, who.JoinEpoch, who.JoinedAt, st.Epochs(), isOwner || st.List.MayManage(asker, st.Owner))
	if len(owed) == 0 {
		return math.Inf(1)
	}
	return float64(st.Keys[owed[0]].At)
}
