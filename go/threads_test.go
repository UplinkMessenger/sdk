package uplink

// Comments three levels deep and reactions (PROTOCOL.md, Threads and Reactions): the shared vectors, and the chat's own
// sending, on a relay kept in memory here (js/test/threads.test.ts).

import (
	"encoding/hex"
	"errors"
	"os"
	"slices"
	"strings"
	"testing"

	"github.com/coder/websocket"
)

// shape answers a tree as the vectors write it.
func shape(n ThreadNode) Obj {
	children := []any{}
	for _, c := range n.Children {
		children = append(children, shape(c))
	}
	return Obj{{"id", n.ID}, {"depth", n.Depth}, {"deleted", n.Message == nil}, {"children", children}}
}

func TestVectorThreads(t *testing.T) {
	b, err := os.ReadFile("../vectors/threads.json")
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
	// Each packet as the relay hands it on, from whoever it names.
	for _, x := range vs.Get("packets").([]any) {
		p := x.(Obj)
		sealed, err := Seal(space.Key(), []byte(strOf(p, "text")))
		if err != nil {
			t.Fatal(err)
		}
		c.heard(strOf(p, "from"), sealed)
	}
	tree, ok := c.Tree("p")
	if !ok {
		t.Fatal("no tree under p")
	}
	if got, want := string(JSON(shape(tree))), string(JSON(vs.Get("tree"))); got != want {
		t.Errorf("tree:\n%s\n%s", got, want)
	}
	for _, d := range vs.Get("dropped").([]any) {
		if _, ok := c.Message(d.(string)); ok {
			t.Errorf("%s is shown", d)
		}
	}
	for _, f := range vs.Get("children").(Obj) {
		if n, _ := vs.Get("children").(Obj).Int(f.Key); int64(c.ChildCount(f.Key)) != n {
			t.Errorf("children of %s: %d, not %d", f.Key, c.ChildCount(f.Key), n)
		}
	}
	for _, f := range vs.Get("replies").(Obj) {
		if n, _ := vs.Get("replies").(Obj).Int(f.Key); int64(c.ReplyCount(f.Key)) != n {
			t.Errorf("replies under %s: %d, not %d", f.Key, c.ReplyCount(f.Key), n)
		}
	}
	for _, f := range vs.Get("reactions").(Obj) {
		got := []any{}
		for _, r := range c.Reactions(f.Key) {
			by := []any{}
			for _, x := range r.By {
				by = append(by, x)
			}
			got = append(got, Obj{{"emoji", r.Emoji}, {"by", by}})
		}
		if g, w := string(JSON(got)), string(JSON(f.Value)); g != w {
			t.Errorf("reactions on %s:\n%s\n%s", f.Key, g, w)
		}
	}
}

func TestAnEmojiIsAReactions(t *testing.T) {
	for _, e := range []string{"👍", "❤️", "👨‍👩‍👧", "🏴󠁧󠁢󠁳󠁣󠁴󠁿", "x", strings.Repeat("x", 16)} {
		if !IsEmoji(e) {
			t.Errorf("%q is no emoji", e)
		}
	}
	for _, e := range []string{"", " ", "a b", " x", "x\n", "\u200b", strings.Repeat("x", 17), "\u0007", "\xff"} {
		if IsEmoji(e) {
			t.Errorf("%q is an emoji", e)
		}
	}
	if ThreadDepthMost != 3 || EmojiMost != 16 || ReactionsPerPerson != 20 {
		t.Error("limits")
	}
}

// relay is a hub in memory: what one chat says reaches every other in the room once settle is called, in order; a
// packet to one person reaches their chats.
type relay struct{ chats []*SpaceChat }

// open opens space's chat as keys, as OpenChat does, on a hub that only queues what is said.
func (r *relay) open(t *testing.T, keys *Keys, space Space, name string) *SpaceChat {
	t.Helper()
	room := space.ChatRoom()
	c := newChat(space, room, keys.ID(), name, FirstRosterIn(space.Owner, space.Kind, room))
	c.hub = &Hub{keys: keys, id: keys.ID(), joins: map[string]chan Obj{}, wake: make(chan struct{}, 1), done: make(chan struct{})}
	c.off = func() {}
	r.chats = append(r.chats, c)
	c.greet("", true)
	c.askSync()
	return c
}

// settle hands on what was said until nobody says anything more.
func (r *relay) settle() {
	for moved := true; moved; {
		moved = false
		for _, c := range r.chats {
			c.hub.mu.Lock()
			q := c.hub.queue
			c.hub.queue = nil
			c.hub.mu.Unlock()
			for _, f := range q {
				b, ok := f[1].([]byte)
				if !ok || f[0] != any(websocket.MessageBinary) || len(b) < 17 {
					continue
				}
				// A packet to one person (a report): to every chat of theirs.
				if b[0] == KindToPeer && len(b) > 21 {
					moved = true
					to := hex.EncodeToString(b[5:21])
					for _, o := range r.chats {
						if o.me == to {
							o.hubSaid(PacketEvent{From: c.hub.id, Payload: b[21:]})
						}
					}
					continue
				}
				if b[0] != KindToRoom && b[0] != KindToRoomKept && b[0] != KindToRoomReaction {
					continue
				}
				moved = true
				room := hex.EncodeToString(b[1:17])
				for _, o := range r.chats {
					if o != c && o.room == room {
						o.heard(c.hub.id, b[17:])
					}
				}
			}
		}
	}
}

func generated(t *testing.T) *Keys {
	t.Helper()
	k, err := GenerateKeys()
	if err != nil {
		t.Fatal(err)
	}
	return k
}

type threadFeed struct {
	relay
	space   Space
	o, c, r *SpaceChat
}

// feed opens a feed: the owner posts; newcomers only comment.
func feed(t *testing.T) *threadFeed {
	t.Helper()
	f := &threadFeed{}
	owner := generated(t)
	f.space = CreateSpace("Feed", owner)
	f.o = f.open(t, owner, f.space, "Owner")
	if _, err := f.o.UpdateRoster(func(r *Roster) {
		r.Roles = append(r.Roles, newRole("commenter", "Commenter", 5, PermInvite, PermComment))
		r.Newcomer = "commenter"
	}); err != nil {
		t.Fatal(err)
	}
	f.c = f.open(t, generated(t), f.space, "Commenter")
	f.r = f.open(t, generated(t), f.space, "Reader")
	f.settle()
	if err := f.o.AnnounceRoster(); err != nil {
		t.Fatal(err)
	}
	f.settle()
	return f
}

func (f *threadFeed) send(t *testing.T, c *SpaceChat, text, thread string) Message {
	t.Helper()
	m, err := c.SendWith(text, SendOptions{Thread: thread})
	if err != nil {
		t.Fatal(err)
	}
	f.settle()
	return m
}

func ids(ms []Message) []string {
	var out []string
	for _, m := range ms {
		out = append(out, m.ID)
	}
	return out
}

func TestOneWhoMayOnlyCommentRepliesAtEveryDepthAndNoDeeper(t *testing.T) {
	f := feed(t)
	if f.c.Roster().RoleOf(f.c.me).ID != "commenter" {
		t.Fatal("not a commenter")
	}
	if _, err := f.c.Send("a post of my own"); err == nil || !strings.Contains(err.Error(), "let you comment, not post") {
		t.Errorf("a post: %v", err)
	}
	p := f.send(t, f.o, "The post", "")
	c1 := f.send(t, f.c, "a comment", p.ID)
	r2 := f.send(t, f.c, "a reply", c1.ID)
	r3 := f.send(t, f.c, "a reply to the reply", r2.ID)
	if c1.Depth != 1 || r2.Depth != 2 || r3.Depth != 3 {
		t.Errorf("depths %d %d %d", c1.Depth, r2.Depth, r3.Depth)
	}
	if c1.Thread != p.ID || r2.Thread != p.ID || r3.Thread != p.ID {
		t.Error("not every depth names the post")
	}
	if c1.Parent != p.ID || r2.Parent != c1.ID || r3.Parent != r2.ID {
		t.Error("parents")
	}
	if c1.Raw.Has("pa") {
		t.Error("a comment is not the bytes it was")
	}
	if pa, _ := r3.Raw.Str("pa"); pa != r2.ID {
		t.Errorf("pa %q", pa)
	}
	if _, err := f.c.SendWith("a fourth level", SendOptions{Thread: r3.ID}); err == nil || err.Error() != "too deep: replies nest 3 levels at most" {
		t.Errorf("depth 4: %v", err)
	}
	f.settle()
	for _, c := range []*SpaceChat{f.o, f.r} {
		tr, _ := c.Tree(p.ID)
		if len(tr.Children) != 1 || tr.Children[0].Children[0].Children[0].ID != r3.ID {
			t.Errorf("tree %s", JSON(shape(tr)))
		}
		if got := ids(c.Children(r2.ID)); !slices.Equal(got, []string{r3.ID}) {
			t.Errorf("children of r2: %v", got)
		}
		if c.ChildCount(p.ID) != 1 || c.ReplyCount(p.ID) != 3 {
			t.Errorf("counts %d %d", c.ChildCount(p.ID), c.ReplyCount(p.ID))
		}
	}
}

func TestTheAutomodHoldsAReplyThreeDeepAndAModeratorLetsItThrough(t *testing.T) {
	f := feed(t)
	p := f.send(t, f.o, "The post", "")
	c1 := f.send(t, f.c, "a comment", p.ID)
	r2 := f.send(t, f.c, "a reply", c1.ID)
	var heard []ChatEvent
	f.r.On(func(e ChatEvent) { heard = append(heard, e) })
	r3, err := f.c.SendWith("you are a stupid bitch", SendOptions{Thread: r2.ID})
	if err != nil {
		t.Fatal(err)
	}
	// As before: the writer is told it is held, and it goes.
	if r3.Automod == nil || r3.Automod.Action != AutomodHold {
		t.Errorf("verdict %+v", r3.Automod)
	}
	f.settle()
	if len(heard) != 1 || heard[0].(HeldEvent).Message.ID != r3.ID {
		t.Errorf("heard %s", kinds(heard))
	}
	if len(f.r.Children(r2.ID)) != 0 {
		t.Error("in sight")
	}
	if h := f.r.Held(); len(h) != 1 || h[0].Message.Depth != 3 {
		t.Errorf("held %+v", h)
	}
	_, err = f.c.SendWith("blocked words: kill yourself", SendOptions{Thread: r2.ID})
	var blocked *AutomodBlockedError
	if !errors.As(err, &blocked) || !strings.HasPrefix(err.Error(), "uplink: blocked by the automod: ") {
		t.Errorf("blocked: %v", err)
	}
	heard = nil
	if err := f.o.Approve(r3.ID); err != nil {
		t.Fatal(err)
	}
	f.settle()
	if kinds(heard) != "ReleasedEvent MessageEvent" || heard[1].(MessageEvent).Message.Depth != 3 {
		t.Errorf("approved: %s", kinds(heard))
	}
	if got := ids(f.r.Children(r2.ID)); !slices.Equal(got, []string{r3.ID}) || len(f.r.Held()) != 0 {
		t.Errorf("children %v", got)
	}
}

func TestAReplyHeldALevelUpKeepsItsOwnRepliesWaitingAndTheyComeWithIt(t *testing.T) {
	f := feed(t)
	p := f.send(t, f.o, "The post", "")
	c1 := f.send(t, f.c, "you are a stupid bitch", p.ID)
	// The writer replies under their own held comment; the others hold the comment, so the reply waits.
	r2 := f.send(t, f.c, "and a reply", c1.ID)
	if f.r.ChildCount(c1.ID) != 0 {
		t.Error("shown under a held comment")
	}
	if _, ok := f.r.Message(r2.ID); ok {
		t.Error("shown")
	}
	if err := f.o.Approve(c1.ID); err != nil {
		t.Fatal(err)
	}
	f.settle()
	if got := ids(f.r.Children(c1.ID)); !slices.Equal(got, []string{r2.ID}) {
		t.Errorf("children %v", got)
	}
}

func TestDeletingACommentLeavesItsRepliesUnderAPlaceholder(t *testing.T) {
	f := feed(t)
	p := f.send(t, f.o, "The post", "")
	c1 := f.send(t, f.c, "a comment", p.ID)
	lone := f.send(t, f.c, "a lone comment", p.ID)
	r2 := f.send(t, f.o, "a reply", c1.ID)
	var deleted []ChatEvent
	f.r.On(func(e ChatEvent) {
		if _, ok := e.(DeletedEvent); ok {
			deleted = append(deleted, e)
		}
	})
	if f.c.Delete(c1.ID) != nil || f.c.Delete(lone.ID) != nil {
		t.Fatal("not deleted")
	}
	f.settle()
	if len(deleted) != 2 {
		t.Errorf("deleted events %d", len(deleted))
	}
	for _, c := range []*SpaceChat{f.o, f.r, f.c} {
		tr, _ := c.Tree(p.ID)
		if len(tr.Children) != 1 || tr.Children[0].ID != c1.ID || tr.Children[0].Message != nil {
			t.Fatalf("tree %s", JSON(shape(tr)))
		}
		if tr.Children[0].Children[0].ID != r2.ID || c.ChildCount(c1.ID) != 1 || c.ReplyCount(p.ID) != 1 {
			t.Errorf("under the placeholder %s", JSON(shape(tr)))
		}
		if _, ok := c.Tree(lone.ID); ok {
			t.Error("a deleted message with nothing under it is in the tree")
		}
	}
	// A placeholder may still be answered.
	if r2b := f.send(t, f.c, "still here", c1.ID); r2b.Depth != 2 || r2b.Thread != p.ID {
		t.Errorf("under a placeholder %+v", r2b)
	}
	if f.r.ChildCount(c1.ID) != 2 {
		t.Error("a reply to a placeholder not taken")
	}
}

func TestACommentWithRepliesHeldAfterAnEditThenLetThroughIsInTheTreeOnce(t *testing.T) {
	f := feed(t)
	p := f.send(t, f.o, "The post", "")
	c1 := f.send(t, f.c, "a comment", p.ID)
	f.send(t, f.o, "a reply", c1.ID)
	if err := f.c.Edit(c1.ID, "you are a stupid bitch"); err != nil {
		t.Fatal(err)
	}
	f.settle()
	if tr, _ := f.r.Tree(p.ID); len(tr.Children) != 1 || tr.Children[0].Message != nil {
		t.Errorf("held: its reply stays, under a placeholder: %s", JSON(shape(tr)))
	}
	if err := f.o.Approve(c1.ID); err != nil {
		t.Fatal(err)
	}
	f.settle()
	for _, c := range []*SpaceChat{f.o, f.r} {
		tr, _ := c.Tree(p.ID)
		if len(tr.Children) != 1 || tr.Children[0].Message == nil || tr.Children[0].Message.Text != "you are a stupid bitch" {
			t.Fatalf("tree %s", JSON(shape(tr)))
		}
		if len(tr.Children[0].Children) != 1 {
			t.Errorf("children %s", JSON(shape(tr)))
		}
	}
	// Said again after its deletion: no longer a placeholder either.
	g := bareChat("me", FirstRoster("", KindText))
	g.take(msg("p", "x", "post", 1))
	c := msg("c", "x", "comment", 2)
	c.Thread, c.Parent = "p", "p"
	g.take(c)
	r := msg("r", "x", "reply", 3)
	r.Thread, r.Parent = "p", "c"
	g.take(r)
	g.drop("c")
	if _, ok := g.gone["c"]; !ok {
		t.Fatal("no placeholder")
	}
	again := msg("c", "x", "comment", 2)
	again.Thread, again.Parent = "p", "p"
	g.take(again)
	if tr, _ := g.Tree("p"); len(g.gone) != 0 || len(g.goneOrder) != 0 || len(tr.Children) != 1 || tr.Children[0].Message == nil {
		t.Errorf("said again: %s", JSON(shape(tr)))
	}
}

func TestReactionsSignedOnceAPersonAnEmojiTakenBackAndHandedToANewcomer(t *testing.T) {
	f := feed(t)
	p := f.send(t, f.o, "The post", "")
	c1 := f.send(t, f.c, "a comment", p.ID)
	r2 := f.send(t, f.c, "a reply", c1.ID)
	var heard []ReactionEvent
	f.o.On(func(e ChatEvent) {
		if r, ok := e.(ReactionEvent); ok && r.From == f.r.me {
			heard = append(heard, r)
		}
	})
	for _, err := range []error{f.r.React(r2.ID, "👍"), f.r.React(r2.ID, "👍"), f.c.React(r2.ID, "👍"), f.o.React(p.ID, "🎉")} {
		if err != nil {
			t.Fatal(err)
		}
	}
	f.settle()
	if len(heard) != 1 || heard[0] != (ReactionEvent{r2.ID, f.r.me, "👍", true}) {
		t.Errorf("heard %+v", heard)
	}
	if got := f.o.Reactions(r2.ID); len(got) != 1 || got[0].Emoji != "👍" || got[0].Count != 2 || got[0].Mine {
		t.Errorf("reactions %+v", got)
	}
	got := f.r.Reactions(r2.ID)
	by := slices.Clone(got[0].By)
	slices.Sort(by)
	want := []string{f.r.me, f.c.me}
	slices.Sort(want)
	if !slices.Equal(by, want) || !got[0].Mine {
		t.Errorf("reactions %+v", got)
	}
	if err := f.r.Unreact(r2.ID, "👍"); err != nil {
		t.Fatal(err)
	}
	f.settle()
	if got := f.o.Reactions(r2.ID); len(got) != 1 || !slices.Equal(got[0].By, []string{f.c.me}) {
		t.Errorf("taken back: %+v", got)
	}
	if err := f.r.React(r2.ID, "a b"); err == nil || !strings.HasPrefix(err.Error(), "not a reaction") {
		t.Errorf("a b: %v", err)
	}
	if err := f.r.React("nothing", "👍"); !errors.Is(err, ErrNoSuchMessage) {
		t.Errorf("nothing: %v", err)
	}
	for i := range ReactionsPerPerson {
		if err := f.r.React(c1.ID, "e"+itoa(int64(i))); err != nil {
			t.Fatal(err)
		}
	}
	if err := f.r.React(c1.ID, "e20"); err == nil || !strings.HasPrefix(err.Error(), "too many") {
		t.Errorf("too many: %v", err)
	}
	f.settle()
	// A newcomer is handed the messages, then their reactions, each by its own signature.
	late := f.open(t, generated(t), f.space, "Late")
	f.settle()
	tr, _ := late.Tree(p.ID)
	if len(tr.Children) != 1 || len(tr.Children[0].Children) != 1 || tr.Children[0].Children[0].ID != r2.ID {
		t.Errorf("late tree %s", JSON(shape(tr)))
	}
	if got := late.Reactions(r2.ID); len(got) != 1 || got[0].Emoji != "👍" || !slices.Equal(got[0].By, []string{f.c.me}) {
		t.Errorf("late reactions on r2 %+v", got)
	}
	if got := late.Reactions(p.ID); len(got) != 1 || got[0].Emoji != "🎉" {
		t.Errorf("late reactions on p %+v", got)
	}
	if n := len(late.Reactions(c1.ID)); n != ReactionsPerPerson {
		t.Errorf("late: %d on c1", n)
	}
}

func TestAReplyUnderACommentWakesTheCommentsWriter(t *testing.T) {
	cases := []struct {
		m    Message
		want string
	}{
		{Message{Thread: "p", Parent: "c1"}, "c1"},
		{Message{Thread: "p", Parent: "p"}, "p"},
		{Message{ReplyTo: "q", Thread: "p", Parent: "c1"}, "q"},
		{Message{}, ""},
	}
	for _, c := range cases {
		if got := ParentOf(c.m); got != c.want {
			t.Errorf("ParentOf(%+v) = %q, want %q", c.m, got, c.want)
		}
	}
}
