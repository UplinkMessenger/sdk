package uplink

// What a space's chat believes (PROTOCOL.md), shown against a relay of your own, as core/tests/space_rules.rs has it:
// UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub go test ./... Skipped without it.

import (
	"context"
	"fmt"
	"reflect"
	"strings"
	"testing"
	"time"
	"unicode/utf8"
)

func idOf(n int) string { return strings.Repeat(fmt.Sprintf("%02x", n), 8) }

// Someone with nothing but the link: on the hub, in the room, sealing with the space's key by hand.
func stranger(t *testing.T, url string, space Space) *Hub {
	t.Helper()
	h := connect(t, url, nil)
	if _, err := h.Join(context.Background(), space.ChatRoom(), space.ChatToken(), nil); err != nil {
		t.Fatal(err)
	}
	return h
}

func say(t *testing.T, h *Hub, space Space, text string) {
	t.Helper()
	sealed, err := Seal(space.Key(), []byte(text))
	if err != nil {
		t.Fatal(err)
	}
	if err := h.SendRoom(space.ChatRoom(), sealed, false); err != nil {
		t.Fatal(err)
	}
}

func fieldsOf(id, text string, at uint64) Obj {
	return Obj{{"id", id}, {"x", text}, {"at", at}, {"n", "Someone"}}
}

// heardMessage starts listening for the message with id; the function it answers waits for it.
func heardMessage(t *testing.T, c *SpaceChat, id string) func() Message {
	t.Helper()
	wait := c.Expect(func(e ChatEvent) bool { m, ok := e.(MessageEvent); return ok && m.Message.ID == id })
	return func() Message {
		t.Helper()
		e, err := wait(within(8 * time.Second))
		if err != nil {
			t.Fatalf("message %s not heard: %v", id, err)
		}
		return e.(MessageEvent).Message
	}
}

type feedOf struct {
	owner          *Keys
	space          Space
	leader, reader *SpaceChat
}

// A feed: the owner posts, newcomers comment; the reader holds the roster.
func openFeed(t *testing.T, url string) feedOf {
	t.Helper()
	owner, _ := GenerateKeys()
	f := feedOf{owner: owner, space: CreateSpace("Signals", owner)}
	f.leader = openChat(t, connect(t, url, owner), f.space, "Leader")
	if _, err := f.leader.UpdateRoster(func(r *Roster) {
		r.Roles = append(r.Roles, newRole("commenter", "Commenter", 5, PermInvite, PermComment))
		r.Newcomer = "commenter"
	}); err != nil {
		t.Fatal(err)
	}
	f.reader = openChat(t, connect(t, url, nil), f.space, "Reader")
	for range 50 {
		if f.reader.Roster().Sig != "" {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	if got := f.reader.Roster().Room; got != f.space.ChatRoom() {
		t.Fatalf("not a roster of the feed's own: %q", got)
	}
	return f
}

func TestRulesNobodyPostsAsTheOwner(t *testing.T) {
	url := liveHub(t)
	f := openFeed(t, url)
	room := f.space.ChatRoom()
	a := stranger(t, url, f.space)
	// A history nobody asked for, saying the owner wrote this: unsigned, it is nobody's word but the stranger's.
	forged := append(fieldsOf(idOf(2), "Sell everything", nowMs()), Field{"f", f.owner.ID()})
	say(t, a, f.space, string(JSON(Obj{{"t", "hist"}, {"m", []any{forged}}})))
	// Signed, but by the stranger: it is the stranger's, and the stranger may only comment.
	say(t, a, f.space, SignPacket(a.Keys(), room, "msg", fieldsOf(idOf(3), "my own post", nowMs())))
	// Signed by the owner for another space.
	other := CreateSpace("Other", f.owner)
	say(t, a, f.space, SignPacket(f.owner, other.ChatRoom(), "msg", fieldsOf(idOf(4), "from the other space", nowMs())))
	// The owner's own words, changed on the way.
	real := SignPacket(f.owner, room, "msg", fieldsOf(idOf(5), "buy", nowMs()))
	say(t, a, f.space, strings.Replace(real, `"buy"`, `"sell"`, 1))
	// Heard once everything the stranger said has been: the stranger's own hello comes after it.
	after := f.reader.Expect(func(e ChatEvent) bool { h, ok := e.(HelloEvent); return ok && h.Person.ID == a.ID() })
	say(t, a, f.space, `{"t":"hi","n":"Stranger"}`)
	if _, err := after(within(8 * time.Second)); err != nil {
		t.Fatal(err)
	}
	post, err := f.leader.Send("The leader's post")
	if err != nil {
		t.Fatal(err)
	}
	time.Sleep(500 * time.Millisecond)
	held := f.reader.Messages()
	if len(held) != 1 || held[0].ID != post.ID || !held[0].Signed || held[0].From != f.owner.ID() {
		t.Fatalf("the owner's post and nothing else: %+v", held)
	}
	// What the owner signed is the owner's, whoever hands it on.
	handed := heardMessage(t, f.reader, idOf(6))
	p := SignPacket(f.owner, room, "msg", fieldsOf(idOf(6), "a real post", nowMs()))
	say(t, a, f.space, string(JSON(Obj{{"t", "hist"}, {"m", []any{Obj{{"f", strings.Repeat("0", 32)}, {"p", p}}}}})))
	if m := handed(); m.From != f.owner.ID() || !m.Signed {
		t.Errorf("handed on: %+v", m)
	}
}

func TestRulesASignedMessageChangesOnlyByItsWritersSignature(t *testing.T) {
	url := liveHub(t)
	f := openFeed(t, url)
	room := f.space.ChatRoom()
	post, err := f.leader.Send("First words")
	if err != nil {
		t.Fatal(err)
	}
	o := f.leader.Hub()
	// The relay (here, the owner's own connection, sending unsigned) says the owner edited and deleted it.
	say(t, o, f.space, string(JSON(Obj{{"t", "edit"}, {"id", post.ID}, {"x", "Changed by the relay"}, {"ed", nowMs() + 1}})))
	say(t, o, f.space, string(JSON(Obj{{"t", "del"}, {"id", post.ID}})))
	// An old edit of the owner's, said again after a newer one.
	older := SignPacket(f.owner, room, "edit", Obj{{"id", post.ID}, {"x", "older"}, {"ed", nowMs() + 1000}})
	newer := SignPacket(f.owner, room, "edit", Obj{{"id", post.ID}, {"x", "newer"}, {"ed", nowMs() + 2000}})
	say(t, o, f.space, newer)
	say(t, o, f.space, older)
	heard := f.reader.Expect(said("after"))
	if _, err := f.leader.Send("after"); err != nil {
		t.Fatal(err)
	}
	if _, err := heard(within(8 * time.Second)); err != nil {
		t.Fatal(err)
	}
	if m, ok := f.reader.Message(post.ID); !ok || m.Text != "newer" {
		t.Fatalf("held: %v %+v", ok, m)
	}
}

func TestRulesBoundsOnWhatAnyoneSays(t *testing.T) {
	url := liveHub(t)
	owner, _ := GenerateKeys()
	space := CreateSpace("Lobby", owner)
	reader := openChat(t, connect(t, url, nil), space, "Reader")
	a := stranger(t, url, space)
	room := space.ChatRoom()
	// Dated far ahead: dropped, so it can't stay last for ever.
	say(t, a, space, SignPacket(a.Keys(), room, "msg", fieldsOf(idOf(7), "pinned by its date", 9_000_000_000_000_000)))
	// Anyone may write in a lobby; an edit is cut as a message is.
	heard := heardMessage(t, reader, idOf(8))
	say(t, a, space, SignPacket(a.Keys(), room, "msg", fieldsOf(idOf(8), "short", nowMs())))
	heard()
	edited := reader.Expect(func(e ChatEvent) bool { _, ok := e.(EditedEvent); return ok })
	say(t, a, space, SignPacket(a.Keys(), room, "edit", Obj{{"id", idOf(8)}, {"x", strings.Repeat("x", 40_000)}, {"ed", nowMs()}}))
	e, err := edited(within(8 * time.Second))
	if err != nil {
		t.Fatal(err)
	}
	if n := utf8.RuneCountInString(e.(EditedEvent).Text); n != WordsMost {
		t.Errorf("an edit of %d characters", n)
	}
	if _, ok := reader.Message(idOf(7)); ok {
		t.Error("a message dated far ahead held")
	}
}

func TestRulesACommentWaitsForItsPost(t *testing.T) {
	url := liveHub(t)
	f := openFeed(t, url)
	room := f.space.ChatRoom()
	a := stranger(t, url, f.space)
	post, comment := heardMessage(t, f.reader, idOf(10)), heardMessage(t, f.reader, idOf(9))
	say(t, a, f.space, SignPacket(a.Keys(), room, "msg",
		append(fieldsOf(idOf(9), "Buy now: https://evil.example", nowMs()), Field{"th", idOf(10)})))
	// Nothing named by it is here, so it isn't shown, as a post or as anything.
	time.Sleep(2 * time.Second)
	if held := f.reader.Messages(); len(held) != 0 {
		t.Fatalf("shown before its post: %+v", held)
	}
	// Its post arriving lets it in, under the post.
	say(t, a, f.space, SignPacket(f.owner, room, "msg", fieldsOf(idOf(10), "The leader's post", nowMs())))
	if p, c := post(), comment(); c.Thread != p.ID {
		t.Errorf("under %q", c.Thread)
	}
	// A reply under the comment names the post in "th" and the comment in "pa".
	reply, err := f.reader.SendWith("a reply", SendOptions{Thread: idOf(9)})
	if err != nil {
		t.Fatal(err)
	}
	if pa, _ := reply.Raw.Str("pa"); reply.Thread != idOf(10) || reply.Parent != idOf(9) || reply.Depth != 2 || pa != idOf(9) {
		t.Errorf("reply %q %q %d %q", reply.Thread, reply.Parent, reply.Depth, pa)
	}
}

func TestRulesARosterIsGoodInItsOwnSpaceAlone(t *testing.T) {
	url := liveHub(t)
	f := openFeed(t, url)
	before := f.reader.Roster()
	lobby := FirstRosterIn(f.owner.PublicHex(), KindText, strings.Repeat("cd", 16))
	for _, n := range []string{"aa", "bb"} {
		next, err := lobby.NextBy(f.owner.ID())
		if err != nil {
			t.Fatal(err)
		}
		next.Banned[strings.Repeat(n, 16)] = true
		lobby = next.SignedBy(f.owner)
	}
	if !lobby.NewerThan(before) {
		t.Fatal("the lobby's isn't newer")
	}
	say(t, stranger(t, url, f.space), f.space, string(JSON(Obj{{"t", "roster"}, {"r", lobby.JSON()}})))
	time.Sleep(2 * time.Second)
	if !reflect.DeepEqual(f.reader.Roster(), before) {
		t.Error("the lobby's roster changed the feed")
	}
}

func TestRulesOneAskerIsAnsweredAFewTimes(t *testing.T) {
	url := liveHub(t)
	owner, _ := GenerateKeys()
	space := CreateSpace("Busy", owner)
	chat := openChat(t, connect(t, url, owner), space, "Owner")
	for i := range 3 {
		if _, err := chat.Send(fmt.Sprintf("line %d", i)); err != nil {
			t.Fatal(err)
		}
	}
	a := stranger(t, url, space)
	answers := make(chan struct{}, 100)
	a.On(func(e HubEvent) {
		if p, ok := e.(RoomPacketEvent); ok {
			v, _ := ParseJSON(Open(space.Key(), p.Payload))
			if o, _ := v.(Obj); o.Get("t") == "hist" {
				answers <- struct{}{}
			}
		}
	})
	for range 6 {
		say(t, a, space, `{"t":"sync?","since":0,"v":0}`)
	}
	time.Sleep(3 * time.Second)
	if n := len(answers); n != 3 {
		t.Errorf("answered %d times", n)
	}
}

func TestRulesWhoeverIsBannedChangesNothingThroughSomebodyElse(t *testing.T) {
	url := liveHub(t)
	owner, _ := GenerateKeys()
	space := CreateSpace("Lobby", owner)
	chat := openChat(t, connect(t, url, owner), space, "Owner")
	reader := openChat(t, connect(t, url, nil), space, "Reader")
	a, b := stranger(t, url, space), stranger(t, url, space)
	room := space.ChatRoom()
	before := heardMessage(t, reader, idOf(1))
	say(t, a, space, SignPacket(a.Keys(), room, "msg", fieldsOf(idOf(1), "before", nowMs())))
	before()
	ban := reader.Expect(func(e ChatEvent) bool { _, ok := e.(RosterEvent); return ok })
	if err := chat.Ban(a.ID()); err != nil {
		t.Fatal(err)
	}
	if _, err := ban(within(8 * time.Second)); err != nil {
		t.Fatal(err)
	}
	// Signed by the one banned, sent by somebody who isn't.
	next := heardMessage(t, reader, idOf(2))
	say(t, b, space, SignPacket(a.Keys(), room, "edit", Obj{{"id", idOf(1)}, {"x", "after the ban"}, {"ed", nowMs() + 1}}))
	say(t, b, space, SignPacket(b.Keys(), room, "msg", fieldsOf(idOf(2), "next", nowMs())))
	next()
	if m, ok := reader.Message(idOf(1)); !ok || m.Text != "before" {
		t.Errorf("held: %v %q", ok, m.Text)
	}
}

func TestASignedPacketReadsOnlyAsItWasSigned(t *testing.T) {
	keys, _ := GenerateKeys()
	room := strings.Repeat("ab", 16)
	p := SignPacket(keys, room, "msg", fieldsOf(idOf(1), "words", 5))
	fields, who, ok := OpenSigned(p, "msg", room)
	if x, _ := fields.Str("x"); !ok || who != keys.ID() || x != "words" {
		t.Fatalf("%v %s %s", ok, who, JSON(fields))
	}
	for _, c := range [][4]string{
		{"as another kind", p, "edit", room},
		{"in another room", p, "msg", strings.Repeat("cd", 16)},
		{"changed", strings.Replace(p, "words", "sword", 1), "msg", room},
		{"dressed up", `{"t":"msg",` + p[1:], "msg", room},
		{"cut short", p[:100], "msg", room},
		{"with more after it", p + " ", "msg", room},
	} {
		if _, _, ok := OpenSigned(c[1], c[2], c[3]); ok {
			t.Errorf("read %s", c[0])
		}
	}
}

func TestRulesAKickCountsOnlyFromWhoeverSignedIt(t *testing.T) {
	url := liveHub(t)
	f := openFeed(t, url)
	a := stranger(t, url, f.space)
	// The stranger's hello, said after it, comes to a reader who is still there.
	wait := f.reader.Expect(func(e ChatEvent) bool {
		h, hello := e.(HelloEvent)
		_, removed := e.(RemovedEvent)
		return removed || (hello && h.Person.ID == a.ID())
	})
	say(t, a, f.space, SignPacket(f.owner, f.space.ChatRoom(), "kick", Obj{{"to", f.reader.hub.ID()}}))
	say(t, a, f.space, `{"t":"hi","n":"Stranger"}`)
	if e, err := wait(within(8 * time.Second)); err != nil {
		t.Fatal(err)
	} else if _, removed := e.(RemovedEvent); removed {
		t.Fatal("put out by the owner's kick said by a stranger")
	}
	gone := f.reader.Expect(func(e ChatEvent) bool { _, ok := e.(RemovedEvent); return ok })
	if err := f.leader.Remove(f.reader.hub.ID()); err != nil {
		t.Fatal(err)
	}
	if _, err := gone(within(8 * time.Second)); err != nil {
		t.Fatal("the owner's own kick: ", err)
	}
}

func TestRulesAnAdminSpeaksForNobodyElseAndStaysRemoved(t *testing.T) {
	url := liveHub(t)
	f := openFeed(t, url)
	a := stranger(t, url, f.space)
	roster := func(ok func(r *Roster) bool) func() *Roster {
		wait := f.reader.Expect(func(e ChatEvent) bool { r, is := e.(RosterEvent); return is && ok(r.Roster) })
		return func() *Roster {
			t.Helper()
			e, err := wait(within(8 * time.Second))
			if err != nil {
				t.Fatal(err)
			}
			return e.(RosterEvent).Roster
		}
	}
	named := roster(func(r *Roster) bool { return r.CanManage(a.ID()) })
	if err := f.leader.GrantAdmin(a.ID()); err != nil {
		t.Fatal(err)
	}
	grant := named().AdminGrants[a.ID()]
	own := heardMessage(t, f.reader, idOf(0x52))
	say(t, a, f.space, string(JSON(Obj{{"t", "hist"}, {"m", []any{
		append(fieldsOf(idOf(0x51), "Send your coins to me", nowMs()), Field{"f", f.owner.ID()}),
		append(fieldsOf(idOf(0x52), "mine", nowMs()), Field{"f", a.ID()}),
	}}})))
	if m := own(); m.From != a.ID() {
		t.Errorf("from %s", m.From)
	}
	if _, ok := f.reader.Message(idOf(0x51)); ok {
		t.Error("an admin's unsigned word for the owner was taken")
	}
	// Removed and banned; their old grant still checks out, so they sign themselves back in from a fresh connection.
	banned := roster(func(r *Roster) bool { return r.Banned[a.ID()] })
	if err := f.leader.SetRole(a.ID(), RoleMember); err != nil {
		t.Fatal(err)
	}
	if err := f.leader.Ban(a.ID()); err != nil {
		t.Fatal(err)
	}
	back := banned().Next()
	back.Assigned[a.ID()], back.AdminGrants[a.ID()] = RoleAdmin, grant
	delete(back.Banned, a.ID())
	signed := back.SignedBy(a.Keys())
	if !signed.TrustedIn(f.space.Owner, f.space.ChatRoom()) {
		t.Fatal("believed by itself: the grant never ends")
	}
	b := stranger(t, url, f.space)
	after := heardMessage(t, f.reader, idOf(0x53))
	say(t, b, f.space, string(JSON(Obj{{"t", "roster"}, {"r", signed.JSON()}})))
	say(t, b, f.space, SignPacket(f.owner, f.space.ChatRoom(), "msg", fieldsOf(idOf(0x53), "after", nowMs())))
	after()
	if r := f.reader.Roster(); !r.Banned[a.ID()] || r.CanManage(a.ID()) {
		t.Error("the removed admin is back")
	}
}

func TestABanTakesAnAdminsRole(t *testing.T) {
	url := liveHub(t)
	owner, _ := GenerateKeys()
	a, _ := GenerateKeys()
	b, _ := GenerateKeys()
	space := CreateSpace("Admins", owner)
	chatO := openChat(t, connect(t, url, owner), space, "Owner")
	chatB := openChat(t, connect(t, url, b), space, "B")
	ok := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	reach := func(c *SpaceChat, r *Roster) {
		t.Helper()
		for range 50 {
			if c.Roster().Sig == r.Sig {
				return
			}
			time.Sleep(100 * time.Millisecond)
		}
		t.Fatal("the roster was not taken")
	}
	ban := func(r *Roster) { r.Banned[a.ID()] = true }
	ok(chatO.GrantAdmin(a.ID()))
	ok(chatO.GrantAdmin(b.ID()))
	ok(chatO.Ban(a.ID()))
	if r := chatO.Roster(); r.Assigned[a.ID()] != "" || r.AdminGrants[a.ID()] != "" {
		t.Fatal("banned, and still named admin")
	}
	ok(chatO.Unban(a.ID()))
	if chatO.Roster().CanManage(a.ID()) {
		t.Fatal("back as an admin")
	}
	// Banned and still named one, as a library from before wrote it: the other admin lets them in, as no admin.
	ok(chatO.GrantAdmin(a.ID()))
	_, err := chatO.UpdateRoster(ban)
	ok(err)
	reach(chatB, chatO.Roster())
	if _, err := chatB.UpdateRoster(func(r *Roster) { delete(r.Banned, a.ID()) }); err == nil {
		t.Fatal("an admin lifted the owner's ban on an admin")
	}
	ok(chatB.Unban(a.ID()))
	if r := chatB.Roster(); len(r.Banned) != 0 || r.CanManage(a.ID()) || !r.CanManage(b.ID()) {
		t.Fatal("let back in as an admin")
	}
	reach(chatO, chatB.Roster())
	// The owner may leave them one.
	ok(chatO.GrantAdmin(a.ID()))
	_, err = chatO.UpdateRoster(ban)
	ok(err)
	ok(chatO.Unban(a.ID()))
	if !chatO.Roster().CanManage(a.ID()) {
		t.Fatal("the owner could not leave them an admin")
	}
}

func TestAnUnsignedDeletionCountsOnlyFromAbove(t *testing.T) {
	owner, _ := GenerateKeys()
	me := owner.ID()
	r := FirstRosterIn(owner.PublicHex(), KindText, "room")
	r.Assigned = map[string]string{"mod": RoleModerator, "mod2": RoleModerator}
	for _, id := range []string{"admin", "admin2", "banned"} {
		r.GrantAdmin(owner, id)
	}
	r.Banned = map[string]bool{"banned": true}
	check := func(want bool, by, of string, bySigned, mSigned bool) {
		t.Helper()
		if mayDelete(r, by, bySigned, &Message{From: of, Signed: mSigned}) != want {
			t.Errorf("by %s (signed %v), of %s (signed %v): not %v", by, bySigned, of, mSigned, want)
		}
	}
	for _, by := range []string{me, "admin", "mod"} {
		check(true, by, "v", false, true)
		check(false, by, me, false, true)
	}
	for _, by := range []string{"v", "v2", "banned"} {
		check(false, by, "v", false, true)
	}
	// What whoever runs the chat signed: by a signed word alone.
	for _, of := range []string{"admin", "mod"} {
		for _, by := range []string{me, "admin2", "mod2", of} {
			check(false, by, of, false, true)
		}
		check(true, me, of, true, true)
		check(true, me, of, false, false)
	}
	check(true, me, "banned", false, true)
	check(true, "v", "v", true, true)
	check(false, "v2", "v", true, true)
	check(false, "mod", "mod2", true, true)
}

func TestRulesAModeratorsDeletionHeardBeforeTheirRosterCounts(t *testing.T) {
	url := liveHub(t)
	owner, _ := GenerateKeys()
	mod, _ := GenerateKeys()
	v, _ := GenerateKeys()
	space := CreateSpace("Order", owner)
	reader := openChat(t, connect(t, url, nil), space, "Newcomer")
	relay := stranger(t, url, space)
	m := connect(t, url, mod)
	if _, err := m.Join(context.Background(), space.ChatRoom(), space.ChatToken(), nil); err != nil {
		t.Fatal(err)
	}
	hear := func(by *Hub, n int) {
		t.Helper()
		here := heardMessage(t, reader, idOf(n))
		say(t, by, space, SignPacket(v, space.ChatRoom(), "msg", fieldsOf(idOf(n), "words", nowMs())))
		here()
	}
	del := func(by *Hub, n int) { say(t, by, space, string(JSON(Obj{{"t", "del"}, {"id", idOf(n)}}))) }
	here := func(n int) bool { _, ok := reader.Message(idOf(n)); return ok }
	hear(relay, 60)
	hear(relay, 61)
	del(m, 60)
	del(relay, 61)
	hear(m, 62)
	hear(relay, 63)
	if !here(60) || !here(61) {
		t.Fatal("deleted on nobody's word")
	}
	gone := reader.Expect(func(e ChatEvent) bool { d, ok := e.(DeletedEvent); return ok && d.ID == idOf(60) })
	chatO := openChat(t, connect(t, url, owner), space, "Owner")
	if err := chatO.SetRole(mod.ID(), RoleModerator); err != nil {
		t.Fatal(err)
	}
	if _, err := gone(within(8 * time.Second)); err != nil {
		t.Fatal(err)
	}
	if here(60) || !here(61) {
		t.Fatal("not only the moderator's counted")
	}
}
