package uplink

// A space's chat (lib/voice/hangout.dart, HangoutRoom; core/src/chat.rs): its room on the hub, sealed with the
// space's key, where messages, edits, deletions, the roster and moderation are said. Each packet is JSON with its kind
// in "t".
//
// Who wrote what: a message, an edit, a deletion and a kick are signed by whoever says them (PROTOCOL.md, and
// [SignPacket] here), so neither the relay nor another member can say one in someone's name. What an app that doesn't
// sign yet writes is read as before: its writer is the one the hub says sent it.
//
// History: the hub keeps the newest kept packets of a room (a message, an edit, a deletion, the roster) for whoever
// joins later; coming in, a device also asks ("sync?") for what it missed, and the one there with the lowest name
// answers ("hist"), so one copy comes back, not one from each. A signed message in an answer is read by its own
// signature; an unsigned one only as the answerer's own.

import (
	"container/list"
	"context"
	"encoding/hex"
	"errors"
	"fmt"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"
)

// Keep is the most messages kept here and handed to someone catching up.
const Keep = 5000

const answerMost = 1000

// The most bytes of messages put in one "hist" packet, so it fits the relay's 64 KB.
const histLot = 48_000

// A history's entry for a signed message carries the message's own fields too, for readers that don't know signed
// packets, where it stays under this many bytes.
const bothMost = 24_000

// The most bytes in one entry of a history: with more it fits no packet, and the hub closes whoever sends it. A signed
// message full of quotes can grow past it, its packet being written as a string in the entry.
const entryMost = 64_000

// The most messages waiting for what they answer (a post, comment or reply) to be shown.
const waitingMost = 1000

// The most comments kept aside while comments on their post are off; pin lists and comment switches handed on in one
// "marks".
const (
	asideMost = 1000
	marksLot  = 100
)

// ThreadDepthMost is how deep comments nest: a post is 0, a comment on it 1, a reply to the comment 2, a reply to that
// 3. A message one deeper is refused at the writer and dropped by readers.
const ThreadDepthMost = 3

// The most deleted messages kept as a placeholder for the replies under them.
const goneMost = Keep

const (
	// EmojiMost is the most characters (Unicode scalar values) in a reaction's emoji.
	EmojiMost = 16
	// ReactionsPerPerson is the most emoji one person has on one message.
	ReactionsPerPerson = 20
)

// The most reactions kept, the oldest heard going first; the most handed on in one "reacts" packet.
const (
	reactionsMost = 50_000
	reactionsLot  = 100
)

// PresentMost is the most people held as here.
const PresentMost = 1000

// How often one asker's catching up is answered: this many times in this long (a device coming back after a dropped
// connection asks again).
const (
	answersMost = 3
	answersIn   = 30 * time.Second
)

// ErrNothingToSend is Send's answer for words that are only spaces.
var ErrNothingToSend = errors.New("uplink: nothing to send")

// ErrNoSuchMessage is the answer for a message this chat doesn't hold.
var ErrNoSuchMessage = errors.New("uplink: no such message")

func signedMessage(room, kind string, fields []byte) []byte {
	return append([]byte("ghost-hangout signed v1|"+room+"|"+kind+"|"), fields...)
}

// SignPacket answers a packet of kind ("msg", "edit", "del", "kick") signed by keys for the chat room room: the text said
// in the room, {"t":"<kind>","sg":"<signature>", and then fields, with the signer's public key in "k", without its first
// brace. What is signed is "ghost-hangout signed v1|<room>|<kind>|" and those fields as JSON.
func SignPacket(keys *Keys, room, kind string, fields Obj) string {
	f := slices.DeleteFunc(slices.Clone(fields), func(f Field) bool { return f.Key == "t" || f.Key == "sg" })
	f.Set("k", keys.PublicHex())
	body := JSON(f)
	sig := hex.EncodeToString(keys.Sign(signedMessage(room, kind, body)))
	return `{"t":"` + kind + `","sg":"` + sig + `",` + string(body[1:])
}

// OpenSigned reads a signed packet's text (clear) of kind said in room: its fields and the name of whoever signed it;
// false where it is not exactly what [SignPacket] writes or its signature doesn't check out.
func OpenSigned(clear, kind, room string) (Obj, string, bool) {
	rest, ok := strings.CutPrefix(clear, `{"t":"`+kind+`","sg":"`)
	if !ok || len(rest) < 128 || !isHex(rest[:128], 128) {
		return nil, "", false
	}
	sig, _ := hex.DecodeString(rest[:128])
	if rest, ok = strings.CutPrefix(rest[128:], `",`); !ok {
		return nil, "", false
	}
	body := []byte("{" + rest)
	v, err := ParseJSON(body)
	if err != nil {
		return nil, "", false
	}
	o, ok := v.(Obj)
	if !ok || o.Has("t") || o.Has("sg") {
		return nil, "", false
	}
	k, _ := o.Str("k")
	if !isHex(k, 66) {
		return nil, "", false
	}
	key, _ := hex.DecodeString(k)
	if !Verify(key, signedMessage(room, kind, body), sig) {
		return nil, "", false
	}
	return o, IDOf(key), true
}

// Message is a message in a space's chat.
type Message struct {
	// ID is 16 hex digits, made by its writer.
	ID string
	// From is its writer's name on the hub: who signed it, or who the hub said where it is unsigned ([Message.Signed]).
	From string
	// Name is the name its writer wrote under.
	Name string
	// Text is the words.
	Text string
	// At is when it was written, in milliseconds since 1970.
	At uint64
	// Edited is when it was last edited; 0 where never.
	Edited uint64
	// ReplyTo is the message it replies to; "" where none.
	ReplyTo string
	// Thread is the thread it is in: the id of the post the thread hangs from, at every depth; "" where none.
	Thread string
	// Parent is what it answers in its thread: the post for a comment, the comment or reply for a reply ("pa" on the
	// wire, where that isn't the post); "" for a post.
	Parent string
	// Depth is how deep it is: 0 a post, 1 a comment, 2 a reply, 3 a reply to a reply ([ThreadDepthMost]). Set by the
	// chat that takes it; read alone, a reply is taken to be 2.
	Depth int
	// Embeds are its cards ([Embed]): what an app built on Uplink put in it.
	Embeds []Embed
	// NoComments is a post sent with comments off ("nc"): comments under it aren't taken until its writer or a
	// moderator turns them on.
	NoComments bool
	// Raw is everything it said, for what this library doesn't read yet (files, stickers, polls…).
	Raw Obj
	// Automod is why the automod held or blocked it ([SpaceChat.Held]); nil where it didn't. On this install's own
	// message, held: the others see it only once a moderator lets it through.
	Automod *AutomodVerdict
	// Signed is whether its writer signed it: From is then the name of the key that signed, whatever the relay said.
	// Where false, From is only who the relay (or, in a history, a manager of the space) says wrote it.
	Signed bool
	// Packet is the signed packet it came in, to hand on in a history; "" where unsigned.
	Packet string
	// EditPacket is its latest signed edit's packet, handed on after it; "" where none.
	EditPacket string
	// Hidden is, on this install's own message, where a moderator hid it for review ([SpaceChat.Hide]): who, and when.
	// The others see it only once it is shown again. Nil where it isn't hidden.
	Hidden *Hidden
}

// Hidden is who hid a message for review, and when.
type Hidden struct {
	By string
	At uint64
}

// AutomodText answers what the automod reads of a message: its words, its poll's answers, its files' names, and of each card the title (else
// its kind, as that is shown then), the words, the footer, the facts and the buttons' labels. What is empty is left out, one
// to a line. An approval is of exactly this (`automod/README.md`), so every library and the app build it alike.
func AutomodText(m Message) string {
	parts := []string{m.Text}
	// The first ten of a list: a poll's answers, the files.
	ten := func(list any) []any {
		l, _ := list.([]any)
		return l[:min(len(l), 10)]
	}
	if poll, ok := m.Raw.Get("pl").(Obj); ok {
		for _, o := range ten(poll.Get("o")) {
			if s, ok := o.(string); ok {
				parts = append(parts, strings.TrimSpace(s))
			}
		}
	}
	for _, f := range ten(m.Raw.Get("a")) {
		if o, ok := f.(Obj); ok {
			n, _ := o.Str("n")
			parts = append(parts, strings.TrimSpace(n))
		}
	}
	for _, e := range m.Embeds {
		head := e.Title
		if head == "" {
			head = e.Kind
		}
		parts = append(parts, head, e.Description, e.Footer)
		for _, f := range e.Fields {
			if f.Name == "" {
				parts = append(parts, f.Value)
			} else {
				parts = append(parts, f.Name+" "+f.Value)
			}
		}
		for _, a := range e.Actions {
			parts = append(parts, a.Label)
		}
	}
	return strings.Join(slices.DeleteFunc(parts, func(p string) bool { return p == "" }), "\n")
}

// JSON answers the message as said in the room: who wrote it is not in it, since the hub says who sent it.
func (m Message) JSON() Obj {
	j := Obj{{"id", m.ID}, {"x", m.Text}, {"at", m.At}, {"n", m.Name}}
	if len(m.Embeds) > 0 {
		j.Set("x", EmbedFallback(m.Text, m.Embeds))
		em := make([]any, len(m.Embeds))
		for i, e := range m.Embeds {
			em[i] = e.JSON()
		}
		j = append(j, Field{"w", m.Text}, Field{"em", em})
	}
	if m.Edited != 0 {
		j = append(j, Field{"ed", m.Edited})
	}
	if m.ReplyTo != "" {
		j = append(j, Field{"rp", Obj{{"id", m.ReplyTo}}})
	}
	if m.Thread != "" {
		j = append(j, Field{"th", m.Thread})
	}
	if m.Thread != "" && m.Parent != "" && m.Parent != m.Thread {
		j = append(j, Field{"pa", m.Parent})
	}
	if m.Thread == "" && m.NoComments {
		j = append(j, Field{"nc", true})
	}
	return j
}

// MessageFromJSON reads a message from what from said; false where it is not one.
func MessageFromJSON(j Obj, from string) (Message, bool) {
	id, ok1 := j.Str("id")
	x, ok2 := j.Str("x")
	at, ok3 := timeIn(j, "at")
	if !ok1 || !ok2 || !ok3 || depthOf(j) > messageDepthMost {
		return Message{}, false
	}
	embeds := EmbedsFromJSON(j.Get("em"))
	extras := j.Has("a") || j.Has("st") || j.Has("pl") || len(embeds) > 0
	text := x
	if extras {
		text, _ = j.Str("w")
	}
	text = strings.TrimSpace(text)
	if text == "" && !extras {
		return Message{}, false
	}
	m := Message{ID: id, From: from, Text: firstRunes(text, WordsMost), At: at, Embeds: embeds, Raw: j}
	if n, ok := j.Str("n"); ok {
		m.Name = cutText(n, NameMost)
	}
	m.Edited, _ = timeIn(j, "ed")
	if rp, ok := j.Get("rp").(Obj); ok {
		m.ReplyTo, _ = rp.Str("id")
	}
	m.Thread = threadIDOf(j, "th", id)
	// "pa" is read as "th" is, and only beside one: anything else is no "pa", and a comment answers its post.
	if m.Thread != "" {
		m.Parent = threadIDOf(j, "pa", id)
		if m.Parent == "" {
			m.Parent = m.Thread
		}
		m.Depth = 2
		if m.Parent == m.Thread {
			m.Depth = 1
		}
	} else {
		m.NoComments = j.Get("nc") == true
	}
	return m, true
}

// threadIDOf answers a thread's id under key in j ("th", "pa"): 1 to 64 characters, not the message's own; else "".
func threadIDOf(j Obj, key, id string) string {
	if v, ok := j.Str(key); ok && v != "" && utf8.RuneCountInString(v) <= 64 && v != id {
		return v
	}
	return ""
}

// stored answers what a history says of it: a signed message by its packet (and its latest signed edit after it), with
// its own fields beside the packet where that stays small, for readers that don't know signed packets.
func (m *Message) stored() []Obj {
	j := slices.Clone(m.Raw)
	if j == nil {
		j = m.JSON()
	}
	j.Set("f", m.From)
	tooBig := func(j Obj) bool { return len(JSON(j)) > entryMost }
	if m.Packet == "" {
		return slices.DeleteFunc([]Obj{j}, tooBig)
	}
	j = slices.DeleteFunc(j, func(f Field) bool { return f.Key == "t" || f.Key == "sg" || f.Key == "k" })
	j.Set("p", m.Packet)
	if len(JSON(j)) > bothMost {
		j = Obj{{"f", m.From}, {"p", m.Packet}}
	}
	out := []Obj{j}
	if m.EditPacket != "" {
		out = append(out, Obj{{"f", m.From}, {"p", m.EditPacket}})
	}
	return slices.DeleteFunc(out, tooBig)
}

// Editable says whether the message's words can be edited: words only, never a poll, a sticker, a plugin's note or a
// voice message. Only its writer edits it.
func (m Message) Editable() bool {
	vo, _ := m.Raw.Int("vo")
	return !(m.Raw.Has("pl") || m.Raw.Has("st") || m.Raw.Has("pn") || vo == 1)
}

// setText makes the words text, edited at, in what it says too, so a history handed on has them.
func (m *Message) setText(text string, at uint64) {
	m.Text, m.Edited = text, at
	if m.Raw == nil {
		return
	}
	if m.Raw.Has("a") || m.Raw.Has("st") || m.Raw.Has("pl") || len(m.Embeds) > 0 {
		m.Raw.Set("w", text)
		if len(m.Embeds) > 0 {
			m.Raw.Set("x", EmbedFallback(text, m.Embeds))
		}
	} else {
		m.Raw.Set("x", text)
	}
	m.Raw.Set("ed", at)
}

// edit takes e, said by from, where it may change m: its writer's own word, signed where m is signed, and later than its
// last edit. Answers whether it did.
func (m *Message) edit(from string, signed bool, e wordsEdit) bool {
	if from != m.From || (m.Signed && !signed) || e.at <= m.Edited || !m.Editable() {
		return false
	}
	m.setText(e.text, e.at)
	m.EditPacket = e.packet
	return true
}

// mayDelete says whether by may take m away: its writer, the owner, or one above them with the right to manage
// messages. The app signs no deletion yet, so an unsigned one, whose sender is only the relay's word, counts of a signed
// message too, but never from its writer, and never of one by whoever runs the chat (runsChat).
func mayDelete(r *Roster, by string, signed bool, m *Message) bool {
	if by == m.From {
		return signed || !m.Signed
	}
	return above(r, by, m.From) && (signed || !m.Signed || !runsChat(r, m.From))
}

// above says whether by may take away what writer wrote: the owner, or one above them with the right to manage messages.
func above(r *Roster, by, writer string) bool {
	return r.IsOwner(by) || (r.Can(by, PermManageMessages) && r.Outranks(by, writer))
}

// runsChat is the owner, and who isn't banned and may manage messages, changes the roster or ranks with a moderator or
// above.
func runsChat(r *Roster, id string) bool {
	return r.IsOwner(id) || (!r.IsBanned(id) && (r.Can(id, PermManageMessages) || r.CanManage(id) || r.RoleOf(id).Rank >= 20))
}

func (m *Message) copy() Message {
	c := *m
	c.Raw = slices.Clone(m.Raw)
	c.Embeds = slices.Clone(m.Embeds)
	if m.Automod != nil {
		v := m.Automod.clone()
		c.Automod = &v
	}
	if m.Hidden != nil {
		h := *m.Hidden
		c.Hidden = &h
	}
	return c
}

// ThreadNode is a post or a comment and the replies under it ([SpaceChat.Tree]), oldest first.
type ThreadNode struct {
	ID string
	// Depth is 0 for a post, to [ThreadDepthMost].
	Depth int
	// Message is nil where it was deleted and replies stay under it: shown as a placeholder.
	Message  *Message
	Children []ThreadNode
}

// ReactionCount is the reactions with one emoji on a message ([SpaceChat.Reactions]).
type ReactionCount struct {
	Emoji string
	Count int
	// By is who reacted, first first.
	By []string
	// Mine is whether this install is among them.
	Mine bool
}

// reaction is one person's latest reaction with one emoji on one message, as signed: on false where they took it back.
type reaction struct {
	id, by, emoji string
	on            bool
	at            uint64
	packet        string
}

// reactionKey is a reaction's place: one for each message, writer and emoji.
func reactionKey(id, by, emoji string) string { return id + "\n" + by + "\n" + emoji }

// gone is a deleted message kept as a placeholder, for the replies under it.
type gone struct {
	id, thread, parent string
	depth              int
	at                 uint64
}

// IsEmoji says whether e is a reaction's emoji: 1 to [EmojiMost] characters, trimmed, with no white space, control or
// format characters but those emoji are made of (U+200D, and the tags U+E0020–U+E007F of a flag).
func IsEmoji(e string) bool {
	if e == "" || !utf8.ValidString(e) || utf8.RuneCountInString(e) > EmojiMost {
		return false
	}
	for _, r := range e {
		if r == 0x200d || (r >= 0xe0020 && r <= 0xe007f) {
			continue
		}
		if r < 0x20 || (r >= 0x7f && r < 0xa0) || IsFormat(r) || unicode.IsSpace(r) {
			return false
		}
	}
	return true
}

// Person is someone in a space's chat.
type Person struct {
	ID   string
	Name string
	// Username is their name in the directory; "" where they didn't say.
	Username string
}

// ChatEvent is what happens in a space's chat: one of the types below, or [ClosedEvent].
type ChatEvent interface{ chatEvent() }

type (
	// MessageEvent is a message, new or caught up on.
	MessageEvent struct{ Message Message }
	// EditedEvent is a message being edited; From is its writer. Whoever keeps messages of their own changes theirs
	// only where the writer is the same: an id says nothing of who it belongs to.
	EditedEvent struct{ ID, From, Text string }
	// DeletedEvent is a message being taken away; From is its writer, as for EditedEvent.
	DeletedEvent struct{ ID, From string }
	// HelloEvent is someone saying who they are.
	HelloEvent struct{ Person Person }
	// LeftEvent is someone leaving.
	LeftEvent struct{ ID string }
	// TypingEvent is someone starting or stopping typing.
	TypingEvent struct {
		ID string
		On bool
	}
	// RosterEvent is a newer roster being taken.
	RosterEvent struct{ Roster *Roster }
	// RemovedEvent is this install being put out of the space.
	RemovedEvent struct{ Banned bool }
	// HeldEvent is the automod holding or blocking a message ([SpaceChat.Held]); a moderator may let it through.
	HeldEvent struct {
		Message Message
		Verdict AutomodVerdict
	}
	// ReleasedEvent is a held message let through, by a moderator (or by its writer's edit): a [MessageEvent] follows.
	// For one's own, held as it went, it says the mark is gone (no [MessageEvent]: it was shown here all along).
	ReleasedEvent struct{ ID, By string }
	// AutomodEvent is the space's automod rules changing.
	AutomodEvent struct{ Rules AutomodRules }
	// MembersEvent is a members-only space's member list changing ([SpaceChat.MemberList]).
	MembersEvent struct{ List *MemberList }
	// PushKeysEvent is a members-only space's push keys changing ([SpaceChat.PushKeys]): its members' key turned, or
	// the first came. An app that keeps them for a background push handler ([PushKeys.JSON]) keeps these now. Never
	// said in a space that isn't members-only, nor at open.
	PushKeysEvent struct{ Keys PushKeys }
	// ReactionEvent is someone reacting to message ID with Emoji (On), or taking their reaction back.
	ReactionEvent struct {
		ID, From, Emoji string
		On              bool
	}
	// ChannelsEvent is a group's channels changing ([SpaceChat.Channels]).
	ChannelsEvent struct{ Channels []Channel }
	// ProfileEvent is a group's profile changing ([SpaceChat.Profile]).
	ProfileEvent struct{ Profile GroupProfile }
	// PinsEvent is the pinned messages changing: their ids, pinned message #1 first ([SpaceChat.Pins]).
	PinsEvent struct{ IDs []string }
	// CommentsEvent is comments on post ID being turned on or off ([SpaceChat.CommentsOpen]).
	CommentsEvent struct {
		ID   string
		Open bool
	}
	// HiddenEvent is a moderator (By) hiding message ID (by From) for review, or showing it again (On false). For
	// everyone but its writer a [HeldEvent] or a [ReleasedEvent] comes with it.
	HiddenEvent struct {
		ID, From string
		On       bool
		By       string
	}
	// TimeoutEvent is Member's timeout changing: until when they are timed out now (0: they aren't), everywhere or in
	// Channel ("" in a group's own room, or a space with no channels).
	TimeoutEvent struct {
		Member  string
		Until   uint64
		Channel string
	}
	// BannedEvent is Member being banned by a "ban" packet, or the ban being lifted (On false). A roster's bans come in
	// [RosterEvent].
	BannedEvent struct {
		Member string
		On     bool
	}
	// ReportEvent is a report reaching this install, one of the keys reports go to ([SpaceChat.ReportKeys]).
	ReportEvent struct{ Report Report }
)

// HeldMessage is a message the automod held or blocked, and why.
type HeldMessage struct {
	Message Message
	Verdict AutomodVerdict
}

// AutomodBlockedError is the answer for words the automod would block: they are not sent.
type AutomodBlockedError struct{ Verdict AutomodVerdict }

func (e *AutomodBlockedError) Error() string {
	why := "?"
	if len(e.Verdict.Reasons) > 0 {
		why = string(e.Verdict.Reasons[0].Category)
	}
	return "uplink: blocked by the automod: " + why
}

func (MessageEvent) chatEvent()  {}
func (EditedEvent) chatEvent()   {}
func (DeletedEvent) chatEvent()  {}
func (HelloEvent) chatEvent()    {}
func (LeftEvent) chatEvent()     {}
func (TypingEvent) chatEvent()   {}
func (RosterEvent) chatEvent()   {}
func (RemovedEvent) chatEvent()  {}
func (HeldEvent) chatEvent()     {}
func (ReleasedEvent) chatEvent() {}
func (AutomodEvent) chatEvent()  {}
func (MembersEvent) chatEvent()  {}
func (PushKeysEvent) chatEvent() {}
func (ReactionEvent) chatEvent() {}
func (PinsEvent) chatEvent()     {}
func (CommentsEvent) chatEvent() {}
func (ChannelsEvent) chatEvent() {}
func (ProfileEvent) chatEvent()  {}
func (HiddenEvent) chatEvent()   {}
func (TimeoutEvent) chatEvent()  {}
func (BannedEvent) chatEvent()   {}
func (ReportEvent) chatEvent()   {}
func (ClosedEvent) chatEvent()   {}

func before(a, b *Message) bool {
	if a.At != b.At {
		return a.At < b.At
	}
	return a.ID < b.ID
}

// order is before as a comparison, for sorting.
func order(a, b *Message) int {
	switch {
	case before(a, b):
		return -1
	case before(b, a):
		return 1
	}
	return 0
}

func nowMs() uint64 { return uint64(time.Now().UnixMilli()) }

// The most approvals kept for one message, one per signer; the most handed on in one amoks packet; the most signers
// whose rules are kept waiting.
const (
	approvalSigners = 8
	approvalLot     = 100
	rulesSigners    = 8
)

// wordsEdit is an edit as heard: the words, when, and its packet where it is signed.
type wordsEdit struct {
	text   string
	at     uint64
	packet string
}

// SpaceChat is a space's chat, open: joined on the hub, hearing and saying. Safe for use from many goroutines.
type SpaceChat struct {
	hub   *Hub
	space Space
	room  string
	me    string

	events emitter[ChatEvent]
	off    func()

	mu       sync.Mutex
	name     string
	roster   *Roster
	messages []*Message // oldest first, by when written and then id
	byID     map[string]*Message
	present  map[string]Person
	closed   bool
	// Messages in a thread whose parent (post, comment or reply) isn't shown yet, by that parent's id.
	waiting      map[string][]*Message
	waitingCount int
	// Deleted messages with replies under them, kept as placeholders, by id, and the ids in the order kept.
	gone      map[string]*gone
	goneOrder []string
	// Reactions by message, writer and emoji (reactionKey), in reactionList the one heard longest ago first; and the
	// keys of each message's, in the order first heard.
	reactions    map[string]*list.Element
	reactionList *list.List
	reactionsOf  map[string][]string
	// Pin lists heard, each signer's newest; the pins last told of, to tell only of a change.
	pinBook  pinBook
	pinsSaid []string
	// Comment switches heard, each post's and signer's newest.
	switches switchBook
	// Comments not taken while comments on their post are off, the one set aside longest ago first.
	aside []*Message
	// When each asker's catching up was last answered.
	answered map[string][]time.Time
	// The space's automod rules as signed; nil: none yet, so the default's.
	automod *SpaceAutomod
	// The rules let go when a roster no longer let their signer set them: what an admin sets next goes on from them.
	automodGone *SpaceAutomod
	// refused are the deletions refused for want of a role, until a roster comes.
	refused refusals
	// Rules signed rightly but by someone the roster held doesn't trust yet, taken once a newer roster makes their
	// signer the owner or an admin: each signer's newest, in the order received (a newer one goes to the back), at
	// most rulesSigners, so no one signer's can keep out another's.
	rulesWaiting []*SpaceAutomod
	// Messages the automod held or blocked, by id, until a moderator lets them through or takes them away. Never in
	// messages or byID.
	held map[string]*Message
	// Approvals heard, by message id (at most approvalSigners, one per signer, its highest edit, in the order
	// received), and the ids in the order first heard: a message may come after its approval, and newcomers are handed
	// them.
	approvals     map[string][]*AutomodApproval
	approvalOrder []string
	// mo is a members-only space's list and keys (chat_members.go); nil in any other space.
	mo *chatMembers
	// This device's push registration, to follow a members-only space's key.
	pushMu  sync.Mutex
	pushReg *pushRegistered
	// pushScope is, in a members-only space, the scope of the push keys last told of ([PushKeysEvent]), whether or not
	// this device registered; "" in any other space, which never tells of them. Held under pushMu.
	pushScope string
	// In a channel, its group's chat, which holds the roster, the list of channels and the members; and the channel as
	// the group's list says it now (nil where the list no longer names it).
	group   *SpaceChat
	channel *Channel
	// In a group, the chats of its channels open from it, to hand the roster and the list to (under chansMu, taken
	// after c.mu where both are), and the list of channels and the profile held.
	chansMu   sync.Mutex
	chans     []*SpaceChat
	groupList *groupList
	profile   *HeldProfile
	// Hide switches on this room's messages; and the group's timeouts, bans and where reports go (shared with its
	// channels, under their own lock).
	hides hideBook
	mod   *modBooks
	// Messages kept aside because their writer was timed out when they wrote them, the one set aside longest ago first.
	timedAside []*Message
	// When this install sent its latest reports; and the reports that reached it, one for each reporter and target, in
	// the order heard.
	reportsSent  []uint64
	reportsHeard map[string]Report
	reportsOrder []string
}

// ChatOption is a choice made in opening a chat, such as [WithRoster].
type ChatOption func(*chatOptions)

type chatOptions struct {
	roster  *Roster
	members *MembersState
}

// WithRoster starts from a roster held from before (kept from a [RosterEvent], say), believed where it is signed for
// the space's owner: the hub keeps only a room's newest packets, so a roster said long ago may no longer be among them.
func WithRoster(r *Roster) ChatOption { return func(o *chatOptions) { o.roster = r } }

// OpenChat joins space's chat on hub, as name, and asks for what was missed.
func OpenChat(ctx context.Context, hub *Hub, space Space, name string, options ...ChatOption) (*SpaceChat, error) {
	if space.IsChannel() {
		return nil, errors.New("uplink: a channel is opened from its group's chat: group.OpenChannel(id)")
	}
	var o chatOptions
	for _, opt := range options {
		opt(&o)
	}
	return openSpaceChat(ctx, hub, space, name, o, nil, nil)
}

// openSpaceChat opens a chat: of a space, or of a channel of group's (with entry, the channel as its list says it).
func openSpaceChat(ctx context.Context, hub *Hub, space Space, name string, o chatOptions, group *SpaceChat, entry *Channel) (*SpaceChat, error) {
	room, rosterRoom := space.ChatRoom(), space.RosterRoom()
	first := FirstRosterIn(space.Owner, space.Kind, rosterRoom)
	if space.Owner == "" {
		first = FirstRoster("", space.Kind)
	}
	c := newChat(space, room, hub.ID(), name, first)
	c.hub = hub
	if r := o.roster; r != nil && r.Replaces(first) && r.TrustedIn(space.Owner, rosterRoom) {
		c.roster = r.Clone()
	}
	if group != nil {
		// A channel holds its group's list and keys, its own keys made from them, and its timeouts and bans.
		c.group, c.channel, c.mod = group, entry, group.mod
		if space.MembersOnly && group.mo != nil {
			c.mo = channelMembers(group.mo, space)
		}
		group.chansMu.Lock()
		group.chans = append(group.chans, c)
		group.chansMu.Unlock()
	} else if space.MembersOnly {
		c.mo = newChatMembers(space, room, o.members)
	}
	failed := func(err error) (*SpaceChat, error) {
		c.off()
		if group != nil {
			group.forget(c)
		}
		return nil, err
	}
	if c.mo != nil {
		c.pushScope = c.PushKeys().Scope
	}
	// Listen before joining: the room's kept packets come right after the join's answer.
	c.off = hub.On(c.hubSaid)
	if space.MembersOnly {
		a, err := hub.JoinWith(ctx, c.room, space.ChatToken(), Obj{{"mo", space.MembersJoin()}})
		if err != nil {
			return failed(err)
		}
		c.mo.relayChecks = a.Get("mo") == true
	} else if _, err := hub.Join(ctx, c.room, space.ChatToken(), nil); err != nil {
		return failed(err)
	}
	c.greet("", true)
	c.askSync()
	if c.mo != nil {
		c.askMembers()
	}
	return c, nil
}

func newChat(space Space, room, me, name string, roster *Roster) *SpaceChat {
	return &SpaceChat{
		space:   space,
		room:    room,
		me:      me,
		name:    cutText(name, NameMost),
		roster:  roster,
		byID:    map[string]*Message{},
		present: map[string]Person{},

		waiting:  map[string][]*Message{},
		gone:     map[string]*gone{},
		answered: map[string][]time.Time{},

		held:         map[string]*Message{},
		approvals:    map[string][]*AutomodApproval{},
		reactions:    map[string]*list.Element{},
		reactionList: list.New(),
		reactionsOf:  map[string][]string{},
		mod:          &modBooks{},
		reportsHeard: map[string]Report{},
	}
}

// Hub answers the hub the chat is on.
func (c *SpaceChat) Hub() *Hub { return c.hub }

// Space answers the space.
func (c *SpaceChat) Space() Space { return c.space }

// Room answers the chat's room on the hub.
func (c *SpaceChat) Room() string { return c.room }

// On calls fn with everything that happens from now on, on the goroutine that hears it: fn must not block. Answers
// the function that stops it.
func (c *SpaceChat) On(fn func(ChatEvent)) (off func()) { return c.events.on(fn) }

// Expect starts listening now for the first event pick takes, and answers the function that waits for it (or for
// ctx's end). Call it before doing what should make the event happen, then wait.
func (c *SpaceChat) Expect(pick func(ChatEvent) bool) func(ctx context.Context) (ChatEvent, error) {
	return expect(&c.events, func(e ChatEvent) (ChatEvent, bool, error) { return e, pick(e), nil })
}

// Messages answers the messages held, oldest first.
func (c *SpaceChat) Messages() []Message {
	c.mu.Lock()
	defer c.mu.Unlock()
	out := make([]Message, len(c.messages))
	for i, m := range c.messages {
		out[i] = m.copy()
	}
	return out
}

// Message answers the message held with id.
func (c *SpaceChat) Message(id string) (Message, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if m, ok := c.byID[id]; ok {
		return m.copy(), true
	}
	return Message{}, false
}

// People answers who has said they are here, by id.
func (c *SpaceChat) People() []Person {
	c.mu.Lock()
	defer c.mu.Unlock()
	out := make([]Person, 0, len(c.present))
	for _, p := range c.present {
		out = append(out, p)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out
}

// Roster answers the roster believed now.
func (c *SpaceChat) Roster() *Roster {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.roster.Clone()
}

// --- the automod (../automod/README.md) ----------------------------------------------------------------------------

// Automod answers the space's automod rules: as its owner or an admin set them, else [AutomodDefault].
func (c *SpaceChat) Automod() AutomodRules {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.rules().clone()
}

// Held answers the messages the automod held or blocked, oldest first, with why: for a moderator to let through
// ([SpaceChat.Approve]) or take away ([SpaceChat.Delete]).
func (c *SpaceChat) Held() []HeldMessage {
	c.mu.Lock()
	defer c.mu.Unlock()
	held := c.heldInOrder()
	out := make([]HeldMessage, len(held))
	for i, m := range held {
		out[i] = HeldMessage{m.copy(), m.Automod.clone()}
	}
	return out
}

// MayReview answers whether this install may review what the automod holds: the owner, and whoever may manage
// messages.
func (c *SpaceChat) MayReview() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.exempt(c.me)
}

// SetAutomod sets the space's automod rules for everyone in it, signed. Only the owner and admins can.
func (c *SpaceChat) SetAutomod(rules AutomodRules) error {
	c.mu.Lock()
	if !c.roster.CanManage(c.me) {
		c.mu.Unlock()
		return ErrNotAllowed("only the owner and admins set the automod")
	}
	before, owner := c.automod, c.roster.IsOwner(c.me)
	if before == nil {
		before = c.automodGone
	}
	c.mu.Unlock()
	next := NextSpaceAutomod(c.room, rules, before, owner, c.hub.Keys(), nowMs())
	if next == nil {
		return ErrNotAllowed("the automod rules' version is at its ceiling; only the owner can set them")
	}
	if err := c.say(Obj{{"t", "automod"}, {"a", next.JSON()}}, true, ""); err != nil {
		return err
	}
	var out []ChatEvent
	c.mu.Lock()
	if c.newerAutomod(next) {
		out = c.takeAutomod(next)
	}
	c.mu.Unlock()
	c.emit(out)
	return nil
}

// Approve lets a held or blocked message through, for everyone: the owner, or one who manages messages above its
// writer, can.
func (c *SpaceChat) Approve(id string) error {
	c.mu.Lock()
	m, ok := c.held[id]
	if !ok {
		c.mu.Unlock()
		return ErrNoSuchHeldMessage
	}
	if !c.mayApprove(id) {
		c.mu.Unlock()
		return ErrNotAllowed("you can't let their messages through")
	}
	// Hidden by a moderator: shown again first, so the approval lets it through.
	var out []ChatEvent
	if c.hiddenBy(m) != nil {
		var err error
		if out, err = c.sayHide(m, false); err != nil {
			c.mu.Unlock()
			return err
		}
	}
	_, still := c.held[id]
	edited, text := m.Edited, AutomodText(*m)
	c.mu.Unlock()
	c.emit(out)
	if !still {
		return nil
	}
	a := SignAutomodApproval(c.room, id, edited, text, c.hub.Keys())
	if err := c.say(Obj{{"t", "amok"}, {"a", a.JSON()}}, true, ""); err != nil {
		return err
	}
	c.mu.Lock()
	out = c.takeApproval(a)
	c.mu.Unlock()
	c.emit(out)
	return nil
}

// rules answers the rules in force. Holds c.mu; the slices are shared, to read only.
func (c *SpaceChat) rules() AutomodRules {
	if c.automod != nil {
		return c.automod.Rules
	}
	return AutomodDefault()
}

// exempt says whose messages the automod doesn't look at: the owner's, and those of whoever may manage messages.
// Holds c.mu.
func (c *SpaceChat) exempt(id string) bool {
	return c.roster.IsOwner(id) || c.roster.Can(id, PermManageMessages)
}

// shownName answers name as others are shown it: a stand-in where the automod finds it unfit. Holds c.mu.
func (c *SpaceChat) shownName(id, name string) string {
	if id == c.me || c.exempt(id) || AutomodCheckName(name, c.rules()).OK {
		return name
	}
	return AutomodStandIn(id)
}

// verdict answers why m is held or blocked; nil where it is shown (its writer's own, a moderator's, let through as it
// stands, or fine). Holds c.mu.
func (c *SpaceChat) verdict(m *Message) *AutomodVerdict {
	if m.From == c.me {
		return nil
	}
	// Hidden by a moderator: held, whoever wrote it, until it is shown again.
	if c.hiddenBy(m) != nil {
		v := hiddenVerdict()
		return &v
	}
	if c.exempt(m.From) {
		return nil
	}
	if c.letThrough(m) {
		return nil
	}
	v := AutomodCheck(AutomodText(*m), c.rules())
	if v.Action == AutomodAllow {
		return nil
	}
	return &v
}

// consider shows m, or holds it for review where the automod says so. Holds c.mu.
func (c *SpaceChat) consider(m *Message) []ChatEvent {
	m.Name = c.shownName(m.From, m.Name)
	if v := c.verdict(m); v != nil {
		return c.hold(m, v)
	}
	return c.show(m)
}

// hold keeps m out of sight for review: the newest, as many as the chat keeps. Holds c.mu.
func (c *SpaceChat) hold(m *Message, v *AutomodVerdict) []ChatEvent {
	m.Automod = v
	c.held[m.ID] = m
	if len(c.held) > Keep {
		delete(c.held, c.heldInOrder()[0].ID)
	}
	return []ChatEvent{HeldEvent{m.copy(), v.clone()}}
}

// show puts m in the timeline, and what was waiting for it, each looked at in turn. Holds c.mu.
func (c *SpaceChat) show(m *Message) []ChatEvent {
	c.add(m)
	return append([]ChatEvent{MessageEvent{m.copy()}}, c.unwait(m.ID)...)
}

// unwait takes again what waited for id, now shown: each is looked at as if it came now. Holds c.mu.
func (c *SpaceChat) unwait(id string) []ChatEvent {
	lot := c.waiting[id]
	delete(c.waiting, id)
	c.waitingCount -= len(lot)
	var out []ChatEvent
	// Another's may have come under its id while it waited: take passes over it.
	for _, w := range lot {
		out = append(out, c.take(w)...)
	}
	return out
}

// known says whether the message with id is here, shown or held by the automod. Holds c.mu.
func (c *SpaceChat) known(id string) bool {
	return c.byID[id] != nil || c.held[id] != nil
}

// shownChanged looks again at a shown message its writer just edited: taken out of sight where the automod now holds
// it, until a moderator lets it through. Holds c.mu.
func (c *SpaceChat) shownChanged(m *Message) []ChatEvent {
	v := c.verdict(m)
	if v == nil {
		return []ChatEvent{EditedEvent{m.ID, m.From, m.Text}}
	}
	c.drop(m.ID)
	return append([]ChatEvent{DeletedEvent{m.ID, m.From}}, c.hold(m, v)...)
}

// heldChanged looks again at a held message whose words, or whose rules, just changed: let through by `by` where it
// is fine now. Holds c.mu.
func (c *SpaceChat) heldChanged(m *Message, by string) []ChatEvent {
	v := c.verdict(m)
	if v == nil {
		return c.release(m.ID, by)
	}
	m.Automod = v
	return nil
}

// release shows a held message, let through by by. Holds c.mu.
func (c *SpaceChat) release(id, by string) []ChatEvent {
	m, ok := c.held[id]
	if !ok {
		return nil
	}
	delete(c.held, id)
	m.Automod = nil
	return append([]ChatEvent{ReleasedEvent{id, by}}, c.show(m)...)
}

// heldInOrder answers the held messages, oldest first. Holds c.mu.
func (c *SpaceChat) heldInOrder() []*Message {
	out := make([]*Message, 0, len(c.held))
	for _, m := range c.held {
		out = append(out, m)
	}
	slices.SortFunc(out, order)
	return out
}

// letThrough says whether a moderator let m through as it stands, words and all, who may under the roster held now.
// Holds c.mu.
func (c *SpaceChat) letThrough(m *Message) bool {
	all := c.approvals[m.ID]
	if len(all) == 0 {
		return false
	}
	text := AutomodText(*m)
	return slices.ContainsFunc(all, func(a *AutomodApproval) bool {
		return a.Covers(m.Edited, text) && a.CountsFor(m.From, c.roster)
	})
}

// wantsApproval says whether a is news: none held from its signer for its message, or one for an older edit or other
// words. Holds c.mu.
func (c *SpaceChat) wantsApproval(a *AutomodApproval) bool {
	for _, had := range c.approvals[a.ID] {
		if had.By == a.By {
			return a.Edited > had.Edited || (a.Edited == had.Edited && a.Words != had.Words)
		}
	}
	return true
}

// takeApproval keeps a, and lets its message through where it is held and a counts for it. Holds c.mu.
func (c *SpaceChat) takeApproval(a *AutomodApproval) []ChatEvent {
	if !c.wantsApproval(a) {
		return nil
	}
	// For a message held here, only one that counts for its writer: no one else's keeps a moderator's out.
	m, known := c.byID[a.ID]
	if !known {
		m, known = c.held[a.ID]
	}
	if known && !a.CountsFor(m.From, c.roster) {
		return nil
	}
	// Nor one of other words under the same id and time.
	if known && a.Edited == m.Edited && !a.Covers(a.Edited, AutomodText(*m)) {
		return nil
	}
	list, had := c.approvals[a.ID]
	if !had {
		c.approvalOrder = append(c.approvalOrder, a.ID)
	}
	// One per signer, its newest at the back; the first received goes past approvalSigners.
	list = slices.DeleteFunc(slices.Clone(list), func(x *AutomodApproval) bool { return x.By == a.By })
	list = append(list, a)
	if len(list) > approvalSigners {
		list = slices.Clone(list[len(list)-approvalSigners:])
	}
	c.approvals[a.ID] = list
	for len(c.approvalOrder) > Keep {
		delete(c.approvals, c.approvalOrder[0])
		c.approvalOrder = c.approvalOrder[1:]
	}
	if m, ok := c.held[a.ID]; ok && c.verdict(m) == nil {
		return c.release(a.ID, a.By)
	}
	// This install's own, held as it went: no longer marked once an approval that counts covers it, and told so.
	if own, ok := c.byID[a.ID]; ok && own.From == c.me && own.Automod != nil && c.letThrough(own) {
		own.Automod = nil
		return []ChatEvent{ReleasedEvent{a.ID, a.By}}
	}
	return nil
}

// newerAutomod says whether a replaces the rules held. Holds c.mu.
func (c *SpaceChat) newerAutomod(a *SpaceAutomod) bool { return automodNewer(a, c.automod) }

// automodNewer says whether a replaces than (nil: none): a later epoch, then a newer version, or at the same version
// (two admins at once) the signature that sorts last, on every device alike.
func automodNewer(a, than *SpaceAutomod) bool {
	if than != nil && a.Epoch != than.Epoch {
		return a.Epoch > than.Epoch
	}
	return than == nil || a.Version > than.Version || (a.Version == than.Version && a.Sig > than.Sig)
}

// heardAutomod takes rules said in the room: believed where the roster held trusts their signer, kept waiting where
// they are signed rightly by someone it doesn't trust yet. Holds c.mu.
func (c *SpaceChat) heardAutomod(a *SpaceAutomod) []ChatEvent {
	if !c.newerAutomod(a) {
		return nil
	}
	if c.roster.CanManage(a.By) {
		if a.SignedIn(c.room, c.roster) {
			return c.takeAutomod(a)
		}
		return nil
	}
	i := slices.IndexFunc(c.rulesWaiting, func(w *SpaceAutomod) bool { return w.By == a.By })
	if (i >= 0 && !automodNewer(a, c.rulesWaiting[i])) || !a.SignedIn(c.room, c.roster) {
		return nil
	}
	if i >= 0 {
		c.rulesWaiting = slices.Delete(c.rulesWaiting, i, i+1)
	}
	c.rulesWaiting = append(c.rulesWaiting, a.clone())
	if len(c.rulesWaiting) > rulesSigners {
		c.rulesWaiting = slices.Clone(c.rulesWaiting[len(c.rulesWaiting)-rulesSigners:])
	}
	return nil
}

// refusedAgain judges the deletions refused before by the roster just taken. Holds c.mu.
func (c *SpaceChat) refusedAgain() []ChatEvent {
	var out []ChatEvent
	c.refused.judge(func(f refusal) bool {
		m, ok := c.byID[f.id]
		if !ok {
			m, ok = c.held[f.id]
		}
		if !ok {
			return true
		}
		if !above(c.roster, f.by, m.From) || !mayDelete(c.roster, f.by, f.signed, m) {
			return false
		}
		c.drop(f.id)
		out = append(out, DeletedEvent{f.id, m.From})
		return true
	})
	return out
}

// holdRoster holds r in place of the roster held, and answers the events that tells of: in a group (or a space with no
// channels), who the "ban" packets ban by it, at once, so there is no moment without them; then the roster. A channel's
// roster is its group's, bans and all. Holds c.mu.
func (c *SpaceChat) holdRoster(r *Roster) []ChatEvent {
	var out []ChatEvent
	if c.group == nil {
		// Who "ban" packets ban, as held, until applyBans looks again by this roster: no event told twice.
		was := c.roster.AlsoBanned
		if !sameSet(r.AlsoBanned, was) {
			r = r.Clone()
			r.AlsoBanned = cloneMap(was)
		}
		c.roster = r
		out = c.applyBans(was)
	} else {
		c.roster = r
	}
	return append(out, RosterEvent{c.roster.Clone()})
}

// rosterTaken takes the newest of the rules waiting whose signer the roster just taken trusts, where it is newer than
// the rules held, and looks again at what is held. Holds c.mu.
func (c *SpaceChat) rosterTaken(was *Roster) []ChatEvent {
	// Who may turn comments off may have changed: as they stood before it, to tell of a change.
	now := c.roster
	switched := make([]bool, len(c.switches.posts))
	c.roster = was
	for i, id := range c.switches.posts {
		switched[i] = c.commentsOpen(id)
	}
	c.roster = now
	out := c.rosterTakenAutomod()
	// Who may pin, and who may turn comments off, as this roster says.
	out = append(out, c.pinsMayHaveChanged()...)
	for i, id := range slices.Clone(c.switches.posts) {
		out = append(out, c.lookAgainUnder(id, switched[i])...)
	}
	// Who is banned by a "ban" packet, who may hide and who may time out, as this roster says.
	return append(out, c.moderationRosterTaken()...)
}

// rosterTakenAutomod is what a new roster changes of deletions, the automod and what it holds. Holds c.mu.
func (c *SpaceChat) rosterTakenAutomod() []ChatEvent {
	// Deletions heard before it from who it lets delete, before anything held is let through.
	out := c.refusedAgain()
	// Rules whose signer this roster no longer lets set them are let go, as a newcomer wouldn't take them.
	gone := c.automod != nil && !c.roster.CanManage(c.automod.By)
	if gone {
		c.automod, c.automodGone = nil, c.automod
	}
	from := c.rulesWaiting
	if c.automodGone != nil {
		from = append(slices.Clone(from), c.automodGone)
	}
	var best *SpaceAutomod
	for _, w := range from {
		if c.roster.CanManage(w.By) && automodNewer(w, best) {
			best = w
		}
	}
	if best != nil && c.newerAutomod(best) {
		return append(out, c.takeAutomod(best)...) // its signature checked when it was kept; it drops what it overtakes
	}
	if gone {
		out = append(out, AutomodEvent{c.rules().clone()})
	}
	return append(out, c.lookAgain(c.roster.By)...)
}

// lookAgain looks again at what is held, where a new roster or new rules may let it through. Holds c.mu.
func (c *SpaceChat) lookAgain(by string) []ChatEvent {
	var out []ChatEvent
	for _, m := range c.heldInOrder() {
		out = append(out, c.heldChanged(m, by)...)
	}
	return out
}

// takeAutomod believes a, and shows what the new rules let through. Holds c.mu.
func (c *SpaceChat) takeAutomod(a *SpaceAutomod) []ChatEvent {
	c.automod, c.automodGone = a.clone(), nil
	c.rulesWaiting = slices.DeleteFunc(c.rulesWaiting, func(w *SpaceAutomod) bool { return !c.newerAutomod(w) })
	return append([]ChatEvent{AutomodEvent{a.Rules.clone()}}, c.lookAgain(a.By)...)
}

func (c *SpaceChat) emit(es []ChatEvent) {
	for _, e := range es {
		c.events.emit(e)
	}
}

func (c *SpaceChat) hubSaid(e HubEvent) {
	switch e := e.(type) {
	case RoomPacketEvent:
		if e.Room == c.room {
			c.heard(e.From, e.Payload)
		}
	case RoomWentEvent:
		if e.Room == c.room {
			c.mu.Lock()
			delete(c.present, e.ID)
			c.mu.Unlock()
			c.events.emit(LeftEvent{e.ID})
		}
	case RoomCameEvent:
		// A newcomer is told who is here: once, to them alone.
		if e.Room == c.room {
			c.greet(e.ID, false)
		}
	case ClosedEvent:
		c.off()
		c.events.emit(e)
	case PacketEvent:
		// A report sealed to this install, about this room.
		if r, ok := OpenReport(c.hub.Keys(), e.From, e.Payload); ok && r.Room == c.room {
			c.mu.Lock()
			out := c.takeReport(r)
			c.mu.Unlock()
			c.emit(out)
		}
	case TextEvent:
		// The hub put this install out of a members-only room: it is no longer on the list.
		if room, _ := e.JSON.Str("room"); c.mo != nil && room == c.room && e.JSON.Get("out") == "members" {
			c.removedFromList()
		}
	}
}

// take takes m, heard or handed on, where the roster lets its writer write it and what it answers is shown (kept for
// later where that isn't shown yet): shown, or held for review. Answers what that changed. One here already stays as it
// is: only an edit changes a message. Holds c.mu.
func (c *SpaceChat) take(m *Message) []ChatEvent {
	if c.known(m.ID) || m.At > nowMs()+aheadMost {
		return nil
	}
	// Written while its writer was timed out: kept aside, looked at again when their timeouts change.
	if c.timedOutAt(m.From, m.At) != nil {
		c.asideTimedOut(m)
		return nil
	}
	if m.Thread == "" {
		m.Depth = 0
		if !c.mayPost(m.From) {
			return nil
		}
		return c.consider(m)
	}
	parentID := m.Parent
	if parentID == "" {
		parentID = m.Thread
	}
	post, depth, shown, here := c.place(parentID)
	// Under a message of the same post, at most ThreadDepthMost deep: a comment under its post, a reply under a comment
	// or reply of the post "th" names.
	if here && (post != m.Thread || depth >= ThreadDepthMost) {
		return nil
	}
	if shown {
		m.Depth = depth + 1
		if !c.roster.Can(m.From, PermComment) {
			return nil
		}
		// Written while comments on its post were off: kept aside, and taken if they are turned on.
		if p, ok := c.byID[m.Thread]; ok && !c.openAt(p, m.At) {
			c.setAside(m)
			return nil
		}
		return c.consider(m)
	}
	// What it answers isn't here yet, or the automod holds it: it waits.
	c.wait(parentID, m)
	return nil
}

// wait keeps m until parentID is shown. Holds c.mu.
func (c *SpaceChat) wait(parentID string, m *Message) {
	lot := c.waiting[parentID]
	if c.waitingCount < waitingMost && !slices.ContainsFunc(lot, func(w *Message) bool { return w.ID == m.ID }) {
		c.waiting[parentID] = append(lot, m)
		c.waitingCount++
	}
}

// place answers, of the message with id, the post its thread hangs from (its own id for a post) and its depth; shown
// where it is shown or a placeholder, here where it is that or held by the automod. Holds c.mu.
func (c *SpaceChat) place(id string) (post string, depth int, shown, here bool) {
	postOf := func(thread string) string {
		if thread == "" {
			return id
		}
		return thread
	}
	if m, ok := c.byID[id]; ok {
		return postOf(m.Thread), m.Depth, true, true
	}
	if g, ok := c.gone[id]; ok {
		return postOf(g.thread), g.depth, true, true
	}
	if m, ok := c.held[id]; ok {
		return postOf(m.Thread), m.Depth, false, true
	}
	return "", 0, false, false
}

// add puts m, new here, in its place. Holds c.mu.
func (c *SpaceChat) add(m *Message) {
	c.byID[m.ID] = m
	// Shown again (let through after an edit held it, or said again after its deletion): no longer a placeholder.
	if _, ok := c.gone[m.ID]; ok {
		delete(c.gone, m.ID)
		c.goneOrder = slices.DeleteFunc(c.goneOrder, func(id string) bool { return id == m.ID })
	}
	// Mostly at the end: find the place from the back.
	i := len(c.messages)
	for i > 0 && before(m, c.messages[i-1]) {
		i--
	}
	c.messages = slices.Insert(c.messages, i, m)
	for len(c.messages) > Keep {
		delete(c.byID, c.messages[0].ID)
		c.messages = c.messages[1:]
	}
}

// drop takes away the message with id, shown or held by the automod; false where neither. Holds c.mu.
func (c *SpaceChat) drop(id string) bool {
	if _, ok := c.held[id]; ok {
		delete(c.held, id)
		return true
	}
	m, ok := c.byID[id]
	if !ok {
		return false
	}
	delete(c.byID, id)
	if i := slices.Index(c.messages, m); i >= 0 {
		c.messages = slices.Delete(c.messages, i, i+1)
	}
	// Replies under it stay, under a placeholder.
	under := func(x *Message) bool { return x.Parent == id }
	if slices.ContainsFunc(c.messages, under) || c.heldUnder(id) {
		if _, ok := c.gone[id]; !ok {
			c.goneOrder = append(c.goneOrder, id)
		}
		c.gone[id] = &gone{id: id, thread: m.Thread, parent: m.Parent, depth: m.Depth, at: m.At}
		for len(c.gone) > goneMost {
			delete(c.gone, c.goneOrder[0])
			c.goneOrder = c.goneOrder[1:]
		}
	}
	return true
}

// heldUnder says whether the automod holds a message right under id. Holds c.mu.
func (c *SpaceChat) heldUnder(id string) bool {
	for _, h := range c.held {
		if h.Parent == id {
			return true
		}
	}
	return false
}

// say seals what and says it in the room: kept for later comers, or to one alone.
func (c *SpaceChat) say(what Obj, keep bool, to string) error {
	t, _ := what.Str("t")
	return c.sayTextAbout(string(JSON(what)), keep, to, memberKinds[t])
}

// saySigned signs fields as a packet of kind and says it to everyone. Answers the packet's text, to hand on in a history.
func (c *SpaceChat) saySigned(kind string, fields Obj, keep bool) (string, error) {
	packet := SignPacket(c.hub.Keys(), c.room, kind, fields)
	return packet, c.sayText(packet, keep, "")
}

func (c *SpaceChat) sayText(text string, keep bool, to string) error {
	return c.sayTextAbout(text, keep, to, false)
}

func (c *SpaceChat) sayTextAbout(text string, keep bool, to string, aboutMembers bool) error {
	if c.hub == nil {
		return errors.New("uplink: not on a hub")
	}
	var sealed []byte
	var err error
	if c.mo != nil {
		sealed, err = c.mo.seal([]byte(text), aboutMembers)
	} else {
		sealed, err = Seal(c.space.Key(), []byte(text))
	}
	if err != nil {
		return err
	}
	if to != "" && !keep {
		return c.hub.SendRoomTo(c.room, to, sealed)
	}
	return c.hub.SendRoom(c.room, sealed, keep)
}

// Name is the name this install writes under.
func (c *SpaceChat) Name() string {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.name
}

// Rename writes under name from now on, and tells everyone here.
func (c *SpaceChat) Rename(name string) {
	c.mu.Lock()
	c.name = cutText(name, NameMost)
	c.mu.Unlock()
	c.greet("", false)
}

func (c *SpaceChat) greet(to string, ask bool) {
	c.mu.Lock()
	hi := Obj{{"t", "hi"}, {"n", c.name}, {"a", false}}
	c.mu.Unlock()
	if ask {
		hi = append(hi, Field{"q", true})
	}
	_ = c.say(hi, false, to) // closed: nobody to greet
}

func (c *SpaceChat) askSync() {
	c.mu.Lock()
	var since uint64
	if n := len(c.messages); n > 0 {
		since = c.messages[n-1].At
	}
	v, e := c.roster.Version, c.roster.Epoch
	var amv, ame int64
	if c.automod != nil {
		amv, ame = c.automod.Version, c.automod.Epoch
	}
	c.mu.Unlock()
	_ = c.say(Obj{{"t", "sync?"}, {"since", since}, {"v", v}, {"e", e}, {"av", 0}, {"pv", 0}, {"amv", amv}, {"ame", ame}}, false, "")
}

// SendOptions says where a message goes: as a reply, or in a thread.
type SendOptions struct {
	// ReplyTo is the id of the message it replies to.
	ReplyTo string
	// Thread is what it answers: a post (a comment), a comment or a reply (a reply under it), down to
	// [ThreadDepthMost]. One not here is taken for a post.
	Thread string
	// Embeds are cards under the words ([Embed]); with them the words may be empty. A card a reader would leave off
	// is refused, as is a message too big for one of the hub's packets.
	Embeds []Embed
	// CommentsOff sends a post with comments off ("nc"). Passed over in a thread.
	CommentsOff bool
}

// Send writes text in the chat. Answers the message as sent.
func (c *SpaceChat) Send(text string) (Message, error) { return c.SendWith(text, SendOptions{}) }

// SendWith writes text as a reply, or in a thread. Answers the message as sent.
func (c *SpaceChat) SendWith(text string, o SendOptions) (Message, error) {
	t := strings.TrimSpace(text)
	if t == "" && len(o.Embeds) == 0 {
		return Message{}, ErrNothingToSend
	}
	if len(o.Embeds) > EmbedsMost {
		return Message{}, fmt.Errorf("a message has %d embeds at most", EmbedsMost)
	}
	var embeds []Embed
	for _, e := range o.Embeds {
		if err := e.Check(); err != nil {
			return Message{}, err
		}
		// As every reader will read it: trimmed and cut.
		read, err := ParseJSON(JSON(e.JSON()))
		if err != nil {
			return Message{}, fmt.Errorf("an embed no reader would read: %w", err)
		}
		if e, ok := EmbedFromJSON(read); ok {
			embeds = append(embeds, e)
		}
	}
	c.mu.Lock()
	thread, deep, floor := "", 0, uint64(0)
	if o.Thread != "" {
		post, depth, _, here := c.place(o.Thread)
		if here && depth >= ThreadDepthMost {
			c.mu.Unlock()
			return Message{}, fmt.Errorf("too deep: replies nest %d levels at most", ThreadDepthMost)
		}
		// Not here: a comment on it, as ever.
		thread, deep = o.Thread, 1
		if here {
			thread, deep = post, depth+1
		}
		if !c.commentsOpen(thread) {
			c.mu.Unlock()
			return Message{}, ErrNotAllowed("comments are turned off on this post")
		}
		// Readers judge a comment by the switches no later than its time, and a switch may be stamped ahead of this
		// clock (a post's time + 1, or a faster clock): a comment is never stamped before a switch it has seen.
		for _, s := range c.switches.of[thread] {
			floor = max(floor, s.at)
		}
	}
	may, comments, name := c.roster.Can(c.me, PermToWrite(o.Thread != "")), c.roster.Can(c.me, PermComment), c.name
	exempt, rules := c.exempt(c.me), c.rules().clone()
	leads := o.Thread != "" || c.mayPost(c.me)
	timedOut := c.mustNotBeTimedOut()
	c.mu.Unlock()
	if may && !leads {
		return Message{}, ErrNotAllowed("only hosts of the group post in this channel")
	}
	if may && timedOut != nil {
		return Message{}, timedOut
	}
	if !may {
		if comments {
			return Message{}, ErrNotAllowed("this space's roles let you comment, not post")
		}
		return Message{}, ErrNotAllowed("this space's roles don't let you write")
	}
	// What the automod would block isn't sent at all; what it would hold goes, and waits for a moderator.
	var verdict *AutomodVerdict
	if !exempt {
		v := AutomodCheck(AutomodText(Message{Text: firstRunes(t, WordsMost), Embeds: embeds}), rules)
		switch v.Action {
		case AutomodBlock:
			return Message{}, &AutomodBlockedError{v}
		case AutomodHold:
			verdict = &v
		}
	}
	m := &Message{ID: hex.EncodeToString(RandomBytes(8)), From: c.me, Name: name, Text: firstRunes(t, WordsMost),
		At: max(nowMs(), floor), ReplyTo: o.ReplyTo, Thread: thread, Parent: o.Thread, Depth: deep, Embeds: embeds, Signed: true,
		Automod: verdict, NoComments: thread == "" && o.CommentsOff}
	fields := m.JSON()
	if len(JSON(fields)) > MessageMost {
		return Message{}, fmt.Errorf("too big: a message is %d bytes at most", MessageMost)
	}
	if depthOf(fields) > messageDepthMost {
		return Message{}, fmt.Errorf("too deep: a message nests %d objects and lists at most", messageDepthMost)
	}
	packet, err := c.saySigned("msg", fields, true)
	if err != nil {
		return Message{}, err
	}
	m.Raw, m.Packet = fields, packet
	// Pushes: not of what the automod holds, which nobody sees yet.
	if verdict == nil {
		c.hint(*m)
	}
	c.mu.Lock()
	c.take(m)
	out := m.copy()
	c.mu.Unlock()
	return out, nil
}

// --- threads -------------------------------------------------------------------------------------------------------

// Tree answers the post id (or a comment or reply) and everything under it, oldest first at each level by when written
// and then id, as in every library. A deleted message with replies under it is a node with no message; one with none
// is left out. False where id isn't here.
func (c *SpaceChat) Tree(id string) (ThreadNode, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.tree(id)
}

// treeEntry is a message or a placeholder, put under its parent in tree.
type treeEntry struct {
	id      string
	at      uint64
	message *Message
	depth   int
}

// tree is Tree. Holds c.mu.
func (c *SpaceChat) tree(id string) (ThreadNode, bool) {
	under := map[string][]treeEntry{}
	put := func(parent string, n treeEntry) {
		if parent != "" {
			under[parent] = append(under[parent], n)
		}
	}
	for _, m := range c.messages {
		put(m.Parent, treeEntry{m.ID, m.At, m, m.Depth})
	}
	for _, id := range c.goneOrder {
		g := c.gone[id]
		put(g.parent, treeEntry{g.id, g.at, nil, g.depth})
	}
	var node func(n treeEntry, seen int) (ThreadNode, bool)
	node = func(n treeEntry, seen int) (ThreadNode, bool) {
		lot := under[n.id]
		slices.SortStableFunc(lot, func(a, b treeEntry) int {
			if a.at != b.at {
				if a.at < b.at {
					return -1
				}
				return 1
			}
			return strings.Compare(a.id, b.id)
		})
		var children []ThreadNode
		// No deeper than a thread goes, whatever was kept.
		if seen < ThreadDepthMost {
			for _, x := range lot {
				if t, ok := node(x, seen+1); ok {
					children = append(children, t)
				}
			}
		}
		if n.message == nil && len(children) == 0 {
			return ThreadNode{}, false
		}
		t := ThreadNode{ID: n.id, Depth: n.depth, Children: children}
		if n.message != nil {
			m := n.message.copy()
			t.Message = &m
		}
		return t, true
	}
	if m, ok := c.byID[id]; ok {
		return node(treeEntry{id, m.At, m, m.Depth}, m.Depth)
	}
	if g, ok := c.gone[id]; ok {
		return node(treeEntry{id, g.at, nil, g.depth}, g.depth)
	}
	return ThreadNode{}, false
}

// Children answers the messages shown right under id (a post, comment or reply), oldest first.
func (c *SpaceChat) Children(id string) []Message {
	c.mu.Lock()
	defer c.mu.Unlock()
	var out []Message
	for _, m := range c.messages {
		if m.Parent == id {
			out = append(out, m.copy())
		}
	}
	return out
}

// ChildCount answers how many messages are shown right under id. Where id was deleted and this isn't 0, show a
// placeholder.
func (c *SpaceChat) ChildCount(id string) int {
	c.mu.Lock()
	defer c.mu.Unlock()
	n := 0
	for _, m := range c.messages {
		if m.Parent == id {
			n++
		}
	}
	return n
}

// ReplyCount answers how many messages are shown under id, at every depth.
func (c *SpaceChat) ReplyCount(id string) int {
	c.mu.Lock()
	defer c.mu.Unlock()
	n := 0
	var count func(t ThreadNode)
	count = func(t ThreadNode) {
		for _, x := range t.Children {
			if x.Message != nil {
				n++
			}
			count(x)
		}
	}
	if t, ok := c.tree(id); ok {
		count(t)
	}
	return n
}

// --- reactions -----------------------------------------------------------------------------------------------------

// Reactions answers the reactions on message id: each emoji, most first, then the one first used first.
func (c *SpaceChat) Reactions(id string) []ReactionCount {
	c.mu.Lock()
	defer c.mu.Unlock()
	by := map[string][]*reaction{}
	var emoji []string
	for _, k := range c.reactionsOf[id] {
		r := c.reactions[k].Value.(*reaction)
		if !r.on || c.roster.IsBanned(r.by) {
			continue
		}
		if _, ok := by[r.emoji]; !ok {
			emoji = append(emoji, r.emoji)
		}
		by[r.emoji] = append(by[r.emoji], r)
	}
	for _, lot := range by {
		slices.SortFunc(lot, func(a, b *reaction) int {
			if a.at != b.at {
				if a.at < b.at {
					return -1
				}
				return 1
			}
			return strings.Compare(a.by, b.by)
		})
	}
	// Of two emoji as many and first used at once, by their Unicode scalar values: Go compares valid UTF-8 so.
	slices.SortFunc(emoji, func(a, b string) int {
		x, y := by[a], by[b]
		if len(x) != len(y) {
			return len(y) - len(x)
		}
		if x[0].at != y[0].at {
			if x[0].at < y[0].at {
				return -1
			}
			return 1
		}
		return strings.Compare(a, b)
	})
	out := make([]ReactionCount, len(emoji))
	for i, e := range emoji {
		rc := ReactionCount{Emoji: e, Count: len(by[e])}
		for _, r := range by[e] {
			rc.By = append(rc.By, r.by)
			rc.Mine = rc.Mine || r.by == c.me
		}
		out[i] = rc
	}
	return out
}

// React reacts to message id (a post, comment or reply) with emoji, signed; once a person an emoji.
func (c *SpaceChat) React(id, emoji string) error { return c.react(id, emoji, true) }

// Unreact takes back this install's reaction with emoji on message id.
func (c *SpaceChat) Unreact(id, emoji string) error { return c.react(id, emoji, false) }

func (c *SpaceChat) react(id, emoji string, on bool) error {
	if !IsEmoji(emoji) {
		return fmt.Errorf("not a reaction: an emoji is 1 to %d characters, with no spaces", EmojiMost)
	}
	c.mu.Lock()
	if !c.known(id) {
		c.mu.Unlock()
		return ErrNoSuchMessage
	}
	if !c.roster.Can(c.me, PermComment) {
		c.mu.Unlock()
		return ErrNotAllowed("this space's roles don't let you react")
	}
	if err := c.mustNotBeTimedOut(); err != nil {
		c.mu.Unlock()
		return err
	}
	had := c.reactionAt(reactionKey(id, c.me, emoji))
	if (had != nil && had.on) == on {
		c.mu.Unlock()
		return nil
	}
	if on && c.reactedWith(id, c.me) >= ReactionsPerPerson {
		c.mu.Unlock()
		return fmt.Errorf("too many: %d reactions on a message at most", ReactionsPerPerson)
	}
	// Later than the last, or no reader would take it. Said before c.mu is let go, so two are said in the order of
	// their times.
	at := nowMs()
	if had != nil {
		at = max(at, had.at+1)
	}
	packet, err := c.saySigned("react", Obj{{"id", id}, {"e", emoji}, {"on", on}, {"at", at}}, true)
	if err != nil {
		c.mu.Unlock()
		return err
	}
	out := c.takeReaction(&reaction{id: id, by: c.me, emoji: emoji, on: on, at: at, packet: packet})
	c.mu.Unlock()
	c.emit(out)
	return nil
}

// reactionAt answers the reaction held under key; nil where none. Holds c.mu.
func (c *SpaceChat) reactionAt(key string) *reaction {
	if e, ok := c.reactions[key]; ok {
		return e.Value.(*reaction)
	}
	return nil
}

// reactedWith answers how many emoji by has on message id. Holds c.mu.
func (c *SpaceChat) reactedWith(id, by string) int {
	n := 0
	for _, k := range c.reactionsOf[id] {
		if r := c.reactions[k].Value.(*reaction); r.by == by && r.on {
			n++
		}
	}
	return n
}

// takeReaction keeps a signed reaction where it is the newest of its writer's with its emoji on its message (of two as
// new, the packet that sorts last), and its writer may comment. It may come before its message, so it is kept for it.
// Holds c.mu.
func (c *SpaceChat) takeReaction(r *reaction) []ChatEvent {
	if !c.roster.Can(r.by, PermComment) || c.timedOutAt(r.by, r.at) != nil {
		return nil
	}
	key := reactionKey(r.id, r.by, r.emoji)
	had := c.reactionAt(key)
	if had != nil && (had.at > r.at || (had.at == r.at && had.packet >= r.packet)) {
		return nil
	}
	hadOn := had != nil && had.on
	if r.on && !hadOn && c.reactedWith(r.id, r.by) >= ReactionsPerPerson {
		return nil
	}
	if had != nil {
		c.reactionList.Remove(c.reactions[key])
	} else {
		c.reactionsOf[r.id] = append(c.reactionsOf[r.id], key)
	}
	c.reactions[key] = c.reactionList.PushBack(r)
	for len(c.reactions) > reactionsMost {
		front := c.reactionList.Front()
		old := front.Value.(*reaction)
		c.reactionList.Remove(front)
		k := reactionKey(old.id, old.by, old.emoji)
		delete(c.reactions, k)
		lot := slices.DeleteFunc(c.reactionsOf[old.id], func(x string) bool { return x == k })
		if len(lot) == 0 {
			delete(c.reactionsOf, old.id)
		} else {
			c.reactionsOf[old.id] = lot
		}
	}
	if hadOn != r.on {
		return []ChatEvent{ReactionEvent{r.id, r.by, r.emoji, r.on}}
	}
	return nil
}

// Edit edits one of this install's own messages. Words the automod would block are refused, as in sending
// ([AutomodBlockedError]); words it would hold are said, and the message marked held.
func (c *SpaceChat) Edit(id, text string) error {
	t := strings.TrimSpace(text)
	c.mu.Lock()
	m, ok := c.byID[id]
	if !ok {
		c.mu.Unlock()
		return ErrNoSuchMessage
	}
	if m.From != c.me {
		c.mu.Unlock()
		return ErrNotAllowed("only its writer edits a message")
	}
	if !m.Editable() {
		c.mu.Unlock()
		return ErrNotAllowed("only words are edited, not a poll, a sticker or a voice message")
	}
	if err := c.mustNotBeTimedOut(); err != nil {
		c.mu.Unlock()
		return err
	}
	if t == "" {
		c.mu.Unlock()
		return ErrNothingToSend
	}
	// As in sending: what the automod would block isn't said; what it would hold is marked held.
	// Said before c.mu is let go, so that two edits at once are said in the order of their times.
	defer c.mu.Unlock()
	words := firstRunes(t, WordsMost)
	var verdict *AutomodVerdict
	if !c.exempt(c.me) {
		v := AutomodCheck(AutomodText(Message{Text: words, Embeds: m.Embeds, Raw: m.Raw}), c.rules())
		switch v.Action {
		case AutomodBlock:
			return &AutomodBlockedError{v}
		case AutomodHold:
			verdict = &v
		}
	}
	// Later than the last edit, or no reader would take it.
	e := wordsEdit{text: words, at: max(nowMs(), m.Edited+1)}
	var err error
	if e.packet, err = c.saySigned("edit", Obj{{"id", id}, {"x", e.text}, {"ed", e.at}}, true); err != nil {
		return err
	}
	m.edit(c.me, true, e)
	m.Automod = verdict
	return nil
}

// Delete takes a message away, shown or held by the automod: one's own, or anyone's below one with the right to
// manage messages.
func (c *SpaceChat) Delete(id string) error {
	c.mu.Lock()
	m, ok := c.byID[id]
	if !ok {
		m, ok = c.held[id]
	}
	if ok && !MayDeleteBy(c.roster, c.me, m.From) {
		c.mu.Unlock()
		return ErrNotAllowed("you can't delete that message")
	}
	c.mu.Unlock()
	if _, err := c.saySigned("del", Obj{{"id", id}}, true); err != nil {
		return err
	}
	c.mu.Lock()
	dropped := c.drop(id)
	c.mu.Unlock()
	if dropped {
		c.events.emit(DeletedEvent{id, m.From})
	}
	return nil
}

// Typing says this install is typing, or stopped.
func (c *SpaceChat) Typing(on bool) error {
	return c.say(Obj{{"t", "typing"}, {"on", on}}, false, "")
}

// UpdateRoster signs and says a new roster, made by change from the one held. Only the owner and admins can; the owner's
// always replaces whatever an admin signed before it (it starts a new epoch: [Roster.NextBy]).
func (c *SpaceChat) UpdateRoster(change func(r *Roster)) (*Roster, error) {
	// A channel's roster is its group's: changed there, and handed to every channel open from it.
	if c.group != nil {
		return c.group.UpdateRoster(change)
	}
	c.mu.Lock()
	if !c.roster.CanManage(c.me) {
		c.mu.Unlock()
		return nil, ErrNotAllowed("only the owner and admins change the roles")
	}
	held := c.roster
	c.mu.Unlock()
	n, err := held.NextBy(c.me)
	if err != nil {
		return nil, err
	}
	epoch, version := n.Epoch, n.Version
	change(n)
	n.Epoch, n.Version = epoch, version
	signed := n.SignedBy(c.hub.Keys())
	if !signed.TrustedIn(c.space.Owner, c.space.RosterRoom()) || !signed.Replaces(held) {
		return nil, ErrNotAllowed("that roster would not be believed")
	}
	if err := c.say(Obj{{"t", "roster"}, {"r", signed.JSON()}}, true, ""); err != nil {
		return nil, err
	}
	c.emit(c.takeRoster(signed))
	return signed.Clone(), nil
}

// takeRoster believes r where it replaces the one held, and answers what that changed. A group hands it on to its
// channels.
func (c *SpaceChat) takeRoster(r *Roster) []ChatEvent {
	c.mu.Lock()
	if !r.Replaces(c.roster) {
		c.mu.Unlock()
		return nil
	}
	was := c.roster
	out := c.holdRoster(r)
	out = append(out, c.rosterTaken(was)...)
	c.mu.Unlock()
	c.shareRoster()
	return out
}

func (c *SpaceChat) check(p Perm, id, what string) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	if !c.roster.Can(c.me, p) || !c.roster.Outranks(c.me, id) {
		return ErrNotAllowed("you can't " + what + " them")
	}
	return nil
}

// Mute mutes id in the space's calls, for everyone (on false lifts it). Written in the roster, so only the owner and
// admins can.
func (c *SpaceChat) Mute(id string, on bool) error {
	if err := c.check(PermMuteOthers, id, "mute"); err != nil {
		return err
	}
	_, err := c.UpdateRoster(func(r *Roster) {
		if on {
			r.Muted[id] = true
		} else {
			delete(r.Muted, id)
		}
	})
	return err
}

// AnnounceRoster says the roster held again, kept, so the hub keeps it among the room's newest packets for whoever
// joins later. The hub keeps only so many (300 by default); in a busy space a keeper says it again now and then. It is
// the same signed roster, so nobody holding it changes anything. Does nothing where no one has signed one yet.
func (c *SpaceChat) AnnounceRoster() error {
	if c.group != nil {
		return c.group.AnnounceRoster()
	}
	c.mu.Lock()
	r := c.roster.Clone()
	c.mu.Unlock()
	if r.Sig == "" {
		return nil
	}
	return c.say(Obj{{"t", "roster"}, {"r", r.JSON()}}, true, "")
}

// SetRole gives id a role ("moderator", "member", or one of the space's own). Admin is [SpaceChat.GrantAdmin].
func (c *SpaceChat) SetRole(id, role string) error {
	if !c.MaySetRole(id, role) {
		return ErrNotAllowed("you can't give them that role")
	}
	if role == RoleAdmin {
		return c.GrantAdmin(id)
	}
	_, err := c.UpdateRoster(func(r *Roster) {
		r.Assigned[id] = role
		delete(r.AdminGrants, id)
	})
	return err
}

// GrantAdmin names id an admin: only the owner can.
func (c *SpaceChat) GrantAdmin(id string) error {
	c.mu.Lock()
	owner := c.roster.IsOwner(c.me)
	c.mu.Unlock()
	if !owner {
		return ErrNotAllowed("only the owner names admins")
	}
	_, err := c.UpdateRoster(func(r *Roster) { r.GrantAdmin(c.hub.Keys(), id) })
	return err
}

// Remove puts id out now; they can come back.
//
// Deprecated: use [SpaceChat.Kick], which in a members-only space takes them off the list too.
func (c *SpaceChat) Remove(id string) error {
	c.mu.Lock()
	may := MayRemoveBy(c.roster, c.me, id)
	c.mu.Unlock()
	if !may {
		return ErrNotAllowed("you can't remove them")
	}
	_, err := c.saySigned("kick", Obj{{"to", id}}, false)
	return err
}

// Close leaves the chat's room; a group's closes its channels open from it too.
func (c *SpaceChat) Close() error {
	c.mu.Lock()
	was := c.closed
	c.closed = true
	c.mu.Unlock()
	for _, ch := range c.channelChats() {
		_ = ch.Close()
	}
	if c.group != nil {
		c.group.forget(c)
	}
	if c.off != nil {
		c.off()
	}
	if was || c.hub == nil || c.hub.Closed() {
		return nil
	}
	return c.hub.Leave(c.room)
}

// answers says whether this install answers asker's catching up: the lowest name of those here besides them. Holds
// c.mu.
func (c *SpaceChat) answers(asker string) bool {
	lowest := ""
	for id := range c.present {
		if id != asker && (lowest == "" || id < lowest) {
			lowest = id
		}
	}
	return lowest == "" || c.me <= lowest
}

// mayAnswer says whether asker's catching up may be answered now: answersMost times in answersIn. Holds c.mu.
func (c *SpaceChat) mayAnswer(asker string) bool {
	now := time.Now()
	old := func(t time.Time) bool { return now.Sub(t) >= answersIn }
	if _, ok := c.answered[asker]; !ok && len(c.answered) >= PresentMost {
		for id, times := range c.answered {
			if !slices.ContainsFunc(times, func(t time.Time) bool { return !old(t) }) {
				delete(c.answered, id)
			}
		}
		if len(c.answered) >= PresentMost {
			return false
		}
	}
	times := slices.DeleteFunc(c.answered[asker], old)
	may := len(times) < answersMost
	if may {
		times = append(times, now)
	}
	c.answered[asker] = times
	return may
}

// heardOutcome is what came of a packet: what to tell, what to say, and whether this install was put out. Done once c.mu
// is let go.
type heardOutcome struct {
	events  []ChatEvent
	replies []func()
	kicked  bool
}

func (c *SpaceChat) heard(from string, payload []byte) {
	epoch := int64(-1)
	var clear []byte
	if c.mo != nil {
		var stalled bool
		epoch, clear, stalled = c.mo.open(from, payload)
		if stalled {
			c.askKeys(false)
		}
	} else {
		clear = Open(c.space.Key(), payload)
	}
	if clear == nil {
		return
	}
	v, err := ParseJSON(clear)
	if err != nil {
		return
	}
	m, ok := v.(Obj)
	if !ok {
		return
	}
	if to, ok := m.Str("to"); ok && to != c.me {
		return
	}
	if c.mo != nil {
		// Under the seed's key, only what is about the list; under an epoch's, nothing about it, and nothing from anyone
		// off it.
		t, _ := m.Str("t")
		if epoch == 0 {
			if memberKinds[t] {
				c.readMembers(m, from)
			}
			return
		}
		if admitted, known := c.mo.admits(from); memberKinds[t] || (known && !admitted) {
			return
		}
	}

	var out heardOutcome
	c.mu.Lock()
	was := c.roster
	if !c.roster.IsBanned(from) {
		c.read(m, string(clear), from, &out)
	}
	rosterChanged := c.roster != was
	c.mu.Unlock()
	if rosterChanged {
		c.shareRoster()
	}

	for _, say := range out.replies {
		say()
	}
	c.emit(out.events)
	if out.kicked {
		// Put out: no more pushes of the space to this device.
		if c.hub != nil && c.hub.Info().Push {
			_ = c.hub.SendJSON(UnregFrame(c.PushKeys().Scope))
		}
		_ = c.Close()
	}
}

// read reads one packet (m, whose text is clear) that sender sent: where it is signed, its writer is who signed it and
// its fields are the signed ones; where not, its writer is the sender. Holds c.mu.
func (c *SpaceChat) read(m Obj, clear, sender string, out *heardOutcome) {
	t, _ := m.Str("t")
	writer, signed, packet := sender, false, ""
	if m.Has("sg") {
		fields, id, ok := OpenSigned(clear, t, c.room)
		// Someone banned isn't heard through someone else either.
		if !ok || c.roster.IsBanned(id) {
			return
		}
		m, writer, signed, packet = fields, id, true, clear
	}
	roster := c.roster
	switch t {
	case "typing":
		if writer != c.me {
			out.events = append(out.events, TypingEvent{writer, m.Get("on") == true})
		}
	case "hi":
		if writer == c.me {
			break
		}
		if _, ok := c.present[writer]; !ok && len(c.present) >= PresentMost {
			break
		}
		p := Person{ID: writer}
		if n, ok := m.Str("n"); ok {
			p.Name = cutText(n, NameMost)
		}
		p.Name = c.shownName(writer, p.Name)
		if u, ok := m.Str("u"); ok {
			p.Username = cutText(u, NameMost)
		}
		c.present[writer] = p
		out.events = append(out.events, HelloEvent{p})
		if m.Get("q") == true {
			out.replies = append(out.replies, func() { c.greet(writer, false) })
		}
	case "msg":
		if msg, ok := MessageFromJSON(m, writer); ok {
			msg.Signed, msg.Packet = signed, packet
			out.events = append(out.events, c.take(&msg)...)
		}
	case "hist":
		list, _ := m.Get("m").([]any)
		for _, x := range list {
			j, ok := x.(Obj)
			if !ok {
				continue
			}
			if p, ok := j.Str("p"); ok {
				// Signed: read as it would be said live, by its own signature.
				v, err := ParseJSON([]byte(p))
				if err != nil {
					continue
				}
				inner, _ := v.(Obj)
				if t, _ := inner.Str("t"); inner.Has("sg") && (t == "msg" || t == "edit") {
					c.read(inner, p, sender, out)
				}
				continue
			}
			// Unsigned: only the answerer's own, as if they said it now. Whoever else it names (the owner) would be theirs
			// to make up, an admin's too.
			if f, _ := j.Str("f"); f != sender {
				continue
			}
			if msg, ok := MessageFromJSON(j, sender); ok {
				out.events = append(out.events, c.take(&msg)...)
			}
		}
	case "edit":
		id, ok1 := m.Str("id")
		x, ok2 := m.Str("x")
		ed, ok3 := timeIn(m, "ed")
		if !ok1 || !ok2 || !ok3 || ed > nowMs()+aheadMost || c.timedOutAt(writer, ed) != nil {
			break
		}
		// Only its writer's own word: an edit from anyone else is no edit.
		e := wordsEdit{cutText(x, WordsMost), ed, packet}
		if h, ok := c.held[id]; ok {
			// Held, and changed: let through where it is fine now.
			if h.edit(writer, signed, e) {
				out.events = append(out.events, c.heldChanged(h, writer)...)
			}
		} else if msg, ok := c.byID[id]; ok && msg.edit(writer, signed, e) {
			out.events = append(out.events, c.shownChanged(msg)...)
		}
	case "del":
		id, ok := m.Str("id")
		if !ok {
			break
		}
		msg, ok := c.byID[id]
		if !ok {
			msg, ok = c.held[id]
		}
		if !ok {
			break
		}
		if mayDelete(roster, writer, signed, msg) {
			c.drop(id)
			out.events = append(out.events, DeletedEvent{id, msg.From})
		} else if writer != msg.From && !above(roster, writer, msg.From) {
			// Perhaps a moderator's, heard before the roster that says so.
			c.refused.add(sender, refusal{writer, id, signed})
		}
	case "roster":
		r := RosterFromJSON(m.Get("r"))
		if r == nil || !r.TrustedIn(c.space.Owner, c.space.RosterRoom()) {
			break
		}
		// In a channel, the group's: the group takes it and hands it to its channels.
		if g := c.group; g != nil {
			out.replies = append(out.replies, func() { g.emit(g.takeRoster(r)) })
		} else if r.Replaces(roster) {
			out.events = append(out.events, c.holdRoster(r)...)
			out.events = append(out.events, c.rosterTaken(roster)...)
		}
	case "group":
		// A group's channels: the owner's, signed, in the group's own room.
		v, at, ok := versionOf(m)
		channels, okC := channelsOf(m.Get("ch"))
		if !signed || !ok || !okC || c.group != nil || !roster.IsOwner(writer) || at > nowMs()+aheadMost {
			break
		}
		if l := (&groupList{signedVersion{v, at, packet}, channels}); c.takeGroupList(l) {
			out.events = append(out.events, ChannelsEvent{slices.Clone(channels)})
			out.replies = append(out.replies, func() { c.shareChannels(channels) })
		}
	case "gprof":
		v, at, ok := versionOf(m)
		if !signed || !ok || c.group != nil || !roster.IsOwner(writer) || at > nowMs()+aheadMost {
			break
		}
		if p := (&HeldProfile{V: v, At: at, Profile: profileOf(m), Packet: packet}); c.takeProfile(p) {
			out.events = append(out.events, ProfileEvent{p.Profile})
		}
	case "kick":
		// Only from whoever signed it, as the hub says: nobody hands a kick on, so one that comes from anyone else is an
		// old one said again.
		if to, _ := m.Str("to"); to == c.me && writer == sender && roster.Can(writer, PermRemoveMembers) && roster.Outranks(writer, c.me) {
			out.events = append(out.events, RemovedEvent{roster.IsBanned(c.me)})
			out.kicked = true
		}
	case "sync?":
		if writer != c.me && c.mayAnswer(writer) {
			for _, p := range c.answerSync(writer, m, roster) {
				out.replies = append(out.replies, func() { _ = c.say(p, false, writer) })
			}
		}
	case "automod":
		// Signed by the owner or an admin, whoever passes it on.
		if a := SpaceAutomodFromJSON(m.Get("a")); a != nil {
			out.events = append(out.events, c.heardAutomod(a)...)
		}
	case "amok":
		if a := AutomodApprovalFromJSON(m.Get("a")); a != nil && a.By == writer && c.wantsApproval(a) && a.SignedIn(c.room) {
			out.events = append(out.events, c.takeApproval(a)...)
		}
	case "react":
		// Signed only: who reacted is never the relay's word.
		id, ok := m.Str("id")
		e, _ := m.Str("e")
		on, isBool := m.Get("on").(bool)
		if !signed || !ok || id == "" || utf8.RuneCountInString(id) > 64 || !IsEmoji(e) || !isBool {
			break
		}
		if at, ok := timeIn(m, "at"); ok && at <= nowMs()+aheadMost {
			out.events = append(out.events, c.takeReaction(&reaction{id: id, by: writer, emoji: e, on: on, at: at, packet: packet})...)
		}
	case "pins":
		// Signed only, as reactions: who pinned is never the relay's word.
		ids, ok := pinIDsOf(m.Get("ids"))
		at, okAt := timeIn(m, "at")
		if !signed || !ok || !okAt || at > nowMs()+aheadMost {
			break
		}
		out.events = append(out.events, c.takePins(&pinList{by: writer, ids: ids, at: at, packet: packet})...)
	case "cmts":
		id, _ := m.Str("id")
		on, isBool := m.Get("on").(bool)
		at, okAt := timeIn(m, "at")
		if !signed || !isMessageID(m.Get("id")) || !isBool || !okAt || at > nowMs()+aheadMost {
			break
		}
		out.events = append(out.events, c.takeSwitch(&commentSwitch{id: id, by: writer, on: on, at: at, packet: packet})...)
	case "hide", "tmo", "ban", "rkeys":
		// Moderation (chat_moderation.go): signed only, as pins.
		if signed {
			c.readModeration(t, m, writer, packet, out)
		}
	case "marks":
		// Pin lists and comment switches handed on with a history: each read by its own signature, whoever passes it.
		list, _ := m.Get("p").([]any)
		if len(list) > answerMost {
			list = list[:answerMost]
		}
		for _, x := range list {
			p, ok := x.(string)
			if !ok {
				continue
			}
			v, err := ParseJSON([]byte(p))
			if err != nil {
				continue
			}
			if inner, ok := v.(Obj); ok && inner.Has("sg") {
				if t, _ := inner.Str("t"); markKinds[t] {
					c.read(inner, p, sender, out)
				}
			}
		}
	case "reacts":
		// Reactions handed on with a history: each read by its own signature, whoever passes it.
		list, _ := m.Get("r").([]any)
		if len(list) > answerMost {
			list = list[:answerMost]
		}
		for _, x := range list {
			p, ok := x.(string)
			if !ok {
				continue
			}
			v, err := ParseJSON([]byte(p))
			if err != nil {
				continue
			}
			if inner, ok := v.(Obj); ok && inner.Has("sg") {
				if t, _ := inner.Str("t"); t == "react" {
					c.read(inner, p, sender, out)
				}
			}
		}
	case "amoks":
		// Approvals handed on with a history: each signed by its moderator, whoever passes it.
		list, _ := m.Get("a").([]any)
		if len(list) > answerMost {
			list = list[:answerMost]
		}
		for _, j := range list {
			if a := AutomodApprovalFromJSON(j); a != nil && c.wantsApproval(a) && a.SignedIn(c.room) {
				out.events = append(out.events, c.takeApproval(a)...)
			}
		}
	}
}

// answerSync answers what asker missed, where this install is the one to (held messages too, then the approvals of
// what it hands on), and the automod's rules and the roster where theirs are older. Holds c.mu; answers what to say to
// asker alone once it is let go.
func (c *SpaceChat) answerSync(asker string, m Obj, roster *Roster) []Obj {
	var says []Obj
	if c.answers(asker) {
		since, _ := timeIn(m, "since")
		fromAt, _ := timeIn(m, "from")
		var have map[string]bool
		if list, ok := m.Get("have").([]any); ok {
			have = map[string]bool{}
			for _, x := range list {
				if s, ok := x.(string); ok {
					have[s] = true
				}
			}
		}
		known := c.messages
		if len(c.held) > 0 {
			known = slices.Clone(c.messages)
			for _, h := range c.held {
				known = append(known, h)
			}
			slices.SortFunc(known, order)
		}
		var all []*Message
		// In a members-only space, only what was said in the epochs the asker is owed.
		cutoff := c.historyFrom(asker)
		for _, x := range known {
			if float64(x.At) < cutoff {
				continue
			}
			if have == nil {
				if x.At > since {
					all = append(all, x)
				}
			} else if (x.At >= fromAt || x.At > since) && !have[firstRunes(x.ID, 12)] {
				all = append(all, x)
			}
		}
		if len(all) > answerMost {
			all = all[len(all)-answerMost:]
		}
		// In lots that fit one packet of the relay's 64 KB.
		var lot []any
		size := 0
		flush := func() {
			says = append(says, Obj{{"t", "hist"}, {"to", asker}, {"m", lot}})
			lot, size = nil, 0
		}
		for _, x := range all {
			for _, j := range x.stored() {
				n := len(JSON(j))
				if size+n > histLot && len(lot) > 0 {
					flush()
				}
				size += n
				lot = append(lot, j)
			}
		}
		if len(lot) > 0 {
			flush()
		}
		// The approvals of what was handed on, after it: an older build has no case for amoks and passes over it.
		ids := make(map[string]bool, len(all))
		for _, x := range all {
			ids[x.ID] = true
		}
		var approvals []any
		for _, id := range c.approvalOrder {
			if ids[id] {
				for _, a := range c.approvals[id] {
					approvals = append(approvals, a.JSON())
				}
			}
		}
		for i := 0; i < len(approvals); i += approvalLot {
			says = append(says, Obj{{"t", "amoks"}, {"to", asker}, {"a", approvals[i:min(i+approvalLot, len(approvals))]}})
		}
		// And their reactions, each its latest packet: an older build passes over "reacts" too.
		var reactions []any
		for _, x := range all {
			for _, k := range c.reactionsOf[x.ID] {
				reactions = append(reactions, c.reactions[k].Value.(*reaction).packet)
			}
		}
		for i := 0; i < len(reactions); i += reactionsLot {
			says = append(says, Obj{{"t", "reacts"}, {"to", asker}, {"r", reactions[i:min(i+reactionsLot, len(reactions))]}})
		}
		// And the pin list that counts, and the comment switches on what was handed on: "marks", passed over by older
		// builds.
		var marks []any
		if l := c.pinBook.current(roster); l != nil {
			marks = append(marks, l.packet)
		}
		if c.groupList != nil {
			marks = append(marks, c.groupList.packet)
		}
		if c.profile != nil {
			marks = append(marks, c.profile.Packet)
		}
		for _, x := range all {
			for _, s := range c.switches.of[x.ID] {
				marks = append(marks, s.packet)
			}
		}
		// Hide switches on what was handed on; and, in the group's room, timeouts, bans and where reports go.
		marks = append(marks, c.moderationMarks(all, roster)...)
		for i := 0; i < len(marks); i += marksLot {
			says = append(says, Obj{{"t", "marks"}, {"to", asker}, {"p", marks[i:min(i+marksLot, len(marks))]}})
		}
	}
	if am := c.automod; am != nil {
		ame, _ := timeIn(m, "ame")
		amv, _ := timeIn(m, "amv")
		if e := uint64(am.Epoch); e > ame || (e == ame && uint64(am.Version) > amv) {
			says = append(says, Obj{{"t", "automod"}, {"to", asker}, {"a", am.JSON()}})
		}
	}
	if roster.Sig != "" {
		e, _ := intIn(m, "e", 0, VersionMost)
		v, ok := intIn(m, "v", 0, VersionMost)
		if !ok {
			v = -1
		}
		if roster.Epoch > e || (roster.Epoch == e && roster.Version > v) {
			r := roster.JSON()
			says = append(says, Obj{{"t", "roster"}, {"to", asker}, {"r", r}})
		}
	}
	return says
}
