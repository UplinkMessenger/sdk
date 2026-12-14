package uplink

// Members-only spaces: ../vectors/members.json, and a removed member who opens nothing said after, and the history
// policies, on a relay kept in this process (no relay of your own needed). As js/test/members.test.ts.

import (
	"context"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"reflect"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/coder/websocket"
)

func membersVectors(t *testing.T) Obj {
	t.Helper()
	b, err := os.ReadFile("../vectors/members.json")
	if err != nil {
		t.Fatal(err)
	}
	v, err := ParseJSON(b)
	if err != nil {
		t.Fatal(err)
	}
	return v.(Obj)
}

func str(o any, key string) string {
	s, _ := o.(Obj).Str(key)
	return s
}

func num(o any, key string) int64 {
	n, _ := o.(Obj).Int(key)
	return n
}

func TestMembersVectors(t *testing.T) {
	v := membersVectors(t)
	keys := v.Get("keys")
	owner, _ := KeysFromHex(str(keys, "owner"))
	member, _ := KeysFromHex(str(keys, "member"))
	sp := v.Get("space")
	room := str(sp, "chat_room")
	if owner.PublicHex() != str(sp, "owner") || MembersBase(str(sp, "seed")) != str(sp, "base") || MembersRoom(str(sp, "base"), str(sp, "owner")) != room {
		t.Fatal("the room")
	}
	s := Space{Seed: str(sp, "seed"), Name: "x", Owner: str(sp, "owner"), MembersOnly: true}
	if s.ChatRoom() != room || s.Link() != "" {
		t.Error("a members-only space's room, and no link")
	}
	s.MembersOnly = false
	if s.ChatRoom() != str(sp, "open_chat_room") {
		t.Error("an open space's room is as it was")
	}
	ms := v.Get("members")
	var members []Member
	for _, e := range ms.(Obj).Get("entries").([]any) {
		m, ok := MemberOf(e)
		if !ok {
			t.Fatal("an entry")
		}
		members = append(members, m)
	}
	if string(JSON(entries(members))) != str(ms, "json") || MembersDigest(members) != str(ms, "digest") {
		t.Error("the digest")
	}
	lv := v.Get("list")
	j, _ := ParseJSON([]byte(str(lv, "json")))
	l := MemberListFromJSON(j)
	if l == nil || string(l.SignedBytes()) != str(lv, "signed") || string(JSON(l.JSON())) != str(lv, "json") ||
		hex.EncodeToString(owner.Sign([]byte(str(lv, "signed")))) != str(lv, "sig") {
		t.Fatalf("the list: %+v", l)
	}
	b := v.Get("box")
	k := EpochKey{unhex(t, str(b, "key")), uint64(num(b, "at"))}
	bk, _ := BoxKey(owner, member.Public(), room, num(b, "epoch"))
	box, _ := SealBox(owner, member.PublicHex(), room, num(b, "epoch"), k, unhex(t, str(b, "nonce")))
	if hex.EncodeToString(bk) != str(b, "box_key") || box != str(b, "box") {
		t.Error("the box")
	}
	if got, ok := OpenBox(member, owner.PublicHex(), room, num(b, "epoch"), box); !ok || hex.EncodeToString(got.Key) != str(b, "key") || got.At != k.At {
		t.Error("opening the box")
	}
	if _, ok := OpenBox(member, owner.PublicHex(), room, num(b, "epoch")+1, box); ok {
		t.Error("a box opens for another epoch")
	}
	f := v.Get("frame")
	fr, _ := SealFrame(num(f, "epoch"), unhex(t, str(f, "key")), []byte(str(f, "clear")), unhex(t, str(f, "nonce")))
	if hex.EncodeToString(fr) != str(f, "frame") || string(OpenFrame(unhex(t, str(f, "key")), fr)) != str(f, "clear") {
		t.Error("the frame")
	}
	ik, _ := inviteKey(owner, member.Public())
	if hex.EncodeToString(ik) != v.Get("invite_key") {
		t.Error("the invite key")
	}
	for _, c := range v.Get("owed").([]any) {
		p := c.(Obj).Get("policy").(Obj)
		kind, _ := p.Str("kind")
		days, _ := p.Int("days")
		var epochs []EpochStart
		for _, e := range c.(Obj).Get("epochs").([]any) {
			at, _ := e.(Obj).Count("at")
			epochs = append(epochs, EpochStart{num(e, "e"), at})
		}
		mem := c.(Obj).Get("member")
		at, _ := mem.(Obj).Count("joinedAt")
		got := OwedEpochs(HistoryPolicy{kind, days}, num(mem, "joinEpoch"), at, epochs, c.(Obj).Get("manager") == true)
		var want []int64
		for _, e := range c.(Obj).Get("owed").([]any) {
			n, _ := asInt(e)
			want = append(want, n)
		}
		if !slices.Equal(got, want) {
			t.Errorf("%s %d: %v, not %v", kind, days, got, want)
		}
	}
	for _, c := range v.Get("order").([]any) {
		lj, _ := ParseJSON([]byte(str(c, "list")))
		l := MemberListFromJSON(lj)
		var held *MemberList
		if h, ok := c.(Obj).Str("held"); ok {
			hj, _ := ParseJSON([]byte(h))
			held = MemberListFromJSON(hj)
		}
		if got := l != nil && l.Replaces(held, str(sp, "owner"), room); got != (c.(Obj).Get("takes") == true) {
			t.Errorf("%s: %v", str(c, "why"), got)
		}
	}
	for _, c := range v.Get("reads").([]any) {
		lj, err := ParseJSON([]byte(str(c, "json")))
		if got := err == nil && MemberListFromJSON(lj) != nil; got != (c.(Obj).Get("read") == true) {
			t.Errorf("%s: %v", str(c, "why"), got)
		}
	}
}

// --- a relay in this process ---

type testRelay struct {
	mu     sync.Mutex
	url    string
	conns  map[*relayConn]bool
	rooms  map[string]map[*relayConn]bool
	kept   map[string][][]byte
	held   map[string][][]byte
	frames []relayFrame
	// Push registrations by scope, and every hint handed in.
	regs  map[string]map[string]bool
	hints []relayHint
}

type relayHint struct {
	scope, h string
	to       []string
}

type relayFrame struct {
	room, from string
	payload    []byte
}

type relayConn struct {
	id  string
	c   *websocket.Conn
	out chan []byte
}

func newTestRelay(t *testing.T) *testRelay {
	r := &testRelay{conns: map[*relayConn]bool{}, rooms: map[string]map[*relayConn]bool{}, kept: map[string][][]byte{}, held: map[string][][]byte{}, regs: map[string]map[string]bool{}}
	s := httptest.NewServer(http.HandlerFunc(r.serve))
	t.Cleanup(s.Close)
	r.url = "ws" + strings.TrimPrefix(s.URL, "http")
	return r
}

func (r *testRelay) serve(w http.ResponseWriter, req *http.Request) {
	c, err := websocket.Accept(w, req, nil)
	if err != nil {
		return
	}
	c.SetReadLimit(1 << 22)
	ctx := req.Context()
	defer c.CloseNow()
	_ = c.Write(ctx, websocket.MessageText, []byte(`{"hello":"`+strings.Repeat("ab", 16)+`","v2":true,"one":true,"push":true}`))
	_, b, err := c.Read(ctx)
	if err != nil {
		return
	}
	var in struct{ ID string }
	_ = json.Unmarshal(b, &in)
	conn := &relayConn{id: in.ID, c: c, out: make(chan []byte, 4096)}
	go func() {
		for f := range conn.out {
			typ := websocket.MessageBinary
			if f[0] == '{' {
				typ = websocket.MessageText
			}
			if c.Write(ctx, typ, f) != nil {
				return
			}
		}
	}()
	conn.out <- []byte(`{"ok":true}`)
	r.mu.Lock()
	r.conns[conn] = true
	for _, p := range r.held[conn.id] {
		conn.out <- p
	}
	delete(r.held, conn.id)
	r.mu.Unlock()
	defer func() {
		r.mu.Lock()
		delete(r.conns, conn)
		for _, m := range r.rooms {
			delete(m, conn)
		}
		r.mu.Unlock()
	}()
	for {
		typ, b, err := c.Read(ctx)
		if err != nil {
			return
		}
		r.mu.Lock()
		if typ == websocket.MessageText {
			v, _ := ParseJSON(b)
			o, _ := v.(Obj)
			if about, ok := o.Str("push"); ok {
				scope, _ := o.Str("s")
				switch about {
				case "reg":
					if r.regs[scope] == nil {
						r.regs[scope] = map[string]bool{}
					}
					r.regs[scope][conn.id] = true
				case "unreg":
					delete(r.regs[scope], conn.id)
				case "hint":
					h, _ := o.Str("h")
					var to []string
					for id := range r.regs[scope] {
						if id != conn.id {
							to = append(to, id)
						}
					}
					r.hints = append(r.hints, relayHint{scope, h, to})
				}
				conn.out <- JSON(Obj{{"push", "ok"}, {"about", about}, {"s", o.Get("s")}})
			} else if room, ok := o.Str("join"); ok {
				if r.rooms[room] == nil {
					r.rooms[room] = map[*relayConn]bool{}
				}
				r.rooms[room][conn] = true
				conn.out <- JSON(Obj{{"room", room}, {"ok", true}, {"members", []any{}}})
				for _, k := range r.kept[room] {
					conn.out <- k
				}
			} else if room, ok := o.Str("leave"); ok {
				delete(r.rooms[room], conn)
			}
			r.mu.Unlock()
			continue
		}
		switch b[0] {
		case KindToRoom, KindToRoomKept, KindToRoomOne:
			room := hex.EncodeToString(b[1:17])
			to, payload := "", b[17:]
			if b[0] == KindToRoomOne {
				to, payload = hex.EncodeToString(b[17:33]), b[33:]
			}
			if !r.rooms[room][conn] {
				break
			}
			from, _ := hex.DecodeString(conn.id)
			f := slices.Concat([]byte{KindToRoom}, b[1:17], from, payload)
			r.frames = append(r.frames, relayFrame{room, conn.id, slices.Clone(payload)})
			if b[0] == KindToRoomKept {
				r.kept[room] = append(r.kept[room], f)
			}
			for o := range r.rooms[room] {
				if o != conn && (to == "" || o.id == to) {
					o.out <- f
				}
			}
		case KindToPeer:
			to := hex.EncodeToString(b[5:21])
			from, _ := hex.DecodeString(conn.id)
			f := slices.Concat([]byte{KindToPeer}, from, b[21:])
			there := false
			for o := range r.conns {
				if o.id == to {
					o.out <- f
					there = true
				}
			}
			if !there {
				r.held[to] = append(r.held[to], f)
			}
		}
		r.mu.Unlock()
	}
}

func (r *testRelay) framesFrom(i int) []relayFrame {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.frames[i:])
}

func (r *testRelay) hintsFrom(n int) []relayHint {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.hints[n:])
}

func (r *testRelay) count() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.frames)
}

type tester struct {
	keys    *Keys
	hub     *Hub
	mu      sync.Mutex
	invites []*Invite
	chat    *SpaceChat
	events  []ChatEvent
}

func newTester(t *testing.T, r *testRelay, keys *Keys) *tester {
	t.Helper()
	if keys == nil {
		keys, _ = GenerateKeys()
	}
	p := &tester{keys: keys}
	h, err := ConnectWith(context.Background(), r.url, keys, "t", ConnectOptions{AllowInsecure: true})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = h.Close() })
	p.hub = h
	OnInvite(h, func(i *Invite) { p.mu.Lock(); p.invites = append(p.invites, i); p.mu.Unlock() })
	return p
}

func (p *tester) open(t *testing.T, space Space, st *MembersState) {
	t.Helper()
	c, err := OpenChat(context.Background(), p.hub, space, "x", WithMembers(st))
	if err != nil {
		t.Fatal(err)
	}
	c.On(func(e ChatEvent) { p.mu.Lock(); p.events = append(p.events, e); p.mu.Unlock() })
	p.chat = c
}

func (p *tester) openInvite(t *testing.T) {
	t.Helper()
	eventuallyIn(t, func() bool { p.mu.Lock(); defer p.mu.Unlock(); return len(p.invites) > 0 })
	p.mu.Lock()
	i := p.invites[len(p.invites)-1]
	p.mu.Unlock()
	p.open(t, i.Space, i.Members)
}

func (p *tester) texts() []string {
	var out []string
	for _, m := range p.chat.Messages() {
		out = append(out, m.Text)
	}
	return out
}

func (p *tester) removed() bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	return slices.ContainsFunc(p.events, func(e ChatEvent) bool { _, ok := e.(RemovedEvent); return ok })
}

func eventuallyIn(t *testing.T, ok func() bool) {
	t.Helper()
	for i := 0; i < 200; i++ {
		if ok() {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("not in time")
}

func settleGo() { time.Sleep(150 * time.Millisecond) }

func mustList(t *testing.T) func(*MemberList, error) *MemberList {
	return func(l *MemberList, err error) *MemberList {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		return l
	}
}

// pushKeysTold answers the push keys p's chat told of ([PushKeysEvent]), oldest first.
func (p *tester) pushKeysTold() []PushKeys {
	p.mu.Lock()
	defer p.mu.Unlock()
	var out []PushKeys
	for _, e := range p.events {
		if k, ok := e.(PushKeysEvent); ok {
			out = append(out, k.Keys)
		}
	}
	return out
}

func TestKeptPushKeysFollowTheMembersKey(t *testing.T) {
	r := newTestRelay(t)
	ownerKeys, _ := GenerateKeys()
	space := CreateMembersOnlySpace("Paid", ownerKeys)
	owner := newTester(t, r, ownerKeys)
	owner.open(t, space, nil)
	alice, bob := newTester(t, r, nil), newTester(t, r, nil)
	must := mustList(t)
	must(owner.chat.AddMembers([]string{alice.keys.PublicHex(), bob.keys.PublicHex()}))
	alice.openInvite(t)
	settleGo()
	// What Alice's app keeps, with no registration: the keys, not the space's key.
	before := string(JSON(alice.chat.PushKeys().JSON()))
	if strings.Contains(before, hex.EncodeToString(space.Key())) {
		t.Fatal("the space's key is kept")
	}
	if len(alice.pushKeysTold()) != 0 {
		t.Fatal("told of at open")
	}

	must(owner.chat.RemoveMember(bob.keys.ID()))
	eventuallyIn(t, func() bool { return len(alice.pushKeysTold()) > 0 && len(owner.pushKeysTold()) == 2 })
	told := alice.pushKeysTold()
	if len(told) != 1 || !reflect.DeepEqual(told[0], alice.chat.PushKeys()) {
		t.Fatalf("told of %+v", told)
	}
	read := func(s string) PushKeys {
		j, err := ParseJSON([]byte(s))
		if err != nil {
			t.Fatal(err)
		}
		k, ok := PushKeysFromJSON(j)
		if !ok {
			t.Fatalf("can't read %s", s)
		}
		return k
	}
	old := read(before)
	if told[0].Scope == old.Scope {
		t.Fatal("the push scope didn't move")
	}
	// The owner made the first key with the first members, then the next: told of each.
	if o := owner.pushKeysTold(); !reflect.DeepEqual(o[1], told[0]) {
		t.Fatalf("the owner was told of %+v", o)
	}

	// Kept as text, read back in a background handler, they open a hint said after the turn; those kept before don't.
	after := read(string(JSON(told[0].JSON())))
	hintsFrom := len(r.hintsFrom(0))
	if _, err := owner.chat.Send("after"); err != nil {
		t.Fatal(err)
	}
	eventuallyIn(t, func() bool { return len(r.hintsFrom(hintsFrom)) > 0 })
	h := r.hintsFrom(hintsFrom)[0]
	if h.scope != after.Scope {
		t.Fatalf("hinted in %s", h.scope)
	}
	if hint, ok := OpenHintBase64(after, h.h); !ok || hint.From != owner.keys.ID() {
		t.Fatal("the kept keys don't open the hint")
	}
	if _, ok := OpenHintBase64(old, h.h); ok {
		t.Fatal("keys kept before open the hint")
	}
}

func TestARemovedMemberOpensNothingSaidAfter(t *testing.T) {
	r := newTestRelay(t)
	ownerKeys, _ := GenerateKeys()
	space := CreateMembersOnlySpace("Paid", ownerKeys)
	owner := newTester(t, r, ownerKeys)
	owner.open(t, space, nil)
	alice, bob := newTester(t, r, nil), newTester(t, r, nil)
	must := mustList(t)
	l := must(owner.chat.AddMembers([]string{alice.keys.PublicHex(), bob.keys.PublicHex()}))
	if l.Version != 1 || l.Count != 2 {
		t.Fatalf("%+v", l)
	}
	alice.openInvite(t)
	bob.openInvite(t)
	reg := PushRegistration{Platform: "fcm", Token: "device", Wants: []PushKind{LeaderPost, ReplyToMe}}
	for _, p := range []*tester{alice, bob} {
		if err := p.chat.RegisterPush(context.Background(), reg); err != nil {
			t.Fatal(err)
		}
	}
	before, err := owner.chat.Send("before")
	if err != nil {
		t.Fatal(err)
	}
	eventuallyIn(t, func() bool { return slices.Contains(bob.texts(), "before") && slices.Contains(alice.texts(), "before") })
	if h := r.hintsFrom(0); len(h) == 0 || !slices.Contains(h[len(h)-1].to, bob.keys.ID()) {
		t.Fatal("no hint wakes Bob while he is a member")
	}
	bobPush := bob.chat.PushKeys()
	bobState := MembersStateFromJSON(bob.chat.MembersState(), space.Owner, space.ChatRoom())
	// What is on its way from before is let land first: Bob was a member when it was said.
	settleGo()
	from := r.count()
	l = must(owner.chat.RemoveMember(bob.keys.ID()))
	if l.Epoch != 2 || !slices.Equal(l.Out, []string{bob.keys.ID()}) {
		t.Fatalf("%+v", l)
	}
	eventuallyIn(t, bob.removed)
	// Alice sends only once she holds the new epoch's key: until then her install rightly refuses to send.
	eventuallyIn(t, func() bool {
		return MembersStateFromJSON(alice.chat.MembersState(), space.Owner, space.ChatRoom()).NewestKey() == 2
	})
	hintsFrom := len(r.hintsFrom(0))
	afterPost, err := owner.chat.Send("after")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := alice.chat.Send("after too"); err != nil {
		t.Fatal(err)
	}
	eventuallyIn(t, func() bool { return slices.Contains(alice.texts(), "after") })
	// Threads at every depth, and reactions, go under the epoch too.
	comment, err := alice.chat.SendWith("a comment", SendOptions{Thread: before.ID})
	if err != nil {
		t.Fatal(err)
	}
	eventuallyIn(t, func() bool { return slices.Contains(owner.texts(), "a comment") })
	reply, err := owner.chat.SendWith("a reply", SendOptions{Thread: comment.ID})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := owner.chat.SendWith("a reply to the reply", SendOptions{Thread: reply.ID}); err != nil {
		t.Fatal(err)
	}
	if err := owner.chat.React(afterPost.ID, "👍"); err != nil {
		t.Fatal(err)
	}
	eventuallyIn(t, func() bool {
		return slices.Contains(alice.texts(), "a reply to the reply") && len(alice.chat.Reactions(afterPost.ID)) == 1
	})
	if tree, ok := alice.chat.Tree(before.ID); !ok || tree.Children[0].Children[0].Children[0].Message.Text != "a reply to the reply" {
		t.Fatalf("the thread, three deep: %+v", tree)
	}
	settleGo()
	// Pushes: Alice followed the key to its new scope; Bob is left where nobody hints, and opens none of them.
	alicePush := alice.chat.PushKeys()
	if alicePush.Scope == bobPush.Scope {
		t.Fatal("the push scope didn't move")
	}
	hints := r.hintsFrom(hintsFrom)
	woke := false
	for _, h := range hints {
		if slices.Contains(h.to, bob.keys.ID()) {
			t.Fatal("a hint wakes Bob")
		}
		if _, ok := OpenHintBase64(bobPush, h.h); ok {
			t.Fatal("a hint Bob opens")
		}
		if _, ok := OpenHintBase64(alicePush, h.h); !ok {
			t.Fatal("a hint Alice can't open")
		}
		woke = woke || slices.Contains(h.to, alice.keys.ID())
	}
	if !woke {
		t.Fatal("no hint wakes Alice")
	}
	tried := [][]byte{space.Key()}
	for _, k := range bobState.Keys {
		tried = append(tried, k.Key)
	}
	after := r.framesFrom(from)
	if len(after) == 0 {
		t.Fatal("nothing said")
	}
	for _, f := range after {
		e, _ := FrameEpoch(f.payload)
		if e > 0 {
			for _, k := range tried {
				if OpenFrame(k, f.payload) != nil {
					t.Fatalf("epoch %d opens for Bob", e)
				}
			}
			continue
		}
		v, _ := ParseJSON(OpenFrame(space.Key(), f.payload))
		o := v.(Obj)
		kind, _ := o.Str("t")
		if !memberKinds[kind] {
			t.Fatalf("%s under the seed's key", kind)
		}
		if kind == "mkeys" {
			issuer, _ := o.Str("k")
			for _, x := range o.Get("x").([]any) {
				a := x.([]any)
				e, _ := asInt(a[1])
				if _, ok := OpenBox(bob.keys, issuer, space.ChatRoom(), e, a[2].(string)); ok {
					t.Fatal("a box Bob opens")
				}
			}
		}
	}
	if slices.Contains(bob.texts(), "after") {
		t.Error("Bob heard what was said after")
	}
}

func historyCase(t *testing.T, policy string) (*tester, *tester) {
	r := newTestRelay(t)
	ownerKeys, _ := GenerateKeys()
	space := CreateMembersOnlySpace("History", ownerKeys)
	owner := newTester(t, r, ownerKeys)
	owner.open(t, space, nil)
	must := mustList(t)
	must(owner.chat.SetHistoryPolicy(HistoryPolicy{Kind: policy}))
	alice := newTester(t, r, nil)
	must(owner.chat.AddMember(alice.keys.PublicHex()))
	alice.openInvite(t)
	_, _ = owner.chat.Send("one")
	must(owner.chat.RotateKeys())
	settleGo()
	_, _ = owner.chat.Send("two")
	settleGo()
	carol := newTester(t, r, nil)
	must(owner.chat.AddMember(carol.keys.PublicHex()))
	carol.openInvite(t)
	settleGo()
	_, _ = owner.chat.Send("three")
	eventuallyIn(t, func() bool { return slices.Contains(carol.texts(), "three") })
	settleGo()
	return owner, carol
}

func TestHistoryPolicyAll(t *testing.T) {
	_, carol := historyCase(t, "all")
	if got := carol.texts(); !slices.Equal(got, []string{"one", "two", "three"}) {
		t.Errorf("%v", got)
	}
}

func TestHistoryPolicyFromJoin(t *testing.T) {
	owner, carol := historyCase(t, "fromJoin")
	if owner.chat.MemberList().Epoch != 4 {
		t.Errorf("epoch %d", owner.chat.MemberList().Epoch)
	}
	if got := carol.texts(); !slices.Equal(got, []string{"three"}) {
		t.Errorf("%v", got)
	}
	st := MembersStateFromJSON(carol.chat.MembersState(), owner.chat.space.Owner, owner.chat.room)
	if len(st.Keys) != 1 || st.Keys[4].Key == nil {
		t.Errorf("Carol holds %v", st.Keys)
	}
}

func TestHistoryPolicyLastDays(t *testing.T) {
	owner, _ := GenerateKeys()
	space := CreateMembersOnlySpace("Days", owner)
	st := NewMembersState(owner.PublicHex(), space.ChatRoom())
	const t0 = 1_700_000_000_000
	apply := func(c MembersChange, at uint64) *MembersUpdate {
		u, err := PlanUpdate(st, owner, c, at)
		if err != nil {
			t.Fatal(err)
		}
		st.Apply(u)
		return u
	}
	apply(MembersChange{Policy: &HistoryPolicy{"lastDays", 3}}, t0)
	for d := uint64(1); d <= 5; d++ {
		apply(MembersChange{Rotate: true}, t0+d*DayMs)
	}
	carol, _ := GenerateKeys()
	u := apply(MembersChange{Add: []string{carol.PublicHex()}}, t0+5*DayMs+3_600_000)
	var got []int64
	for _, b := range u.Boxes {
		if b.ID == carol.ID() {
			if _, ok := OpenBox(carol, owner.PublicHex(), space.ChatRoom(), b.Epoch, b.Box); !ok {
				t.Fatal("a box Carol can't open")
			}
			got = append(got, b.Epoch)
		}
	}
	slices.Sort(got)
	if !slices.Equal(got, []int64{3, 4, 5, 6}) || u.List.Epoch != 6 {
		t.Errorf("%v, epoch %d", got, u.List.Epoch)
	}
}

func TestAnOpenSpaceSaysWhatItAlwaysDid(t *testing.T) {
	r := newTestRelay(t)
	keys, _ := GenerateKeys()
	space := CreateSpace("Open", keys)
	p := newTester(t, r, keys)
	p.open(t, space, nil)
	if _, err := p.chat.Send("hello"); err != nil {
		t.Fatal(err)
	}
	settleGo()
	for _, f := range r.framesFrom(0) {
		if Open(space.Key(), f.payload) == nil {
			t.Fatal("not sealed with the space's key alone")
		}
	}
	if p.chat.MemberList() != nil || space.Link() == "" {
		t.Error("an open space")
	}
	if _, err := p.chat.AddMember(keys.PublicHex()); err == nil {
		t.Error("members in an open space")
	}
}
