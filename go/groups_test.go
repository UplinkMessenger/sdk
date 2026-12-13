package uplink

// Groups and channels, and group profiles: held to ../vectors/groups.json, and run against a relay in this process: a
// group's channels share its roster, and a members-only group's one list and one removal cover every channel.

import (
	"bytes"
	"context"
	"encoding/hex"
	"os"
	"slices"
	"strings"
	"testing"
)

func groupsVectors(t *testing.T) Obj {
	t.Helper()
	b, err := os.ReadFile("../vectors/groups.json")
	if err != nil {
		t.Fatal(err)
	}
	v, err := ParseJSON(b)
	if err != nil {
		t.Fatal(err)
	}
	return v.(Obj)
}

func sameJSON(t *testing.T, got, want any, what string) {
	t.Helper()
	if !bytes.Equal(JSON(got), JSON(want)) {
		t.Fatalf("%s:\n got %s\nwant %s", what, JSON(got), JSON(want))
	}
}

func madeOf(sp Space) Obj {
	return Obj{{"chatRoom", sp.ChatRoom()}, {"chatToken", sp.ChatToken()}, {"key", hex.EncodeToString(sp.Key())},
		{"room", sp.Room()}, {"token", sp.Token()}}
}

// sorted answers o with its keys in order, to compare with what the vectors write.
func sorted(o Obj) Obj {
	out := slices.Clone(o)
	slices.SortFunc(out, func(a, b Field) int { return strings.Compare(a.Key, b.Key) })
	return out
}

func TestGroupsVectorsWhatIsMadeFromTheSeeds(t *testing.T) {
	v := groupsVectors(t)
	d := v.Get("derived").(Obj)
	group, err := SpaceFromLink(str(v, "link"))
	if err != nil {
		t.Fatal(err)
	}
	g := madeOf(group)
	g.Set("seed", group.Seed)
	sameJSON(t, sorted(g), sorted(d.Get("group").(Obj)), "group")
	for _, f := range d.Get("channels").(Obj) {
		id := f.Key
		c, err := ChannelSpace(group, id, id)
		if err != nil {
			t.Fatal(err)
		}
		got := madeOf(c)
		got.Set("seed", ChannelSeed(group.Seed, id))
		got.Set("roomFrom", ChannelRoom(group.ChatRoom(), id))
		sameJSON(t, sorted(got), sorted(f.Value.(Obj)), id)
		if c.RosterRoom() != group.ChatRoom() || c.Link() != "" {
			t.Fatalf("%s: its roster is the group's, and it has no link", id)
		}
	}
	m := d.Get("membersOnly").(Obj)
	mg := Space{Seed: str(m, "seed"), Name: "Members", Owner: str(m, "owner"), Kind: KindText, MembersOnly: true}
	if MembersBase(mg.Seed) != str(m, "base") || mg.ChatRoom() != str(m, "chatRoom") {
		t.Fatal("the members-only group")
	}
	c, _ := ChannelSpace(mg, str(m, "channel"), "x")
	if c.ChatRoom() != str(m, "channelRoom") {
		t.Fatal("the members-only channel's room")
	}
	sameJSON(t, sorted(c.MembersJoin()), sorted(m.Get("join").(Obj)), "join")
	gk, _ := hex.DecodeString(str(m, "groupEpochKey"))
	if hex.EncodeToString(ChannelEpochKey(gk, str(m, "channel"))) != str(m, "channelEpochKey") {
		t.Fatal("the channel's epoch key")
	}
	for _, x := range v.Get("outside").([]any) {
		_, ok := OpenGroupProfile(str(x, "packet"), str(x, "room"), str(x, "owner"))
		if ok != (x.(Obj).Get("ok") == true) {
			t.Fatal(str(x, "about"))
		}
	}
}

// inject hands sealed to everyone in room as if from (an id) said it.
func (r *testRelay) inject(room, from string, sealed []byte) {
	rb, _ := hex.DecodeString(room)
	fb, _ := hex.DecodeString(from)
	f := slices.Concat([]byte{KindToRoom}, rb, fb, sealed)
	r.mu.Lock()
	defer r.mu.Unlock()
	for o := range r.rooms[room] {
		o.out <- f
	}
}

func TestGroupsVectorsChannelsAProfileAndWhatAChannelTakes(t *testing.T) {
	v := groupsVectors(t)
	group, _ := SpaceFromLink(str(v, "link"))
	r := newTestRelay(t)
	reader := newTester(t, r, nil)
	reader.open(t, group, nil)
	chats := map[string]*SpaceChat{"group": reader.chat}
	packets := v.Get("packets").([]any)
	next := 0
	for _, x := range v.Get("checks").([]any) {
		c := x.(Obj)
		after, _ := c.Int("after")
		for ; next <= int(after); next++ {
			p := packets[next]
			at := str(p, "in")
			if chats[at] == nil {
				settleGo()
				ch, err := reader.chat.OpenChannel(context.Background(), at)
				if err != nil {
					t.Fatal(err)
				}
				chats[at] = ch
			}
			sp := group
			if at != "group" {
				sp, _ = ChannelSpace(group, at, at)
			}
			sealed, _ := Seal(sp.Key(), []byte(str(p, "text")))
			r.inject(sp.ChatRoom(), str(p, "from"), sealed)
		}
		settleGo()
		about := str(c, "about")
		chat := chats[str(c, "in")]
		var shown []string
		for _, m := range chat.Messages() {
			shown = append(shown, m.ID)
		}
		if want, ok := c.Get("channels").([]any); ok {
			got := []any{}
			for _, ch := range chat.Channels() {
				got = append(got, sorted(ch.Value()))
			}
			ws := []any{}
			for _, w := range want {
				ws = append(ws, sorted(w.(Obj)))
			}
			sameJSON(t, got, ws, "channels: "+about)
		}
		if want, ok := c.Get("profile").(Obj); ok {
			p, _ := chat.Profile()
			sameJSON(t, sorted(p.Value()), sorted(want), "profile: "+about)
		}
		for _, id := range asList(c.Get("shown")) {
			if !slices.Contains(shown, id.(string)) {
				t.Fatalf("%s shown: %s", id, about)
			}
		}
		for _, id := range asList(c.Get("hidden")) {
			if slices.Contains(shown, id.(string)) {
				t.Fatalf("%s not shown: %s", id, about)
			}
		}
		if open, ok := c.Get("open").(Obj); ok {
			for _, f := range open {
				if chat.CommentsOpen(f.Key) != (f.Value == true) {
					t.Fatalf("comments on %s: %s", f.Key, about)
				}
			}
		}
	}
}

func must[T any](t *testing.T) func(T, error) T {
	return func(x T, err error) T {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		return x
	}
}

func TestAGroupListsChannelsAndAProfileAndEachChannelGoesByTheGroupsRoster(t *testing.T) {
	ctx := context.Background()
	r := newTestRelay(t)
	ownerKeys, _ := GenerateKeys()
	group := CreateSpace("A club", ownerKeys)
	owner := newTester(t, r, ownerKeys)
	owner.open(t, group, nil)
	member := newTester(t, r, nil)
	member.open(t, must[Space](t)(SpaceFromLink(group.Link())), nil)
	settleGo()
	ch := func(id, name, kind string) Channel { c := NewChannel(id, name); c.Kind = kind; return c }
	if _, err := member.chat.SetChannels([]Channel{ch("x", "X", "chat")}); err == nil {
		t.Fatal("only the owner sets a group's channels")
	}
	if _, err := owner.chat.SetChannels([]Channel{ch("Not ok", "X", "chat")}); err == nil {
		t.Fatal("not a channel id")
	}
	qa := ch("qa", "Q&A", "posts")
	qa.NoComments, qa.Place = true, 2
	news := ch("news", "News", "posts")
	news.Place = 1
	must[[]Channel](t)(owner.chat.SetChannels([]Channel{ch("general", "General", "chat"), news, qa}))
	must[GroupProfile](t)(owner.chat.SetProfile(GroupProfile{
		Name: "A club", Description: "For people who like things", Topics: []string{"things", "stuff"},
		Links: []ProfileLink{{"web", "https://club.example"}},
	}))
	m := member.chat
	eventuallyIn(t, func() bool { _, ok := m.Profile(); return len(m.Channels()) == 3 && ok })
	var ids []string
	for _, c := range m.Channels() {
		ids = append(ids, c.ID)
	}
	if !slices.Equal(ids, []string{"general", "news", "qa"}) {
		t.Fatal(ids)
	}
	held, ok := OpenGroupProfile(owner.chat.ProfilePacket(), group.ChatRoom(), group.Owner)
	if !ok || !slices.Equal(held.Profile.Topics, []string{"things", "stuff"}) {
		t.Fatal("the profile, read alone")
	}

	open := func(c *SpaceChat, id string) *SpaceChat { return must[*SpaceChat](t)(c.OpenChannel(ctx, id)) }
	oNews, mNews, oQA, mQA := open(owner.chat, "news"), open(m, "news"), open(owner.chat, "qa"), open(m, "qa")
	if _, err := m.OpenChannel(ctx, "nope"); err == nil {
		t.Fatal("no such channel")
	}
	if e, _ := mNews.Channel(); e.Name != "News" {
		t.Fatal(e)
	}
	// In a channel for posts, only those who lead the group post; everyone comments.
	if _, err := mNews.Send("my news"); err == nil || !strings.Contains(err.Error(), "only those who lead the group post") {
		t.Fatal(err)
	}
	post := must[Message](t)(oNews.Send("Big news"))
	settleGo()
	c := must[Message](t)(mNews.SendWith("Nice", SendOptions{Thread: post.ID}))
	eventuallyIn(t, func() bool { k := oNews.Children(post.ID); return len(k) == 1 && k[0].ID == c.ID })
	// In one with comments off, they wait for a switch.
	q := must[Message](t)(oQA.Send("Ask me anything, once I turn comments on"))
	settleGo()
	if mQA.CommentsOpen(q.ID) {
		t.Fatal("comments are off in qa")
	}
	if _, err := mQA.SendWith("first!", SendOptions{Thread: q.ID}); err == nil || !strings.Contains(err.Error(), "comments are turned off") {
		t.Fatal(err)
	}
	if err := oQA.SetComments(q.ID, true); err != nil {
		t.Fatal(err)
	}
	settleGo()
	must[Message](t)(mQA.SendWith("a question", SendOptions{Thread: q.ID}))
	eventuallyIn(t, func() bool { return len(oQA.Children(q.ID)) == 1 })

	// A role given from a channel is given in the group, and every channel holds it.
	mid := member.keys.ID()
	if err := oNews.SetRole(mid, RoleModerator); err != nil {
		t.Fatal(err)
	}
	eventuallyIn(t, func() bool {
		for _, x := range []*SpaceChat{m, mNews, mQA} {
			if x.Roster().RoleOf(mid).ID != RoleModerator {
				return false
			}
		}
		return true
	})
	must[Message](t)(mNews.Send("my news, as a moderator"))
	eventuallyIn(t, func() bool {
		return slices.ContainsFunc(oNews.Messages(), func(x Message) bool { return x.Text == "my news, as a moderator" })
	})

	// A newcomer is handed the channels and the profile with the group's history.
	late := newTester(t, r, nil)
	late.open(t, must[Space](t)(SpaceFromLink(group.Link())), nil)
	eventuallyIn(t, func() bool { p, _ := late.chat.Profile(); return len(late.chat.Channels()) == 3 && p.Name == "A club" })
	// A channel is opened from its group only.
	if _, err := OpenChat(ctx, late.hub, must[Space](t)(ChannelSpace(group, "general", "g")), "x"); err == nil {
		t.Fatal("a channel opened on its own")
	}
	// Closing a group closes its channels.
	_ = owner.chat.Close()
	if len(owner.chat.channelChats()) != 0 {
		t.Fatal("the group's channels stay open")
	}
}

func TestAMembersOnlyGroupsOneListCoversEveryChannelAndARemovalShutsTheRemovedOutOfAll(t *testing.T) {
	ctx := context.Background()
	r := newTestRelay(t)
	ownerKeys, _ := GenerateKeys()
	group := CreateMembersOnlySpace("Members", ownerKeys)
	host := newTester(t, r, ownerKeys)
	host.open(t, group, nil)
	alice := newTester(t, r, nil)
	mustList(t)(host.chat.AddMembers([]string{alice.keys.PublicHex()}))
	must[[]Channel](t)(host.chat.SetChannels([]Channel{NewChannel("general", "General"), NewChannel("news", "News")}))
	alice.openInvite(t)
	a := alice.chat
	eventuallyIn(t, func() bool { return len(a.Channels()) == 2 })
	hostGeneral := must[*SpaceChat](t)(host.chat.OpenChannel(ctx, "general"))
	aliceGeneral := must[*SpaceChat](t)(a.OpenChannel(ctx, "general"))
	removed := make(chan bool, 4)
	aliceGeneral.On(func(e ChatEvent) {
		if _, ok := e.(RemovedEvent); ok {
			removed <- true
		}
	})
	must[Message](t)(hostGeneral.Send("welcome"))
	settleGo()
	must[Message](t)(aliceGeneral.Send("thanks"))
	textsOf := func(c *SpaceChat) []string {
		var out []string
		for _, m := range c.Messages() {
			out = append(out, m.Text)
		}
		return out
	}
	both := []string{"welcome", "thanks"}
	eventuallyIn(t, func() bool {
		return slices.Equal(textsOf(hostGeneral), both) && slices.Equal(textsOf(aliceGeneral), both)
	})
	// What is said in a channel is sealed with the channel's own key of the epoch, not the group's.
	room := must[Space](t)(ChannelSpace(group, "general", "g")).ChatRoom()
	st := host.chat.MembersState()
	var groupKeys [][]byte
	for _, x := range st.Get("x").([]any) {
		k, _ := hex.DecodeString(x.([]any)[1].(string))
		groupKeys = append(groupKeys, k)
	}
	n := 0
	for _, f := range r.framesFrom(0) {
		if f.room != room {
			continue
		}
		n++
		if e, _ := FrameEpoch(f.payload); e < 1 {
			t.Fatal("a channel's frame under epoch 0")
		}
		for _, k := range groupKeys {
			if OpenFrame(k, f.payload) != nil {
				t.Fatal("a channel's frame opens with a group key")
			}
		}
	}
	if n == 0 {
		t.Fatal("nothing said in the channel")
	}
	// Removed: out of the group and every channel at once, and nothing said after opens with what they held.
	var held [][]byte
	for _, k := range groupKeys {
		held = append(held, ChannelEpochKey(k, "general"))
	}
	mustList(t)(host.chat.RemoveMember(alice.keys.ID()))
	eventuallyIn(t, func() bool { return alice.removed() && len(removed) > 0 })
	from := r.count()
	must[Message](t)(hostGeneral.Send("after"))
	settleGo()
	for _, f := range r.framesFrom(from) {
		if f.room != room {
			continue
		}
		for _, k := range held {
			if OpenFrame(k, f.payload) != nil {
				t.Fatal("a removed member opens what is said after")
			}
		}
	}
}
