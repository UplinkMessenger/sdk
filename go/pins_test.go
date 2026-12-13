package uplink

// Pinned messages and comments turned off (PROTOCOL.md): the shared vectors, and the chat's own sending, on the relay
// in memory of threads_test.go (js/test/pins.test.ts).

import (
	"errors"
	"os"
	"slices"
	"strings"
	"testing"
)

func TestVectorPins(t *testing.T) {
	b, err := os.ReadFile("../vectors/pins.json")
	if err != nil {
		t.Fatal(err)
	}
	v, err := ParseJSON(b)
	if err != nil {
		t.Fatal(err)
	}
	vs := v.(Obj)
	space, err := SpaceFromLink(strOf(vs, "link"))
	if err != nil {
		t.Fatal(err)
	}
	room := space.ChatRoom()
	c := newChat(space, room, "reader", "Reader", FirstRosterIn(space.Owner, space.Kind, room))
	packets := vs.Get("packets").([]any)
	next := 0
	for _, x := range vs.Get("checks").([]any) {
		check := x.(Obj)
		after, _ := check.Int("after")
		for ; next <= int(after); next++ {
			p := packets[next].(Obj)
			sealed, err := Seal(space.Key(), []byte(strOf(p, "text")))
			if err != nil {
				t.Fatal(err)
			}
			c.heard(strOf(p, "from"), sealed)
		}
		about := strOf(check, "about")
		if want, ok := check.Get("pins").([]any); ok {
			got := []any{}
			for _, id := range c.Pins() {
				got = append(got, id)
			}
			if string(JSON(got)) != string(JSON(want)) {
				t.Errorf("pins: %s: %v, not %v", about, got, want)
			}
		}
		for _, id := range asList(check.Get("shown")) {
			if _, ok := c.Message(id.(string)); !ok {
				t.Errorf("%s not shown: %s", id, about)
			}
		}
		for _, id := range asList(check.Get("hidden")) {
			if _, ok := c.Message(id.(string)); ok {
				t.Errorf("%s shown: %s", id, about)
			}
		}
		if open, ok := check.Get("open").(Obj); ok {
			for _, f := range open {
				if c.CommentsOpen(f.Key) != (f.Value == true) {
					t.Errorf("comments on %s: %s", f.Key, about)
				}
			}
		}
	}
	for _, f := range vs.Get("noComments").(Obj) {
		if m, _ := c.Message(f.Key); m.NoComments != (f.Value == true) {
			t.Errorf("nc of %s", f.Key)
		}
	}
	// A post with comments off says so; one in a thread never does.
	if j := (Message{ID: "p2", Text: "a post", At: 1, NoComments: true}).JSON(); j.Get("nc") != true {
		t.Errorf("a post's nc: %s", JSON(j))
	}
	if j := (Message{ID: "c9", Text: "a comment", At: 2, Thread: "p2", NoComments: true}).JSON(); j.Has("nc") {
		t.Errorf("a comment's nc: %s", JSON(j))
	}
}

func asList(v any) []any {
	l, _ := v.([]any)
	return l
}

type pinsSpace struct {
	relay
	space      Space
	o, m, w, r *SpaceChat
}

// pinsGroup opens a space: its owner, a moderator, a member, and a reader.
func pinsGroup(t *testing.T) *pinsSpace {
	t.Helper()
	g := &pinsSpace{}
	owner := generated(t)
	g.space = CreateSpace("Group", owner)
	g.o = g.open(t, owner, g.space, "Owner")
	g.m = g.open(t, generated(t), g.space, "Moderator")
	g.w = g.open(t, generated(t), g.space, "Member")
	g.r = g.open(t, generated(t), g.space, "Reader")
	g.settle()
	if err := g.o.SetRole(g.m.me, RoleModerator); err != nil {
		t.Fatal(err)
	}
	g.settle()
	return g
}

func (g *pinsSpace) send(t *testing.T, c *SpaceChat, text string, o SendOptions) Message {
	t.Helper()
	m, err := c.SendWith(text, o)
	if err != nil {
		t.Fatal(err)
	}
	g.settle()
	return m
}

func TestPinsAModeratorPinsAndUnpinsAndANewcomerIsHandedThem(t *testing.T) {
	g := pinsGroup(t)
	a := g.send(t, g.o, "first", SendOptions{})
	b := g.send(t, g.w, "second", SendOptions{})
	if !g.m.MayPin() || g.w.MayPin() {
		t.Fatal("who may pin")
	}
	if err := g.w.Pin(a.ID); err == nil || !strings.Contains(err.Error(), "only the owner and those who manage messages pin") {
		t.Errorf("a member pins: %v", err)
	}
	var told [][]string
	g.r.On(func(e ChatEvent) {
		if p, ok := e.(PinsEvent); ok {
			told = append(told, p.IDs)
		}
	})
	if err := g.m.Pin(a.ID); err != nil {
		t.Fatal(err)
	}
	if err := g.m.Pin(b.ID); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if got := g.r.Pins(); !slices.Equal(got, []string{b.ID, a.ID}) {
		t.Errorf("pins %v", got)
	}
	if len(told) != 2 || !slices.Equal(told[0], []string{a.ID}) {
		t.Errorf("told %v", told)
	}
	if p := g.r.Pinned(); len(p) != 2 || p[0].Text != "second" {
		t.Errorf("pinned %+v", p)
	}
	if err := g.o.Unpin(b.ID); err != nil {
		t.Fatal(err)
	}
	g.settle()
	for _, c := range []*SpaceChat{g.o, g.m, g.w, g.r} {
		if got := c.Pins(); !slices.Equal(got, []string{a.ID}) {
			t.Errorf("pins %v", got)
		}
	}
	if err := g.m.Pin("nothing"); !errors.Is(err, ErrNoSuchMessage) {
		t.Errorf("nothing: %v", err)
	}
	if err := g.m.SetPins([]string{a.ID, a.ID}); err == nil || !strings.HasPrefix(err.Error(), "not a pin list") {
		t.Errorf("twice: %v", err)
	}
	late := g.open(t, generated(t), g.space, "Late")
	g.settle()
	if got := late.Pins(); !slices.Equal(got, []string{a.ID}) {
		t.Errorf("late pins %v", got)
	}
}

func TestCommentsOffPerPostByItsWriterOrAModeratorAndOnAgain(t *testing.T) {
	g := pinsGroup(t)
	p := g.send(t, g.w, "A post with comments off", SendOptions{CommentsOff: true})
	if p.Raw.Get("nc") != true || g.r.CommentsOpen(p.ID) {
		t.Fatalf("sent with comments off: %s", JSON(p.Raw))
	}
	if _, err := g.r.SendWith("a comment", SendOptions{Thread: p.ID}); err == nil || !strings.Contains(err.Error(), "comments are turned off on this post") {
		t.Errorf("a comment: %v", err)
	}
	if g.r.MayTurnComments(p.ID) || g.r.SetComments(p.ID, true) == nil {
		t.Error("a reader turns them on")
	}
	var told []CommentsEvent
	g.r.On(func(e ChatEvent) {
		if c, ok := e.(CommentsEvent); ok {
			told = append(told, c)
		}
	})
	if err := g.m.SetComments(p.ID, true); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if len(told) != 1 || told[0] != (CommentsEvent{p.ID, true}) {
		t.Errorf("told %+v", told)
	}
	c1 := g.send(t, g.r, "a comment", SendOptions{Thread: p.ID})
	if got := ids(g.o.Children(p.ID)); !slices.Equal(got, []string{c1.ID}) {
		t.Errorf("children %v", got)
	}
	// Its writer turns them off: what is written from now on isn't taken; what was stays.
	if err := g.w.SetComments(p.ID, false); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if g.o.CommentsOpen(p.ID) || !slices.Equal(ids(g.o.Children(p.ID)), []string{c1.ID}) {
		t.Error("turned off")
	}
	late := g.open(t, generated(t), g.space, "Late")
	g.settle()
	if late.CommentsOpen(p.ID) || !slices.Equal(ids(late.Children(p.ID)), []string{c1.ID}) {
		t.Error("late")
	}
	q := g.send(t, g.o, "An open post", SendOptions{})
	if q.Raw.Has("nc") || !g.r.CommentsOpen(q.ID) {
		t.Error("an open post")
	}
}
