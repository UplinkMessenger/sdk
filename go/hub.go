package uplink

import (
	"context"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"net/http"
	"net/netip"
	"net/url"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/coder/websocket"
)

// A connection to a relay's hub (wss://<host>/hub): signing in with an install's key, rooms, packets to one person and
// to a room, presence, and the directory. The protocol is the docs' "The hub" (satellite.im/docs/developer/hub/); the
// relay's side is relay/lib/hub.dart, the Rust core's core/src/hub.rs.

// Binary frames' first byte.
const (
	// KindToPeer is a packet to one person.
	KindToPeer byte = 0x01
	// KindToRoom is a packet to a room.
	KindToRoom byte = 0x02
	// KindToRoomKept is a packet to a room that the hub keeps for whoever joins later. Handed on as KindToRoom.
	KindToRoomKept byte = 0x03
	// KindToRoomReaction is a reaction in a room, 512 bytes at most.
	KindToRoomReaction byte = 0x04
	// KindFromDevice is a packet a name sent itself, with the device that sent it.
	KindFromDevice byte = 0x07
	// KindToRoomOne is a packet to one in a room alone. Arrives as KindToRoom.
	KindToRoomOne byte = 0x09
)

// ErrClosed is answered once the connection has closed.
var ErrClosed = errors.New("uplink: the connection closed")

// ErrRefused is wrapped by what the relay refused.
var ErrRefused = errors.New("uplink: the relay refused")

func refused(why string) error { return fmt.Errorf("%w: %s", ErrRefused, why) }

// HubEvent is what the hub says: one of the *Event types below.
type HubEvent interface{ hubEvent() }

type (
	// PacketEvent is a sealed packet from one person.
	PacketEvent struct {
		From    string
		Payload []byte
	}
	// RoomPacketEvent is a sealed packet said in a room.
	RoomPacketEvent struct {
		Room, From string
		Payload    []byte
	}
	// RoomReactionEvent is a reaction said in a room.
	RoomReactionEvent struct {
		Room, From string
		Payload    []byte
	}
	// RoomCameEvent is a name's first device coming into a room.
	RoomCameEvent struct{ Room, ID string }
	// RoomWentEvent is a name's last device leaving a room.
	RoomWentEvent struct{ Room, ID string }
	// PresenceEvent is a watched name coming, going, being put away or becoming busy. At is 0 where not said.
	PresenceEvent struct {
		ID   string
		Here bool
		At   uint64
	}
	// DirEvent is an answer from the directory ({"dir": …}).
	DirEvent struct{ JSON Obj }
	// TextEvent is any other text frame.
	TextEvent struct{ JSON Obj }
	// ClosedEvent is the connection closing. Code is the close code the hub gave (4409: a newer connection took its
	// place, from the same name and device, or any where the name has too many), 0 where this side closed it or none
	// was given.
	ClosedEvent struct{ Code int }
)

func (PacketEvent) hubEvent()       {}
func (RoomPacketEvent) hubEvent()   {}
func (RoomReactionEvent) hubEvent() {}
func (RoomCameEvent) hubEvent()     {}
func (RoomWentEvent) hubEvent()     {}
func (PresenceEvent) hubEvent()     {}
func (DirEvent) hubEvent()          {}
func (TextEvent) hubEvent()         {}
func (ClosedEvent) hubEvent()       {}

// HubInfo is what the hub said of itself in its hello.
type HubInfo struct {
	// React: it takes reactions (KindToRoomReaction).
	React bool
	// RoomOne: it takes a packet to one in a room (KindToRoomOne).
	RoomOne bool
	// Push: it sends push notifications, taking registrations and hints (PROTOCOL.md, "Push").
	Push bool
	// V2: the sign-in bound to a host.
	V2 bool
	// Now and Since are its clock and when it started, in milliseconds.
	Now, Since uint64
	// Held is how many packets it held for this name, handed over right after signing in.
	Held uint64
}

// HostOf answers the host a v2 sign-in names: lower case, with its port where it is not the
// scheme's own (ws 80, wss 443).
func HostOf(u *url.URL) string {
	host := strings.ToLower(u.Hostname())
	if strings.Contains(host, ":") {
		host = "[" + host + "]"
	}
	own := ""
	switch u.Scheme {
	case "wss", "https":
		own = "443"
	case "ws", "http":
		own = "80"
	}
	if p := u.Port(); p != "" && p != own {
		return host + ":" + p
	}
	return host
}

// isLocal says whether u is on this machine: where ws:// is taken without asking.
func isLocal(u *url.URL) bool {
	host := strings.ToLower(u.Hostname())
	if a, err := netip.ParseAddr(host); err == nil {
		return a.IsLoopback() && !a.Is4In6()
	}
	host = strings.TrimRight(host, ".")
	return host == "localhost" || strings.HasSuffix(host, ".localhost")
}

// SignInMessage answers what an install signs to sign in: "ghost-hub v1 " and the hub's number, or with a host (v2)
// the host bound in.
func SignInMessage(nonce []byte, host string) []byte {
	if host == "" {
		return append([]byte("ghost-hub v1 "), nonce...)
	}
	h := strings.ToLower(host)
	m := append([]byte("ghost-hub v2 "), byte(len(h)))
	m = append(m, h...)
	return append(m, nonce...)
}

// Hub is a signed-in connection to a hub. Safe for use from many goroutines.
type Hub struct {
	keys   *Keys
	id     string
	device string
	info   HubInfo
	conn   *websocket.Conn
	events emitter[HubEvent]
	seq    atomic.Uint32

	mu     sync.Mutex
	joins  map[string]chan Obj
	queue  [][2]any // kind, bytes
	wake   chan struct{}
	closed bool
	// closing: this side asked to close, so the close says no code.
	closing bool
	done    chan struct{}
}

// ConnectOptions is how to connect, where the defaults won't do.
type ConnectOptions struct {
	// AllowV1 signs in to a hub that offers only the v1 sign-in, which names no hub: a hub answering it could sign in
	// with the answer, as this install, at any other v1 hub. Off by default: such a hub is refused.
	AllowV1 bool
	// AllowInsecure takes ws:// (no TLS) for a host that isn't this machine. Off by default.
	AllowInsecure bool
}

// The fewest bytes a hub's number may have: with fewer, a signature over it could be used twice.
const nonceLeast = 16

// Connect opens url (wss://satellite.im/hub, or ws://127.0.0.1:8787/hub for a relay of your own) and signs in as keys,
// as the device device (64 characters at most; one name may be signed in from 8 devices at once). ctx bounds the
// connecting and signing in, not the connection.
//
// It refuses a hub that offers only the v1 sign-in, and ws:// to another machine: [ConnectWith] for those.
func Connect(ctx context.Context, rawURL string, keys *Keys, device string) (*Hub, error) {
	return ConnectWith(ctx, rawURL, keys, device, ConnectOptions{})
}

// ConnectWith is [Connect] with options.
func ConnectWith(ctx context.Context, rawURL string, keys *Keys, device string, o ConnectOptions) (*Hub, error) {
	u, err := url.Parse(rawURL)
	if err != nil {
		return nil, fmt.Errorf("uplink: not an address: %w", err)
	}
	if (u.Scheme == "ws" || u.Scheme == "http") && !o.AllowInsecure && !isLocal(u) {
		return nil, errors.New("uplink: ws:// (no TLS) is taken only for this machine: use wss://, or AllowInsecure")
	}
	host := HostOf(u)
	if len(host) > 255 {
		return nil, errors.New("uplink: a hub's host is 255 bytes at most")
	}
	if _, ok := ctx.Deadline(); !ok {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
	}
	// A hub that answers with another address is not followed: it could be one without TLS, or another hub.
	stay := &http.Client{CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	conn, _, err := websocket.Dial(ctx, rawURL, &websocket.DialOptions{HTTPClient: stay})
	if err != nil {
		return nil, err
	}
	conn.SetReadLimit(16 << 20)
	fail := func(err error) (*Hub, error) {
		conn.CloseNow()
		return nil, err
	}
	readText := func() (Obj, error) {
		for {
			typ, data, err := conn.Read(ctx)
			if err != nil {
				return nil, err
			}
			if typ != websocket.MessageText {
				continue
			}
			v, err := ParseJSON(data)
			if err != nil {
				return nil, err
			}
			o, _ := v.(Obj)
			return o, nil
		}
	}

	// The hub speaks first, with a number made for this connection.
	hello, err := readText()
	if err != nil {
		return fail(err)
	}
	nonceHex, _ := hello.Str("hello")
	nonce, err := hex.DecodeString(nonceHex)
	if nonceHex == "" || err != nil {
		return fail(errors.New("uplink: no hello"))
	}
	if len(nonce) < nonceLeast {
		return fail(errors.New("uplink: the hub's number is too short to sign"))
	}
	v2 := hello.Get("v2") == true
	if !v2 {
		if !o.AllowV1 {
			return fail(refused("this hub offers only the v1 sign-in, which another hub could answer as this install (AllowV1 takes it)"))
		}
		host = ""
	}
	sig := keys.Sign(SignInMessage(nonce, host))
	signIn := Obj{{"id", keys.ID()}, {"key", base64.StdEncoding.EncodeToString(keys.Public())},
		{"sig", base64.StdEncoding.EncodeToString(sig)}, {"device", device}}
	if v2 {
		signIn = append(signIn, Field{"v", 2}, Field{"host", host})
	}
	if err := conn.Write(ctx, websocket.MessageText, JSON(signIn)); err != nil {
		return fail(err)
	}
	answer, err := readText()
	if err != nil {
		return fail(err)
	}
	if answer.Get("ok") != true {
		why, ok := answer.Str("err")
		if !ok {
			why = "signing in"
		}
		return fail(refused(why))
	}
	num := func(o Obj, k string) uint64 { n, _ := o.Count(k); return n }
	h := &Hub{
		keys: keys, id: keys.ID(), device: device, conn: conn,
		info: HubInfo{
			React: hello.Get("react") == true, RoomOne: answer.Get("one") == true || hello.Get("one") == true, V2: v2,
			Push: hello.Get("push") == true || answer.Get("push") == true,
			Now:  num(answer, "now"), Since: num(answer, "since"), Held: num(answer, "held"),
		},
		joins: map[string]chan Obj{}, wake: make(chan struct{}, 1), done: make(chan struct{}),
	}
	h.seq.Store(1)
	go h.writeLoop()
	go h.readLoop()
	return h, nil
}

// ID answers this install's name on the hub.
func (h *Hub) ID() string { return h.id }

// Keys answers this install's keys.
func (h *Hub) Keys() *Keys { return h.keys }

// Device answers which device this connection is.
func (h *Hub) Device() string { return h.device }

// Info answers what the hub said of itself.
func (h *Hub) Info() HubInfo { return h.info }

// On calls fn with everything the hub says from now on, on the connection's own goroutine: don't block in it. Answers
// the function that stops it.
func (h *Hub) On(fn func(HubEvent)) (off func()) { return h.events.on(fn) }

// Done is closed once the connection has closed.
func (h *Hub) Done() <-chan struct{} { return h.done }

// Closed answers whether the connection has closed.
func (h *Hub) Closed() bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.closed
}

func (h *Hub) send(typ websocket.MessageType, b []byte) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.closed {
		return ErrClosed
	}
	h.queue = append(h.queue, [2]any{typ, b})
	select {
	case h.wake <- struct{}{}:
	default:
	}
	return nil
}

// The writer: everything said goes out in order.
func (h *Hub) writeLoop() {
	for {
		select {
		case <-h.wake:
		case <-h.done:
			return
		}
		for {
			h.mu.Lock()
			if len(h.queue) == 0 {
				h.mu.Unlock()
				break
			}
			f := h.queue[0]
			h.queue = h.queue[1:]
			h.mu.Unlock()
			ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
			err := h.conn.Write(ctx, f[0].(websocket.MessageType), f[1].([]byte))
			cancel()
			if err != nil {
				h.gone(0)
				return
			}
		}
	}
}

func (h *Hub) readLoop() {
	code := 0
	defer func() { h.gone(code) }()
	for {
		typ, data, err := h.conn.Read(context.Background())
		if err != nil {
			if s := websocket.CloseStatus(err); s != -1 {
				code = int(s)
			}
			return
		}
		if typ == websocket.MessageBinary {
			if e := readBinary(data); e != nil {
				h.events.emit(e)
			}
			continue
		}
		v, err := ParseJSON(data)
		if err != nil {
			continue
		}
		if o, ok := v.(Obj); ok {
			h.readText(o)
		}
	}
}

func (h *Hub) gone(code int) {
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	h.closed = true
	if h.closing {
		code = 0
	}
	joins := h.joins
	h.joins = map[string]chan Obj{}
	close(h.done)
	h.mu.Unlock()
	for room, ch := range joins {
		ch <- Obj{{"room", room}, {"ok", false}, {"err", "the connection closed"}}
	}
	h.conn.CloseNow()
	h.events.emit(ClosedEvent{Code: code})
}

// SendJSON sends any JSON frame as it is: for the parts of the protocol this library has no method for yet.
func (h *Hub) SendJSON(v any) error { return h.send(websocket.MessageText, JSON(v)) }

// Join joins room (32 hex digits) with token (64 hex digits): the first to join sets the token. readOnly is a read-only
// room's ([ReadOnlyRoom.JoinJSON]), or nil. Answers the names of the others in it.
func (h *Hub) Join(ctx context.Context, room, token string, readOnly Obj) ([]string, error) {
	var fields Obj
	if readOnly != nil {
		fields = Obj{{"ro", readOnly}}
	}
	a, err := h.JoinWith(ctx, room, token, fields)
	if err != nil {
		return nil, err
	}
	var members []string
	if m, ok := a.Get("members").([]any); ok {
		for _, x := range m {
			if s, ok := x.(string); ok {
				members = append(members, s)
			}
		}
	}
	return members, nil
}

// JoinWith joins room with token and fields beside them in the join (ro, mo), and answers the hub's whole answer.
func (h *Hub) JoinWith(ctx context.Context, room, token string, fields Obj) (Obj, error) {
	if _, ok := ctx.Deadline(); !ok {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, 15*time.Second)
		defer cancel()
	}
	ch := make(chan Obj, 1)
	h.mu.Lock()
	h.joins[room] = ch
	h.mu.Unlock()
	j := append(Obj{{"join", room}, {"token", token}}, fields...)
	if err := h.SendJSON(j); err != nil {
		return nil, err
	}
	var a Obj
	select {
	case a = <-ch:
	case <-ctx.Done():
		h.mu.Lock()
		if h.joins[room] == ch {
			delete(h.joins, room)
		}
		h.mu.Unlock()
		return nil, ctx.Err()
	}
	if a.Get("ok") != true {
		why, ok := a.Str("err")
		if !ok {
			why = "join"
		}
		return nil, refused(why)
	}
	return a, nil
}

// Leave leaves room.
func (h *Hub) Leave(room string) error { return h.SendJSON(Obj{{"leave", room}}) }

func frame(kind byte, hexes []string, payload []byte) ([]byte, error) {
	f := []byte{kind}
	for _, x := range hexes {
		b, err := hex.DecodeString(x)
		if err != nil {
			return nil, fmt.Errorf("uplink: not hex: %q", x)
		}
		f = append(f, b...)
	}
	return append(f, payload...), nil
}

// SendRoom says payload (already sealed) to everyone else in room; with keep the hub also keeps it for whoever joins
// later (300 frames, 7 days or more as the relay is set).
func (h *Hub) SendRoom(room string, payload []byte, keep bool) error {
	k := KindToRoom
	if keep {
		k = KindToRoomKept
	}
	f, err := frame(k, []string{room}, payload)
	if err != nil {
		return err
	}
	return h.send(websocket.MessageBinary, f)
}

// SendRoomTo says payload in room to the devices of to alone, where the hub takes that; to everyone otherwise, as the
// app does.
func (h *Hub) SendRoomTo(room, to string, payload []byte) error {
	if !h.info.RoomOne {
		return h.SendRoom(room, payload, false)
	}
	f, err := frame(KindToRoomOne, []string{room, to}, payload)
	if err != nil {
		return err
	}
	return h.send(websocket.MessageBinary, f)
}

// SendReaction says a reaction in room: 512 bytes at most, kept, and the one thing a reader in a read-only room may say
// to all.
func (h *Hub) SendReaction(room string, payload []byte) error {
	k := KindToRoomKept
	if h.info.React {
		k = KindToRoomReaction
	}
	f, err := frame(k, []string{room}, payload)
	if err != nil {
		return err
	}
	return h.send(websocket.MessageBinary, f)
}

// SendTo sends a packet (already sealed) to every device of the name to; held for them while they are away. Answers
// the number the hub's ack will carry.
func (h *Hub) SendTo(to string, payload []byte) (uint32, error) {
	seq := h.seq.Add(1) - 1
	var n [4]byte
	binary.BigEndian.PutUint32(n[:], seq)
	f, err := frame(KindToPeer, []string{hex.EncodeToString(n[:]), to}, payload)
	if err != nil {
		return 0, err
	}
	return seq, h.send(websocket.MessageBinary, f)
}

// Watch asks to be told when these names come and go (500 at most for a connection).
func (h *Hub) Watch(ids ...string) error {
	a := make([]any, len(ids))
	for i, x := range ids {
		a[i] = x
	}
	return h.SendJSON(Obj{{"watch", a}})
}

// Whois answers who holds a username: their name and public key (base64); ok is false where nobody does.
func (h *Hub) Whois(ctx context.Context, username string) (id, key string, ok bool, err error) {
	if _, has := ctx.Deadline(); !has {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
	}
	name := strings.ToLower(strings.TrimLeft(strings.TrimSpace(username), "@"))
	answer := expect(&h.events, func(e HubEvent) (Obj, bool, error) {
		switch x := e.(type) {
		case ClosedEvent:
			return nil, false, ErrClosed
		case DirEvent:
			d, _ := x.JSON.Str("dir")
			if n, _ := x.JSON.Str("name"); d == "whois" && n == name {
				return x.JSON, true, nil
			}
			if about, _ := x.JSON.Str("about"); d == "err" && about == "whois" {
				why, _ := x.JSON.Str("err")
				return nil, false, refused(why)
			}
		}
		return nil, false, nil
	})
	if err := h.SendJSON(Obj{{"dir", "whois"}, {"name", name}}); err != nil {
		return "", "", false, err
	}
	a, err := answer(ctx)
	if err != nil {
		return "", "", false, err
	}
	if a.Get("none") == true {
		return "", "", false, nil
	}
	id, _ = a.Str("id")
	key, _ = a.Str("key")
	return id, key, true, nil
}

// Close closes the connection.
func (h *Hub) Close() error {
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return nil
	}
	h.closing = true
	h.mu.Unlock()
	err := h.conn.Close(websocket.StatusNormalClosure, "")
	h.gone(0)
	return err
}

func (h *Hub) readText(v Obj) {
	if room, ok := v.Str("room"); ok {
		if v.Has("ok") {
			h.mu.Lock()
			ch := h.joins[room]
			delete(h.joins, room)
			h.mu.Unlock()
			if ch != nil {
				ch <- v
			}
			return
		}
		if id, ok := v.Str("came"); ok {
			h.events.emit(RoomCameEvent{room, id})
			return
		}
		if id, ok := v.Str("went"); ok {
			h.events.emit(RoomWentEvent{room, id})
			return
		}
	}
	if v.Has("dir") {
		h.events.emit(DirEvent{v})
		return
	}
	if id, ok := v.Str("came"); ok {
		h.events.emit(PresenceEvent{ID: id, Here: true})
		return
	}
	if id, ok := v.Str("went"); ok {
		at, _ := v.Count("at")
		h.events.emit(PresenceEvent{ID: id, Here: false, At: at})
		return
	}
	h.events.emit(TextEvent{v})
}

func readBinary(b []byte) HubEvent {
	if len(b) == 0 {
		return nil
	}
	x := hex.EncodeToString
	switch b[0] {
	case KindToPeer:
		if len(b) > 17 {
			return PacketEvent{x(b[1:17]), b[17:]}
		}
	case KindFromDevice:
		if len(b) > 18 {
			start := 18 + int(b[17])
			if len(b) > start {
				return PacketEvent{x(b[1:17]), b[start:]}
			}
		}
	case KindToRoom:
		if len(b) > 33 {
			return RoomPacketEvent{x(b[1:17]), x(b[17:33]), b[33:]}
		}
	case KindToRoomReaction:
		if len(b) > 33 {
			return RoomReactionEvent{x(b[1:17]), x(b[17:33]), b[33:]}
		}
	}
	return nil
}
