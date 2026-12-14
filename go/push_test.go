package uplink

// Pushes as ../vectors/push.json holds every Uplink library to them (js/test/push.test.ts), and a chat's side of them
// against a hub of the test's own.

import (
	"context"
	"encoding/base64"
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

func pushVectors(t *testing.T) Obj {
	t.Helper()
	b, err := os.ReadFile("../vectors/push.json")
	if err != nil {
		t.Fatal(err)
	}
	v, err := ParseJSON(b)
	if err != nil {
		t.Fatal(err)
	}
	return v.(Obj)
}

// plain answers v as encoding/json reads it, for comparing JSON whatever its keys' order.
func plain(t *testing.T, v any) any {
	t.Helper()
	var out any
	if err := json.Unmarshal(JSON(v), &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func hintJSON(h Hint) Obj {
	kinds := []any{}
	for _, k := range h.Kinds {
		kinds = append(kinds, string(k))
	}
	to := []any{}
	for _, x := range h.To {
		to = append(to, x)
	}
	opt := func(s string) any {
		if s == "" {
			return nil
		}
		return s
	}
	return Obj{{"id", h.ID}, {"from", h.From}, {"n", h.Name}, {"at", h.At}, {"kinds", kinds}, {"to", to}, {"rp", opt(h.ReplyTo)}, {"th", opt(h.Thread)}}
}

func kindsOf(v any) []PushKind {
	var out []PushKind
	for _, k := range v.([]any) {
		out = append(out, PushKind(k.(string)))
	}
	return out
}

func strs(v any) []string {
	out := []string{}
	for _, x := range v.([]any) {
		out = append(out, x.(string))
	}
	return out
}

func pushKeysOfVectors(t *testing.T, v Obj) PushKeys {
	key, _ := hex.DecodeString(v.Get("key").(string))
	return PushKeysOf(key)
}

func TestPushKeysAndBucketsAreTheVectors(t *testing.T) {
	v := pushVectors(t)
	p := pushKeysOfVectors(t, v)
	if p.Scope != v.Get("scope") || p.Token != v.Get("token") || hex.EncodeToString(p.HintKey) != v.Get("hint_key") || hex.EncodeToString(p.ReplyKey) != v.Get("reply_key") {
		t.Fatalf("keys: %+v", p)
	}
	for _, b := range v.Get("buckets").([]any) {
		b := b.(Obj)
		want, _ := b.Count("bucket")
		if got := p.Bucket(b.Get("id").(string)); uint64(got) != want {
			t.Errorf("bucket of %s: %d, not %d", b.Get("id"), got, want)
		}
	}
	space, err := SpaceFromLink(v.Get("space_link").(string))
	if err != nil || PushKeysOf(space.Key()).Scope != p.Scope {
		t.Errorf("the space's own: %v", err)
	}
}

func TestHintsSealByteForByteAndOpen(t *testing.T) {
	v := pushVectors(t)
	p := pushKeysOfVectors(t, v)
	for _, c := range v.Get("sealed").([]any) {
		c := c.(Obj)
		about := c.Get("about").(string)
		signer, _ := KeysFromHex(c.Get("signer").(string))
		in := c.Get("hint").(Obj)
		at, _ := in.Count("at")
		rp, _ := in.Str("rp")
		th, _ := in.Str("th")
		h := Hint{ID: in.Get("id").(string), Name: in.Get("n").(string), At: at, Kinds: kindsOf(in.Get("kinds")), To: strs(in.Get("to")), ReplyTo: rp, Thread: th}
		nonce, _ := hex.DecodeString(c.Get("nonce").(string))
		sealed, err := SealHintWithNonce(p, signer, h, nonce)
		if err != nil {
			t.Fatal(err)
		}
		if got := base64.StdEncoding.EncodeToString(sealed); got != c.Get("h") {
			t.Errorf("%s: sealed %s", about, got)
		}
		if got := plain(t, HintFrame(p, h, sealed)); !reflect.DeepEqual(got, plain(t, c.Get("frame"))) {
			t.Errorf("%s: frame %v", about, got)
		}
		opened, ok := OpenHintBase64(p, c.Get("h").(string))
		if !ok || !reflect.DeepEqual(plain(t, hintJSON(opened)), plain(t, c.Get("opened"))) {
			t.Errorf("%s: opened %v", about, opened)
		}
	}
}

func TestWhatOpensIsTheVectors(t *testing.T) {
	v := pushVectors(t)
	p := pushKeysOfVectors(t, v)
	for _, c := range v.Get("opens").([]any) {
		c := c.(Obj)
		var got any
		if h, ok := OpenHintBase64(p, c.Get("h").(string)); ok {
			got = plain(t, hintJSON(h))
		}
		if want := plain(t, c.Get("opened")); !reflect.DeepEqual(got, want) {
			t.Errorf("%s: %v, not %v", c.Get("about"), got, want)
		}
	}
}

func TestWhatShowsIsTheVectors(t *testing.T) {
	v := pushVectors(t)
	p := pushKeysOfVectors(t, v)
	now, _ := v.Count("now")
	for _, c := range v.Get("shows").([]any) {
		c := c.(Obj)
		r := RosterFromJSON(c.Get("roster"))
		h, ok := OpenHintBase64(p, c.Get("h").(string))
		if r == nil || !ok {
			t.Fatalf("%s: roster %v, hint %v", c.Get("about"), r != nil, ok)
		}
		want, _ := c.Str("shows")
		if got := HintShows(h, c.Get("me").(string), r, kindsOf(c.Get("wants")), now); string(got) != want {
			t.Errorf("%s: %q, not %q", c.Get("about"), got, want)
		}
	}
}

func TestKeptPushKeysAreTheVectors(t *testing.T) {
	v := pushVectors(t)
	key, _ := hex.DecodeString(v.Get("key").(string))
	p := PushKeysOf(key)
	k := v.Get("kept").(Obj)
	if got := string(JSON(p.JSON())); got != k.Get("text").(string) {
		t.Fatalf("kept as %s", got)
	}
	if !reflect.DeepEqual(plain(t, p.JSON()), plain(t, k.Get("json"))) {
		t.Fatal("the kept JSON isn't the vectors'")
	}
	for _, j := range []any{k.Get("json"), func() any { j, _ := ParseJSON([]byte(k.Get("text").(string))); return j }()} {
		if back, ok := PushKeysFromJSON(j); !ok || !reflect.DeepEqual(back, p) {
			t.Fatalf("read back as %+v, %v", back, ok)
		}
	}
	for _, c := range k.Get("refused").([]any) {
		if _, ok := PushKeysFromJSON(c.(Obj).Get("json")); ok {
			t.Fatalf("took %s", c.(Obj).Get("about"))
		}
	}
}

func TestPushFramesAreTheVectors(t *testing.T) {
	v := pushVectors(t)
	p := pushKeysOfVectors(t, v)
	for _, c := range v.Get("registrations").([]any) {
		c := c.(Obj)
		r := c.Get("reg").(Obj)
		reg := PushRegistration{Platform: r.Get("platform").(string), Token: r.Get("token").(string), Wants: kindsOf(r.Get("wants"))}
		reg.Env, _ = r.Str("env")
		reg.App, _ = r.Str("app")
		reg.IOS, _ = r.Str("ios")
		var got any
		if f, err := RegFrame(p, reg, c.Get("me").(string)); err == nil {
			got = plain(t, f)
		}
		if want := plain(t, c.Get("frame")); !reflect.DeepEqual(got, want) {
			t.Errorf("%s: %v, not %v", c.Get("about"), got, want)
		}
	}
	if !reflect.DeepEqual(plain(t, UnregFrame(p.Scope)), plain(t, v.Get("unreg"))) || !reflect.DeepEqual(plain(t, UnregFrame("")), plain(t, v.Get("unreg_all"))) {
		t.Error("unreg frames")
	}
}

// pushHub is a hub of the test's own: one room for everyone in it, push registrations answered ok where it says it
// takes pushes, and every JSON frame with "push" kept, with who sent it.
type pushHub struct {
	url    string
	mu     sync.Mutex
	conns  map[string]*websocket.Conn
	frames []Obj
}

func newPushHub(t *testing.T, push bool) *pushHub {
	h := &pushHub{conns: map[string]*websocket.Conn{}}
	hello := `{"hello":"` + strings.Repeat("ab", 16) + `","v2":true`
	if push {
		hello += `,"push":true`
	}
	hello += "}"
	s := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		c, err := websocket.Accept(w, r, nil)
		if err != nil {
			return
		}
		defer c.CloseNow()
		ctx := context.Background()
		_ = c.Write(ctx, websocket.MessageText, []byte(hello))
		_, b, err := c.Read(ctx)
		if err != nil {
			return
		}
		in, _ := ParseJSON(b)
		id, _ := in.(Obj).Str("id")
		h.mu.Lock()
		h.conns[id] = c
		h.mu.Unlock()
		write := func(typ websocket.MessageType, b []byte) {
			h.mu.Lock()
			defer h.mu.Unlock()
			_ = c.Write(ctx, typ, b)
		}
		write(websocket.MessageText, []byte(`{"ok":true}`))
		for {
			typ, b, err := c.Read(ctx)
			if err != nil {
				return
			}
			if typ == websocket.MessageBinary {
				// A packet to the room: to everyone else in it, from this name.
				if len(b) < 17 || (b[0] != KindToRoom && b[0] != KindToRoomKept && b[0] != KindToRoomOne) {
					continue
				}
				payload := b[17:]
				if b[0] == KindToRoomOne {
					payload = b[33:]
				}
				from, _ := hex.DecodeString(id)
				out := append(append(append([]byte{KindToRoom}, b[1:17]...), from...), payload...)
				h.mu.Lock()
				for other, oc := range h.conns {
					if other != id {
						_ = oc.Write(ctx, websocket.MessageBinary, out)
					}
				}
				h.mu.Unlock()
				continue
			}
			v, _ := ParseJSON(b)
			o, _ := v.(Obj)
			if room, ok := o.Str("join"); ok {
				write(websocket.MessageText, JSON(Obj{{"room", room}, {"ok", true}, {"members", []any{}}}))
				continue
			}
			kind, ok := o.Str("push")
			if !ok {
				continue
			}
			h.mu.Lock()
			h.frames = append(h.frames, append(Obj{{"by", id}}, o...))
			h.mu.Unlock()
			if kind == "reg" || kind == "unreg" {
				a := Obj{{"push", "ok"}, {"about", kind}}
				if s, ok := o.Str("s"); ok {
					a = append(a, Field{"s", s})
				}
				write(websocket.MessageText, JSON(a))
			}
		}
	}))
	t.Cleanup(s.Close)
	h.url = "ws" + strings.TrimPrefix(s.URL, "http")
	return h
}

func (h *pushHub) sent(by, kind string) []Obj {
	h.mu.Lock()
	defer h.mu.Unlock()
	var out []Obj
	for _, f := range h.frames {
		if f.Get("by") == by && f.Get("push") == kind {
			out = append(out, f)
		}
	}
	return out
}

func (h *pushHub) count() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return len(h.frames)
}

func (h *pushHub) chat(t *testing.T, ctx context.Context, keys *Keys, space Space, name string) *SpaceChat {
	t.Helper()
	hub, err := Connect(ctx, h.url, keys, "t")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = hub.Close() })
	c, err := OpenChat(ctx, hub, space, name)
	if err != nil {
		t.Fatal(err)
	}
	return c
}

// eventually waits for ok to hold, a few seconds at most.
func eventually(t *testing.T, what string, ok func() bool) {
	t.Helper()
	for i := 0; i < 200; i++ {
		if ok() {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("never: %s", what)
}

func openedFrom(t *testing.T, p PushKeys, f Obj) Hint {
	t.Helper()
	h, ok := OpenHintBase64(p, f.Get("h").(string))
	if !ok {
		t.Fatal("a hint that doesn't open")
	}
	return h
}

func TestALeadersPostAndAReplyHandTheRelayHintsThatSayNothingButWhomToWake(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	hub := newPushHub(t, true)
	owner, _ := GenerateKeys()
	reader, _ := GenerateKeys()
	space := CreateSpace("Signals", owner)
	chatO := hub.chat(t, ctx, owner, space, "Leader")
	chatR := hub.chat(t, ctx, reader, space, "Reader")
	p := chatO.PushKeys()

	if err := chatO.RegisterPush(ctx, PushRegistration{Platform: "fcm", Token: "tok-1", Wants: []PushKind{LeaderPost, ReplyToMe}}); err != nil {
		t.Fatal(err)
	}
	reg := hub.sent(owner.ID(), "reg")
	want := Obj{{"by", owner.ID()}, {"push", "reg"}, {"s", p.Scope}, {"st", p.Token}, {"p", "fcm"}, {"tok", "tok-1"}, {"w", []any{"lp", "rm"}}, {"rb", p.Bucket(owner.ID())}}
	if len(reg) != 1 || !reflect.DeepEqual(plain(t, reg[0]), plain(t, want)) {
		t.Fatalf("registration: %v", reg)
	}

	post, err := chatO.Send("Long BTC at 97k")
	if err != nil {
		t.Fatal(err)
	}
	eventually(t, "the post's hint", func() bool { return len(hub.sent(owner.ID(), "hint")) == 1 })
	lp := hub.sent(owner.ID(), "hint")[0]
	// The sealed hint (h) is random base64, which may hold any three letters: only the rest is looked at for words.
	bare := slices.DeleteFunc(slices.Clone(lp), func(f Field) bool { return f.Key == "h" })
	if strings.Contains(string(JSON(bare)), "97k") || lp.Has("rb") {
		t.Errorf("the post's frame: %s", JSON(lp))
	}
	h := openedFrom(t, p, lp)
	if h.ID != post.ID || h.From != owner.ID() || !reflect.DeepEqual(h.Kinds, []PushKind{LeaderPost}) || len(h.To) != 0 {
		t.Errorf("the post's hint: %+v", h)
	}
	if HintShows(h, reader.ID(), chatR.Roster(), []PushKind{LeaderPost}, nowMs()) != LeaderPost {
		t.Error("not shown to the reader")
	}

	eventually(t, "the post, heard", func() bool { _, ok := chatR.Message(post.ID); return ok })
	comment, err := chatR.SendWith("Why 97?", SendOptions{Thread: post.ID})
	if err != nil {
		t.Fatal(err)
	}
	eventually(t, "the comment's hint", func() bool { return len(hub.sent(reader.ID(), "hint")) == 1 })
	rm := hub.sent(reader.ID(), "hint")[0]
	if !reflect.DeepEqual(plain(t, rm.Get("rb")), plain(t, []any{p.Bucket(owner.ID())})) {
		t.Errorf("buckets: %v", rm.Get("rb"))
	}
	reply := openedFrom(t, p, rm)
	if reply.ID != comment.ID || !reflect.DeepEqual(reply.To, []string{owner.ID()}) || reply.Thread != post.ID {
		t.Errorf("the comment's hint: %+v", reply)
	}
	if HintShows(reply, owner.ID(), chatO.Roster(), []PushKind{ReplyToMe}, nowMs()) != ReplyToMe {
		t.Error("not shown to the post's writer")
	}

	// A reply to a comment wakes the comment's writer: the parent's, at any depth.
	eventually(t, "the comment, heard", func() bool { _, ok := chatO.Message(comment.ID); return ok })
	answer, err := chatO.SendWith("Support", SendOptions{Thread: post.ID, ReplyTo: comment.ID})
	if err != nil {
		t.Fatal(err)
	}
	eventually(t, "the answer's hint", func() bool { return len(hub.sent(owner.ID(), "hint")) == 2 })
	back := openedFrom(t, p, hub.sent(owner.ID(), "hint")[1])
	if back.ID != answer.ID || !reflect.DeepEqual(back.To, []string{reader.ID()}) || !reflect.DeepEqual(back.Kinds, []PushKind{ReplyToMe}) {
		t.Errorf("the answer's hint: %+v", back)
	}

	// A member's own post wakes nobody; nor does a comment answering oneself; nor what the automod holds.
	before := hub.count()
	if _, err := chatR.Send("gm"); err != nil {
		t.Fatal(err)
	}
	if _, err := chatO.SendWith("me again", SendOptions{Thread: post.ID, ReplyTo: post.ID}); err != nil {
		t.Fatal(err)
	}
	held, err := chatR.SendWith("you are a stupid bitch", SendOptions{Thread: post.ID})
	if err != nil || held.Automod == nil || held.Automod.Action != AutomodHold {
		t.Fatalf("held: %v %+v", err, held.Automod)
	}
	if _, err := chatR.SendWith("kill yourself", SendOptions{Thread: post.ID}); err == nil || !strings.Contains(err.Error(), "blocked by the automod: ") {
		t.Errorf("blocked: %v", err)
	}
	if err := chatO.UnregisterPush(ctx); err != nil {
		t.Fatal(err)
	}
	if n := hub.count(); n != before+1 || !reflect.DeepEqual(plain(t, hub.sent(owner.ID(), "unreg")[0]), plain(t, Obj{{"by", owner.ID()}, {"push", "unreg"}, {"s", p.Scope}})) {
		t.Errorf("frames after: %d, not %d", n, before+1)
	}
}

func TestPutOutOfTheSpaceADeviceTakesItselfOffItsPushes(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	hub := newPushHub(t, true)
	owner, _ := GenerateKeys()
	reader, _ := GenerateKeys()
	space := CreateSpace("Kick", owner)
	chatO := hub.chat(t, ctx, owner, space, "Owner")
	chatR := hub.chat(t, ctx, reader, space, "Reader")
	removed := chatR.Expect(func(e ChatEvent) bool { _, ok := e.(RemovedEvent); return ok })
	if err := chatO.Remove(reader.ID()); err != nil {
		t.Fatal(err)
	}
	if _, err := removed(ctx); err != nil {
		t.Fatal(err)
	}
	eventually(t, "the unregistering", func() bool { return len(hub.sent(reader.ID(), "unreg")) == 1 })
	if s := hub.sent(reader.ID(), "unreg")[0].Get("s"); s != chatR.PushKeys().Scope {
		t.Errorf("unregistered from %v", s)
	}
}

func TestARelayThatSendsNoPushesIsToldNothing(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	hub := newPushHub(t, false)
	owner, _ := GenerateKeys()
	chat := hub.chat(t, ctx, owner, CreateSpace("Plain", owner), "Leader")
	if _, err := chat.Send("A post"); err != nil {
		t.Fatal(err)
	}
	err := chat.RegisterPush(ctx, PushRegistration{Platform: "apns", Token: strings.Repeat("ab", 32), Wants: []PushKind{LeaderPost}})
	if err == nil || !strings.Contains(err.Error(), "sends no pushes") {
		t.Errorf("registered: %v", err)
	}
	time.Sleep(50 * time.Millisecond)
	if n := hub.count(); n != 0 {
		t.Errorf("%d push frames", n)
	}
}
