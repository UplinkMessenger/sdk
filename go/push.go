package uplink

// Push notifications that say nothing (PROTOCOL.md, "Push"; core/src/push.rs): a device registers its APNs or FCM token
// with the relay for a space, and whoever writes there hands the relay a hint with the message: what kind it is (a
// leader's post, a reply) and, sealed so only the space's members can open it, the message's id and who wrote it. Never
// its words.
//
// The relay learns who registered and that something was said; of a reply, only a bucket (one byte of a keyed hash) of
// whoever is answered, and wakes every device in it that wants replies. Each opens the hint ([OpenHint]) and shows it
// only where [HintShows] says so.
//
// Every name here comes from one key ([PushKeysOf]): the space's key today. A space whose members' key turns when
// someone is put out (members-only spaces) moves its pushes with it, and the removed device is left registered where
// nobody hints any more.

import (
	"context"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"
	"unicode/utf8"
)

const (
	// HintKind is the packet kind a hint is signed as.
	HintKind = "push"
	// HintToMost is the most people a reply hint names, and buckets it carries.
	HintToMost = 8
	// HintPad: a sealed hint's text is padded with spaces to a multiple of this many bytes, so its size says little.
	HintPad = 256
	// TokenMost is the longest device token taken.
	TokenMost = 4096
)

// PushKind is what a device wants to be woken for.
type PushKind string

const (
	// LeaderPost is a post by a leader ([IsLeader]): "lp" on the wire.
	LeaderPost PushKind = "leaderPost"
	// ReplyToMe is an answer to something this install wrote: "rm" on the wire.
	ReplyToMe PushKind = "replyToMe"
)

var pushKinds = []PushKind{LeaderPost, ReplyToMe}

// Wire answers its word on the wire.
func (k PushKind) Wire() string {
	switch k {
	case LeaderPost:
		return "lp"
	case ReplyToMe:
		return "rm"
	}
	return ""
}

func pushKindOfWire(w string) (PushKind, bool) {
	switch w {
	case "lp":
		return LeaderPost, true
	case "rm":
		return ReplyToMe, true
	}
	return "", false
}

// PushKeys is everything a space's pushes are named and sealed with, made from one key.
type PushKeys struct {
	// Scope is what the relay knows the registrations and hints of this key by (16 bytes as hex).
	Scope string
	// Token is what lets one register or hint in the scope (32 bytes as hex): the relay keeps its hash, as a room's.
	Token string
	// HintKey is what a hint is sealed with.
	HintKey []byte
	// ReplyKey is what a reply's bucket is a keyed hash under.
	ReplyKey []byte
}

// PushKeysOf answers the names made from key (a space's key, or the members' key where a space has one).
func PushKeysOf(key []byte) PushKeys {
	return PushKeys{
		Scope:    hex.EncodeToString(Derive(key, "push scope")[:16]),
		Token:    hex.EncodeToString(Derive(key, "push token")),
		HintKey:  Derive(key, "push hint"),
		ReplyKey: Derive(key, "push reply"),
	}
}

// JSON answers the keys as an app keeps them, to open hints where the chat isn't open (a background push handler):
// {"v":1,"s":scope,"t":token,"h":hint key,"r":reply key}, all lowercase hex, in that order. Read back with
// [PushKeysFromJSON].
//
// It holds no message key: the hint key opens only hints, and the token only registers. Keep it in place of the
// space's key, which opens every message; it is still a secret, so keep it in the device's secure store (Keychain,
// Keystore). In a members-only space it changes when the members' key turns ([PushKeysEvent]): keep the newest.
func (p PushKeys) JSON() Obj {
	return Obj{{"v", int64(1)}, {"s", p.Scope}, {"t", p.Token}, {"h", hex.EncodeToString(p.HintKey)},
		{"r", hex.EncodeToString(p.ReplyKey)}}
}

// PushKeysFromJSON reads the keys [PushKeys.JSON] kept ([ParseJSON]); false where j isn't exactly that: v 1, s 32
// lowercase hex digits, t, h and r 64 each, and nothing else.
func PushKeysFromJSON(j any) (PushKeys, bool) {
	o, ok := j.(Obj)
	if !ok || len(o) != 5 {
		return PushKeys{}, false
	}
	if v, ok := o.Int("v"); !ok || v != 1 {
		return PushKeys{}, false
	}
	s, _ := o.Str("s")
	t, _ := o.Str("t")
	h, _ := o.Str("h")
	r, _ := o.Str("r")
	if !isHex(s, 32) || !isHex(t, 64) || !isHex(h, 64) || !isHex(r, 64) {
		return PushKeys{}, false
	}
	hk, _ := hex.DecodeString(h)
	rk, _ := hex.DecodeString(r)
	return PushKeys{Scope: s, Token: t, HintKey: hk, ReplyKey: rk}, true
}

// Bucket answers the bucket id's replies are pushed to: the first byte of HMAC-SHA256 of the id under the reply key.
func (p PushKeys) Bucket(id string) int { return int(HMAC(p.ReplyKey, []byte(id))[0]) }

// Buckets answers the buckets of ids: sorted, each once, [HintToMost] at most.
func (p PushKeys) Buckets(ids []string) []int {
	b := []int{}
	for _, id := range ids {
		b = append(b, p.Bucket(id))
	}
	slices.Sort(b)
	b = slices.Compact(b)
	if len(b) > HintToMost {
		b = b[:HintToMost]
	}
	return b
}

// Hint is what a hint says, sealed: the message it is of, and why a device might be woken for it. No words.
type Hint struct {
	// ID is the message's id.
	ID string
	// From is who signed it (the message's writer). Ignored when sealing: the signer's.
	From string
	// Name is the name its writer wrote under.
	Name string
	// At is when the message was written.
	At uint64
	// Kinds is why it may wake someone, in the order said, each once.
	Kinds []PushKind
	// To is whoever it answers (ReplyToMe): sorted, each once, [HintToMost] at most.
	To []string
	// ReplyTo is the message it replies to; "" for none.
	ReplyTo string
	// Thread is the post whose thread it is in; "" for none.
	Thread string
}

func onceKinds(ks []PushKind) []PushKind {
	out := []PushKind{}
	for _, k := range ks {
		if !slices.Contains(out, k) {
			out = append(out, k)
		}
	}
	return out
}

func wires(ks []PushKind) []any {
	out := []any{}
	for _, k := range onceKinds(ks) {
		out = append(out, k.Wire())
	}
	return out
}

// Fields answers its fields as signed, in this order: id, at, n, w, to, then rp and th where there are.
func (h Hint) Fields() Obj {
	to := slices.Clone(h.To)
	slices.Sort(to)
	to = slices.Compact(to)
	if len(to) > HintToMost {
		to = to[:HintToMost]
	}
	list := []any{}
	for _, t := range to {
		list = append(list, t)
	}
	f := Obj{{"id", h.ID}, {"at", h.At}, {"n", cutText(h.Name, NameMost)}, {"w", wires(h.Kinds)}, {"to", list}}
	if h.ReplyTo != "" {
		f = append(f, Field{"rp", h.ReplyTo})
	}
	if h.Thread != "" {
		f = append(f, Field{"th", h.Thread})
	}
	return f
}

// hintMessageID answers an id of a message as a hint names it: 1 to 64 characters.
func hintMessageID(v any) (string, bool) {
	s, ok := v.(string)
	if !ok || s == "" || utf8.RuneCountInString(s) > 64 {
		return "", false
	}
	return s, true
}

func hintOf(f Obj, from string) (Hint, bool) {
	id, ok := hintMessageID(f.Get("id"))
	at, okAt := timeIn(f, "at")
	n, okN := f.Str("n")
	w, okW := f.Get("w").([]any)
	to, okTo := f.Get("to").([]any)
	if !ok || !okAt || !okN || !okW || !okTo || len(to) > HintToMost {
		return Hint{}, false
	}
	var kinds []PushKind
	for _, x := range w {
		if s, ok := x.(string); ok {
			if k, ok := pushKindOfWire(s); ok && !slices.Contains(kinds, k) {
				kinds = append(kinds, k)
			}
		}
	}
	if len(kinds) == 0 {
		return Hint{}, false
	}
	ids := []string{}
	for _, x := range to {
		s, ok := x.(string)
		if !ok || !isID(s) {
			return Hint{}, false
		}
		ids = append(ids, s)
	}
	rp, _ := hintMessageID(f.Get("rp"))
	th, _ := hintMessageID(f.Get("th"))
	return Hint{ID: id, From: from, Name: cutText(n, NameMost), At: at, Kinds: kinds, To: ids, ReplyTo: rp, Thread: th}, true
}

// HintText answers the text a hint is sealed as: its signed packet, then spaces to a multiple of [HintPad] bytes.
func HintText(p PushKeys, signer *Keys, h Hint) string {
	t := SignPacket(signer, p.Scope, HintKind, h.Fields())
	return t + strings.Repeat(" ", (HintPad-len(t)%HintPad)%HintPad)
}

// SealHint answers h signed by signer and sealed for the space's members: what goes to the relay as the frame's "h".
func SealHint(p PushKeys, signer *Keys, h Hint) ([]byte, error) {
	return Seal(p.HintKey, []byte(HintText(p, signer, h)))
}

// SealHintWithNonce is [SealHint] with a nonce of the caller's: for test vectors only.
func SealHintWithNonce(p PushKeys, signer *Keys, h Hint, nonce []byte) ([]byte, error) {
	return SealWithNonce(p.HintKey, nonce, []byte(HintText(p, signer, h)))
}

// OpenHint answers what a sealed hint says, where it was sealed with these keys and signed by its writer.
func OpenHint(p PushKeys, sealed []byte) (Hint, bool) {
	clear := Open(p.HintKey, sealed)
	if clear == nil || !utf8.Valid(clear) {
		return Hint{}, false
	}
	f, writer, ok := OpenSigned(strings.TrimRight(string(clear), " "), HintKind, p.Scope)
	if !ok {
		return Hint{}, false
	}
	return hintOf(f, writer)
}

// OpenHintBase64 is [OpenHint] of a push's "h", as the relay hands it on (standard base64).
func OpenHintBase64(p PushKeys, h string) (Hint, bool) {
	b, err := base64.StdEncoding.Strict().DecodeString(h)
	if err != nil {
		return Hint{}, false
	}
	return OpenHint(p, b)
}

// IsLeader answers whether id leads the space: its owner, or someone who may post and whose role outranks the one
// newcomers get. In a feed that is whoever posts; in an open chat, its moderators and admins.
func IsLeader(r *Roster, id string) bool {
	if r.IsOwner(id) {
		return true
	}
	// Nobody is ever named "": its role is the one newcomers get.
	return r.Can(id, PermChat) && r.RoleOf(id).Rank > r.RoleOf("").Rank
}

// ParentOf answers the message a message answers, whose writer a reply wakes: the one it replies to, else the comment
// or reply it is under (Parent), else the post whose thread it is in; "" for none.
func ParentOf(m Message) string {
	if m.ReplyTo != "" {
		return m.ReplyTo
	}
	if m.Parent != "" {
		return m.Parent
	}
	return m.Thread
}

// HintShows answers whether a device that is me, holds roster and wants wants shows h, and as what ("" where it
// doesn't): a reply to it first, then a leader's post. Never its own, a banned writer's, or one dated more than 5
// minutes after now (milliseconds).
func HintShows(h Hint, me string, roster *Roster, wants []PushKind, now uint64) PushKind {
	if h.From == me || roster.Banned[h.From] || h.At > now+aheadMost {
		return ""
	}
	if slices.Contains(wants, ReplyToMe) && slices.Contains(h.Kinds, ReplyToMe) && slices.Contains(h.To, me) {
		return ReplyToMe
	}
	if slices.Contains(wants, LeaderPost) && slices.Contains(h.Kinds, LeaderPost) && h.Thread == "" && IsLeader(roster, h.From) {
		return LeaderPost
	}
	return ""
}

// PushRegistration is a device's registration for a space's pushes.
type PushRegistration struct {
	// Platform is "apns" or "fcm".
	Platform string
	// Token is the token APNs or FCM gave the app.
	Token string
	// Wants is what it wants to be woken for.
	Wants []PushKind
	// Env, APNs only: "sandbox" or "production" (the relay's default where "").
	Env string
	// App, APNs only: the app's bundle id, the push's topic.
	App string
	// IOS, APNs only: "bg" (a background push, the default) or "nse" (an alert a notification service extension opens).
	IOS string
}

// TokenOK answers whether a device token can be one: 1 to [TokenMost] printable ASCII characters, no spaces.
func TokenOK(t string) bool {
	if t == "" || len(t) > TokenMost {
		return false
	}
	for i := 0; i < len(t); i++ {
		if t[i] < 0x21 || t[i] > 0x7e {
			return false
		}
	}
	return true
}

// RegFrame answers the frame that registers this device, of the install me, for p's scope: with me's reply bucket where
// it wants replies.
func RegFrame(p PushKeys, reg PushRegistration, me string) (Obj, error) {
	if !TokenOK(reg.Token) {
		return nil, fmt.Errorf("a device token is 1 to %d printable characters", TokenMost)
	}
	if reg.Platform != "apns" && reg.Platform != "fcm" {
		return nil, errors.New("a platform is apns or fcm")
	}
	var wants []PushKind
	for _, k := range pushKinds {
		if slices.Contains(reg.Wants, k) {
			wants = append(wants, k)
		}
	}
	if len(wants) == 0 {
		return nil, errors.New("nothing to be woken for")
	}
	f := Obj{{"push", "reg"}, {"s", p.Scope}, {"st", p.Token}, {"p", reg.Platform}, {"tok", reg.Token}, {"w", wires(wants)}}
	if slices.Contains(wants, ReplyToMe) {
		f = append(f, Field{"rb", p.Bucket(me)})
	}
	for _, x := range []Field{{"env", reg.Env}, {"app", reg.App}, {"ios", reg.IOS}} {
		if x.Value != "" {
			f = append(f, x)
		}
	}
	return f, nil
}

// UnregFrame answers the frame that unregisters this device: from one scope, or from every one where scope is ""
// (signing out).
func UnregFrame(scope string) Obj {
	if scope == "" {
		return Obj{{"push", "unreg"}}
	}
	return Obj{{"push", "unreg"}, {"s", scope}}
}

// HintFrame answers the frame that hands the relay a hint: its kinds and buckets in the clear, the rest sealed.
func HintFrame(p PushKeys, h Hint, sealed []byte) Obj {
	f := Obj{{"push", "hint"}, {"s", p.Scope}, {"st", p.Token}, {"w", wires(h.Kinds)}}
	if slices.Contains(h.Kinds, ReplyToMe) {
		rb := []any{}
		for _, b := range p.Buckets(h.To) {
			rb = append(rb, b)
		}
		f = append(f, Field{"rb", rb})
	}
	return append(f, Field{"h", base64.StdEncoding.EncodeToString(sealed)})
}

// HintFor answers the hint for a message me just sent, where it may wake anyone: a leader's post, or a reply to
// parentWriter (the writer of [ParentOf], where that message is held here and isn't me's; "" for none).
func HintFor(m Message, me string, roster *Roster, parentWriter string) (Hint, bool) {
	var kinds []PushKind
	if m.Thread == "" && IsLeader(roster, me) {
		kinds = append(kinds, LeaderPost)
	}
	to := []string{}
	if parentWriter != "" && parentWriter != me && isID(parentWriter) {
		to = append(to, parentWriter)
		kinds = append(kinds, ReplyToMe)
	}
	if len(kinds) == 0 {
		return Hint{}, false
	}
	return Hint{ID: m.ID, From: me, Name: m.Name, At: m.At, Kinds: kinds, To: to, ReplyTo: m.ReplyTo, Thread: m.Thread}, true
}

// AskRelay says frame (a "reg" or "unreg") and waits for the relay's answer: {"push":"ok"} or {"push":"err"} about it.
// [ErrRefused] where the relay doesn't send pushes (its hello didn't say "push") or refuses.
func AskRelay(ctx context.Context, hub *Hub, frame Obj) error {
	if !hub.Info().Push {
		return refused("this relay sends no pushes")
	}
	if _, has := ctx.Deadline(); !has {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
	}
	about, _ := frame.Str("push")
	scope, hasScope := frame.Str("s")
	answer := expect(&hub.events, func(e HubEvent) (bool, bool, error) {
		switch x := e.(type) {
		case ClosedEvent:
			return false, false, ErrClosed
		case TextEvent:
			a, _ := x.JSON.Str("about")
			s, hasS := x.JSON.Str("s")
			if a != about || s != scope || hasS != hasScope {
				return false, false, nil
			}
			switch x.JSON.Get("push") {
			case "ok":
				return true, true, nil
			case "err":
				why, _ := x.JSON.Str("err")
				if why == "" {
					why = "push"
				}
				return false, false, refused(why)
			}
		}
		return false, false, nil
	})
	if err := hub.SendJSON(frame); err != nil {
		return err
	}
	_, err := answer(ctx)
	return err
}

// UnregisterAllPush takes this device off every space's pushes: for signing out, before the hub is closed.
func UnregisterAllPush(ctx context.Context, hub *Hub) error {
	return AskRelay(ctx, hub, UnregFrame(""))
}

// --- a chat's pushes -------------------------------------------------------------------------------------------------

// pushKey is the key this space's pushes are named and sealed with ([PushKeysOf]): the space's key. A space whose
// members' key turns when someone is put out (members-only spaces) names that one here, so the removed are left
// registered where nobody hints any more.
//
// In a members-only space, the newest epoch's key held: a removed member is never given the next, so the hints said
// after are named and sealed where they are not.
func (c *SpaceChat) pushKey() []byte {
	if c.mo != nil {
		c.mo.mu.Lock()
		k := c.mo.key(c.mo.st.NewestKey())
		c.mo.mu.Unlock()
		if k != nil {
			return k
		}
	}
	return c.space.Key()
}

// pushRegistered is this device's push registration and the scope it was made in, to make again when a members-only
// space's key turns.
type pushRegistered struct {
	reg   PushRegistration
	scope string
}

// followPushKey tells of the new push keys ([PushKeysEvent]) where a members-only space's key turned and, where this
// device registered for the space's pushes, registers it in the new scope and takes it out of the old, where nobody
// hints any more.
func (c *SpaceChat) followPushKey() {
	p := c.PushKeys()
	c.pushMu.Lock()
	turned := c.pushScope != "" && c.pushScope != p.Scope
	if turned {
		c.pushScope = p.Scope
	}
	c.pushMu.Unlock()
	if turned {
		c.events.emit(PushKeysEvent{p})
	}
	if c.hub == nil || !c.hub.Info().Push {
		return
	}
	c.pushMu.Lock()
	defer c.pushMu.Unlock()
	if c.pushReg == nil || c.pushReg.scope == p.Scope {
		return
	}
	f, err := RegFrame(p, c.pushReg.reg, c.me)
	if err != nil {
		return
	}
	_ = c.hub.SendJSON(UnregFrame(c.pushReg.scope))
	_ = c.hub.SendJSON(f)
	c.pushReg.scope = p.Scope
}

// PushKeys answers what this space's pushes are named and sealed with: for opening a pushed hint ([OpenHint]).
func (c *SpaceChat) PushKeys() PushKeys { return PushKeysOf(c.pushKey()) }

// RegisterPush registers this device for the space's pushes, and waits for the relay to take it. [ErrRefused] where the
// relay sends no pushes or refuses. Register again whenever the token changes.
func (c *SpaceChat) RegisterPush(ctx context.Context, reg PushRegistration) error {
	p := c.PushKeys()
	f, err := RegFrame(p, reg, c.me)
	if err != nil {
		return err
	}
	if err := AskRelay(ctx, c.hub, f); err != nil {
		return err
	}
	c.pushMu.Lock()
	c.pushReg = &pushRegistered{reg, p.Scope}
	c.pushMu.Unlock()
	return nil
}

// UnregisterPush takes this device off the space's pushes. [UnregisterAllPush] takes it off every space's, for
// signing out.
func (c *SpaceChat) UnregisterPush(ctx context.Context) error {
	c.pushMu.Lock()
	c.pushReg = nil
	c.pushMu.Unlock()
	return AskRelay(ctx, c.hub, UnregFrame(c.PushKeys().Scope))
}

// hint hands the relay the hint for m, just sent, where the relay takes hints and m may wake anyone. A hint that
// doesn't go never fails the send.
func (c *SpaceChat) hint(m Message) {
	if c.hub == nil || !c.hub.Info().Push {
		return
	}
	c.mu.Lock()
	parent := ""
	if id := ParentOf(m); id != "" {
		if p, ok := c.byID[id]; ok {
			parent = p.From
		} else if p, ok := c.held[id]; ok {
			parent = p.From
		}
	}
	h, ok := HintFor(m, c.me, c.roster, parent)
	c.mu.Unlock()
	if !ok {
		return
	}
	p := c.PushKeys()
	sealed, err := SealHint(p, c.hub.Keys(), h)
	if err != nil {
		return
	}
	_ = c.hub.SendJSON(HintFrame(p, h, sealed))
}
