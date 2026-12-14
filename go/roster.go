package uplink

import (
	"encoding/hex"
	"regexp"
	"slices"
	"sort"
	"strings"
)

// A space's roles, signed by its owner or an admin (lib/voice/roles.dart, core/src/roster.rs): who may write,
// moderate, remove and ban. Every device enforces what the roster says of what it hears, since the relay checks none
// of it; a roster is believed only where its signature checks out and its signer may manage the space.

// Perm is what a role lets someone do. Its string is its word on the wire.
type Perm string

const (
	PermSpeak          Perm = "speak"
	PermVideo          Perm = "video"
	PermChat           Perm = "chat"
	PermInvite         Perm = "invite"
	PermMuteOthers     Perm = "muteOthers"
	PermRemoveMembers  Perm = "removeMembers"
	PermBan            Perm = "ban"
	PermManageMessages Perm = "manageMessages"
	PermUploadFiles    Perm = "uploadFiles"
	PermManageFiles    Perm = "manageFiles"
	// PermComment writes under a post, in its thread, without starting one: a feed where leaders post and everyone
	// comments. Send messages (PermChat) covers it, so a role with chat need not name it; new permissions go at the end.
	PermComment Perm = "comment"
)

// Perms are every permission, in the app's order: the order a role's list is written in.
var Perms = []Perm{PermSpeak, PermVideo, PermChat, PermInvite, PermMuteOthers, PermRemoveMembers, PermBan,
	PermManageMessages, PermUploadFiles, PermManageFiles, PermComment}

func isPerm(s string) bool { return slices.Contains(Perms, Perm(s)) }

// PermsOf answers the permissions a space of kind has.
func PermsOf(kind SpaceKind) []Perm {
	var out []Perm
	for _, p := range Perms {
		if kind == KindFiles || (p != PermUploadFiles && p != PermManageFiles) {
			out = append(out, p)
		}
	}
	return out
}

// The built-in roles' ids.
const (
	RoleAdmin     = "admin"
	RoleModerator = "moderator"
	RoleMember    = "member"
)

// Role is a role.
type Role struct {
	ID    string
	Name  string
	Perms map[Perm]bool
	// Extra holds permissions from a newer build, kept as they came.
	Extra []string
	// Rank: higher outranks lower.
	Rank int64
	// Color is "#rrggbb", or "".
	Color string
	// Rest is anything else a newer build wrote, kept so its signature still checks out.
	Rest Obj
}

func newRole(id, name string, rank int64, perms ...Perm) Role {
	r := Role{ID: id, Name: name, Rank: rank, Perms: map[Perm]bool{}}
	for _, p := range perms {
		r.Perms[p] = true
	}
	return r
}

// DefaultRoles answers Admin, Moderator and Member, as a new space of kind has them.
func DefaultRoles(kind SpaceKind) []Role {
	moderator := []Perm{PermSpeak, PermVideo, PermChat, PermInvite, PermMuteOthers, PermRemoveMembers, PermManageMessages}
	member := []Perm{PermSpeak, PermVideo, PermChat, PermInvite}
	if kind == KindFiles {
		moderator = append(moderator, PermUploadFiles, PermManageFiles)
		member = append(member, PermUploadFiles)
	}
	return []Role{
		// Send messages covers comment, so the admins' role doesn't name it: a new space's roster reads as it did.
		newRole(RoleAdmin, "Admin", 30, slices.DeleteFunc(PermsOf(kind), func(p Perm) bool { return p == PermComment })...),
		newRole(RoleModerator, "Moderator", 20, moderator...),
		newRole(RoleMember, "Member", 10, member...),
	}
}

// Can answers whether the role lets one do p.
func (r Role) Can(p Perm) bool { return r.Perms[p] }

// JSON answers the role as written into a roster: unknown fields first, then id, name, permissions in the app's
// order, rank, colour.
func (r Role) JSON() Obj {
	var o Obj
	for _, f := range r.Rest {
		switch f.Key {
		case "id", "n", "p", "r", "c":
			continue
		}
		if f.Value != nil {
			o = append(o, f)
		}
	}
	p := []string{}
	for _, x := range Perms {
		if r.Perms[x] {
			p = append(p, string(x))
		}
	}
	p = append(p, r.Extra...)
	o = append(o, Field{"id", r.ID}, Field{"n", r.Name}, Field{"p", p}, Field{"r", r.Rank})
	if r.Color != "" {
		o = append(o, Field{"c", r.Color})
	}
	return o
}

var colorPattern = regexp.MustCompile(`^#[0-9a-fA-F]{6}$`)

// RoleFromJSON reads a role from a roster's JSON ([ParseJSON]); false where a field it needs is missing.
func RoleFromJSON(j any) (Role, bool) {
	o, ok := j.(Obj)
	if !ok {
		return Role{}, false
	}
	id, ok1 := o.Str("id")
	name, ok2 := o.Str("n")
	rank, ok3 := intIn(o, "r", -2_147_483_648, 2_147_483_647)
	ps, ok4 := o.Get("p").([]any)
	if !ok1 || !ok2 || !ok3 || !ok4 {
		return Role{}, false
	}
	r := Role{ID: id, Name: name, Rank: rank, Perms: map[Perm]bool{}}
	for _, p := range ps {
		s, isStr := p.(string)
		if !isStr {
			return Role{}, false
		}
		if isPerm(s) {
			r.Perms[Perm(s)] = true
		} else {
			r.Extra = append(r.Extra, s)
		}
	}
	if c, ok := o.Str("c"); ok && colorPattern.MatchString(c) {
		r.Color = strings.ToLower(c)
	}
	for _, f := range o {
		switch f.Key {
		case "id", "n", "p", "r", "c":
		default:
			// What a newer build wrote is signed with the rest, so it is read only where every library writes it alike.
			if isIndex(f.Key) || !sameEverywhere(f.Value) {
				return Role{}, false
			}
			r.Rest = append(r.Rest, f)
		}
	}
	return r, true
}

func (r Role) clone() Role {
	c := r
	c.Perms = map[Perm]bool{}
	for k, v := range r.Perms {
		c.Perms[k] = v
	}
	c.Extra = slices.Clone(r.Extra)
	c.Rest = slices.Clone(r.Rest)
	return c
}

// Roster is a space's roster: its roles, who holds which, who is banned or muted, and the signature that makes it
// believed.
type Roster struct {
	// Owner is the owner's public key (33 bytes as hex); empty for a space with no owner.
	Owner string
	// Version: only a higher one, or one of a later epoch, replaces one held ([Roster.NewerThan]).
	Version int64
	Roles   []Role
	// Assigned maps a name to its role's id.
	Assigned map[string]string
	// AdminGrants maps a name to the owner's signature naming them admin (128 hex).
	AdminGrants map[string]string
	Banned      map[string]bool
	// AlsoBanned are those banned by a signed "ban" packet that counts (PROTOCOL.md, "Moderation"), as the chat holding
	// this roster found them: banned as those in Banned are. Never signed or written: not part of the roster.
	AlsoBanned map[string]bool
	Muted      map[string]bool
	// Newcomer is the role of anyone not assigned one.
	Newcomer string
	// By, ByKey and Sig are who signed it, their public key and the signature; "" where unsigned.
	By, ByKey, Sig string
	// Room is the space's chat room, in a roster of form 2 (PROTOCOL.md): what binds it, and its grants, to one space.
	// "" in form 1, the app's, which any space of the same owner would believe.
	Room string
	// Epoch is form 2's: only the owner starts one, and a roster of a later epoch replaces any of an earlier one.
	Epoch int64
	// EpochSig is the owner's signature over the epoch (128 hex), where the epoch is above 0; "" where it is 0.
	EpochSig string
}

// FirstRoster answers a new space's roster: the default roles, nobody assigned.
func FirstRoster(owner string, kind SpaceKind) *Roster {
	return &Roster{Owner: owner, Roles: DefaultRoles(kind), Assigned: map[string]string{},
		AdminGrants: map[string]string{}, Banned: map[string]bool{}, Muted: map[string]bool{}, Newcomer: RoleMember}
}

// FirstRosterIn answers a new space's roster in form 2, bound to its chat room: what every library writes from now on.
// Its moderators may ban too (a "ban" packet, as they can't sign the roster: PROTOCOL.md, "Moderation"); a roster that
// names no roles still reads as [DefaultRoles].
func FirstRosterIn(owner string, kind SpaceKind, room string) *Roster {
	r := FirstRoster(owner, kind)
	r.Room = room
	for i := range r.Roles {
		if r.Roles[i].ID == RoleModerator {
			r.Roles[i].Perms[PermBan] = true
		}
	}
	return r
}

func (r *Roster) ownerID() string {
	k, err := hex.DecodeString(r.Owner)
	if err != nil {
		return ""
	}
	return IDOf(k)
}

// HasOwner answers whether the space has an owner.
func (r *Roster) HasOwner() bool { return r.Owner != "" }

// IsOwner answers whether id is the space's owner.
func (r *Roster) IsOwner(id string) bool { return r.HasOwner() && id == r.ownerID() }

func (r *Roster) roles() []Role {
	if len(r.Roles) == 0 {
		return DefaultRoles(KindVoice)
	}
	return r.Roles
}

// RoleByID answers the role with id, and whether there is one.
func (r *Roster) RoleByID(id string) (Role, bool) {
	for _, x := range r.roles() {
		if x.ID == id {
			return x, true
		}
	}
	return Role{}, false
}

// GrantMessage answers the message an owner signs to name id an admin, in form 1 (good in every space of the owner's).
func GrantMessage(owner, id string) []byte { return []byte("ghost-hangout admin|" + owner + "|" + id) }

// GrantMessageIn answers the message an owner signs to name id an admin of the space whose chat room is room (form 2).
func GrantMessageIn(owner, room, id string) []byte {
	return []byte("ghost-hangout admin v2|" + owner + "|" + room + "|" + id)
}

// EpochMessage answers the message an owner signs to start an epoch of the roster of the space whose chat room is room.
func EpochMessage(owner, room string, epoch int64) []byte {
	return []byte("ghost-hangout epoch v2|" + owner + "|" + room + "|" + itoa(epoch))
}

func (r *Roster) grantBytes(id string) []byte {
	if r.Room != "" {
		return GrantMessageIn(r.Owner, r.Room, id)
	}
	return GrantMessage(r.Owner, id)
}

// byOwner says whether sig (hex) is the owner's over message.
func (r *Roster) byOwner(sig string, message []byte) bool {
	owner, err1 := hex.DecodeString(r.Owner)
	s, err2 := hex.DecodeString(sig)
	return err1 == nil && err2 == nil && Verify(owner, message, s)
}

func (r *Roster) granted(id string) bool {
	g, ok := r.AdminGrants[id]
	return ok && r.HasOwner() && r.byOwner(g, r.grantBytes(id))
}

// RoleOf answers the role id holds.
func (r *Roster) RoleOf(id string) Role {
	defaults := DefaultRoles(KindVoice)
	if r.IsOwner(id) {
		if a, ok := r.RoleByID(RoleAdmin); ok {
			return a
		}
		return defaults[0]
	}
	named, ok := r.Assigned[id]
	if !ok {
		named = r.Newcomer
	}
	if named == RoleAdmin && !r.granted(id) {
		if r.Newcomer == RoleAdmin {
			named = RoleMember
		} else {
			named = r.Newcomer
		}
	}
	if x, ok := r.RoleByID(named); ok {
		return x
	}
	if x, ok := r.RoleByID(RoleMember); ok {
		return x
	}
	return defaults[2]
}

// IsBanned answers whether id is banned: in the roster, or by a "ban" packet ([Roster.AlsoBanned]). Never the owner.
func (r *Roster) IsBanned(id string) bool {
	return !r.IsOwner(id) && (r.Banned[id] || r.AlsoBanned[id])
}

// Can answers whether id may do p.
func (r *Roster) Can(id string, p Perm) bool {
	if r.IsOwner(id) {
		return true
	}
	if r.IsBanned(id) {
		return false
	}
	if p == PermSpeak && r.Muted[id] {
		return false
	}
	perms := DefaultRoles(KindVoice)[2].Perms
	if r.HasOwner() {
		perms = r.RoleOf(id).Perms
	}
	// Whoever may send messages may comment.
	return perms[p] || (p == PermComment && perms[PermChat])
}

// PermToWrite answers what writing takes: PermComment in a thread, PermChat anywhere else.
func PermToWrite(inThread bool) Perm {
	if inThread {
		return PermComment
	}
	return PermChat
}

// CanManage answers whether id may change the roster.
func (r *Roster) CanManage(id string) bool {
	return r.IsOwner(id) || (r.HasOwner() && !r.IsBanned(id) && r.RoleOf(id).ID == RoleAdmin)
}

// Outranks answers whether actor is above target.
func (r *Roster) Outranks(actor, target string) bool {
	if actor == target || r.IsOwner(target) {
		return false
	}
	if r.IsOwner(actor) {
		return true
	}
	return r.RoleOf(actor).Rank > r.RoleOf(target).Rank
}

func sortedKeys(m map[string]bool) []string {
	out := []string{}
	for k, v := range m {
		if v {
			out = append(out, k)
		}
	}
	sort.Strings(out)
	return out
}

func orNil(s string) any {
	if s == "" {
		return nil
	}
	return s
}

func (r *Roster) body() Obj {
	roles := []Obj{}
	for _, x := range r.Roles {
		roles = append(roles, x.JSON())
	}
	nz := func(m map[string]string) map[string]string {
		if m == nil {
			return map[string]string{}
		}
		return m
	}
	b := Obj{{"o", r.Owner}, {"v", r.Version}, {"roles", roles}, {"a", nz(r.Assigned)}, {"g", nz(r.AdminGrants)},
		{"b", sortedKeys(r.Banned)}, {"m", sortedKeys(r.Muted)}, {"n", r.Newcomer}}
	if r.Room != "" {
		b = append(b, Field{"rm", r.Room}, Field{"sv", 2}, Field{"e", r.Epoch})
		if r.Epoch > 0 {
			b = append(b, Field{"es", orNil(r.EpochSig)})
		}
	}
	return b
}

// SignedBytes answers what is signed: "ghost-hangout roster|" (form 1) or "ghost-hangout roster v2|" (form 2) and the
// roster as JSON, its signer in it.
func (r *Roster) SignedBytes() []byte {
	b := append(r.body(), Field{"by", orNil(r.By)}, Field{"k", orNil(r.ByKey)})
	head := "ghost-hangout roster|"
	if r.Room != "" {
		head = "ghost-hangout roster v2|"
	}
	return append([]byte(head), JSON(b)...)
}

// JSON answers the roster as said in a space's chat.
func (r *Roster) JSON() Obj {
	return append(r.body(), Field{"by", orNil(r.By)}, Field{"k", orNil(r.ByKey)}, Field{"s", orNil(r.Sig)})
}

// RosterFromJSON reads a roster ([ParseJSON]) strictly (PROTOCOL.md): every id 32 lowercase hex digits, every number an
// integer in its range, every role whole. Nil for anything else.
func RosterFromJSON(j any) *Roster {
	o, ok := j.(Obj)
	if !ok {
		return nil
	}
	owner, ok := o.Str("o")
	if !ok || (owner != "" && !isHex(owner, 66)) {
		return nil
	}
	version, ok := intIn(o, "v", 0, VersionMost)
	if !ok {
		return nil
	}
	r := &Roster{Owner: owner, Version: version, Newcomer: RoleMember}
	if r.Assigned, ok = idStrings(o, "a"); !ok {
		return nil
	}
	if r.AdminGrants, ok = idStrings(o, "g"); !ok {
		return nil
	}
	if r.Banned, ok = idSet(o, "b"); !ok {
		return nil
	}
	if r.Muted, ok = idSet(o, "m"); !ok {
		return nil
	}
	if o.Has("n") {
		if r.Newcomer, ok = o.Str("n"); !ok {
			return nil
		}
	}
	for _, f := range []struct {
		key string
		to  *string
	}{{"by", &r.By}, {"k", &r.ByKey}, {"s", &r.Sig}} {
		if o.Get(f.key) == nil {
			continue
		}
		if *f.to, ok = o.Str(f.key); !ok {
			return nil
		}
	}
	if o.Has("roles") {
		roles, ok := o.Get("roles").([]any)
		if !ok {
			return nil
		}
		for _, x := range roles {
			role, ok := RoleFromJSON(x)
			if !ok {
				return nil
			}
			r.Roles = append(r.Roles, role)
		}
	}
	// Form 2 says so with "sv"; form 1 has none of its fields.
	if !o.Has("sv") {
		if o.Has("rm") || o.Has("e") || o.Has("es") {
			return nil
		}
		return r
	}
	if _, ok := intIn(o, "sv", 2, 2); !ok {
		return nil
	}
	if r.Room, ok = o.Str("rm"); !ok || !isHex(r.Room, 32) {
		return nil
	}
	if r.Epoch, ok = intIn(o, "e", 0, VersionMost); !ok {
		return nil
	}
	if r.Epoch == 0 {
		if o.Has("es") {
			return nil
		}
		return r
	}
	if r.EpochSig, ok = o.Str("es"); !ok || !isHex(r.EpochSig, 128) {
		return nil
	}
	return r
}

// idStrings reads the object under key, names to strings; empty where there is none, false where it is anything else.
func idStrings(o Obj, key string) (map[string]string, bool) {
	m := map[string]string{}
	if !o.Has(key) {
		return m, true
	}
	x, ok := o.Get(key).(Obj)
	if !ok {
		return nil, false
	}
	for _, f := range x {
		s, ok := f.Value.(string)
		if !ok || !isID(f.Key) {
			return nil, false
		}
		m[f.Key] = s
	}
	return m, true
}

// idSet reads the list of names under key; empty where there is none, false where it is anything else.
func idSet(o Obj, key string) (map[string]bool, bool) {
	m := map[string]bool{}
	if !o.Has(key) {
		return m, true
	}
	x, ok := o.Get(key).([]any)
	if !ok {
		return nil, false
	}
	for _, v := range x {
		s, ok := v.(string)
		if !ok || !isID(s) {
			return nil, false
		}
		m[s] = true
	}
	return m, true
}

// TrustedFor answers whether this roster, in form 1, is to be believed for a space owned by owner. A roster of form 2 is
// believed only in its space: [Roster.TrustedIn].
func (r *Roster) TrustedFor(owner string) bool { return r.Room == "" && r.believed(owner) }

// TrustedIn answers whether this roster is to be believed in the space owned by owner whose chat room is room: form 1 as
// [Roster.TrustedFor], form 2 only where it names this room and its epoch is the owner's.
func (r *Roster) TrustedIn(owner, room string) bool {
	if r.Room == "" {
		return r.believed(owner)
	}
	if r.Room != room {
		return false
	}
	if r.Epoch == 0 {
		return r.EpochSig == "" && r.believed(owner)
	}
	return r.Epoch > 0 && r.byOwner(r.EpochSig, EpochMessage(r.Owner, room, r.Epoch)) && r.believed(owner)
}

func (r *Roster) believed(owner string) bool {
	if r.Version < 0 || r.Version > VersionMost || r.Epoch < 0 || r.Epoch > VersionMost {
		return false
	}
	if owner == "" || r.Owner != owner || r.By == "" || r.ByKey == "" || r.Sig == "" {
		return false
	}
	k, err1 := hex.DecodeString(r.ByKey)
	s, err2 := hex.DecodeString(r.Sig)
	if err1 != nil || err2 != nil || IDOf(k) != r.By || !Verify(k, r.SignedBytes(), s) || !r.CanManage(r.By) {
		return false
	}
	for id, role := range r.Assigned {
		if role == RoleAdmin && !r.granted(id) {
			return false
		}
	}
	oid := r.ownerID()
	if r.Banned[oid] || r.Muted[oid] {
		return false
	}
	_, hasAdmin := r.RoleByID(RoleAdmin)
	_, hasNewcomer := r.RoleByID(r.Newcomer)
	return hasAdmin && hasNewcomer && r.Newcomer != RoleAdmin
}

// Clone answers a copy that shares nothing with r.
func (r *Roster) Clone() *Roster {
	c := *r
	c.Roles = nil
	for _, x := range r.Roles {
		c.Roles = append(c.Roles, x.clone())
	}
	c.Assigned, c.AdminGrants = cloneMap(r.Assigned), cloneMap(r.AdminGrants)
	c.Banned, c.Muted, c.AlsoBanned = cloneMap(r.Banned), cloneMap(r.Muted), cloneMap(r.AlsoBanned)
	return &c
}

func cloneMap[V any](m map[string]V) map[string]V {
	out := make(map[string]V, len(m))
	for k, v := range m {
		out[k] = v
	}
	return out
}

// NewerThan answers whether this roster replaces held: its epoch and then its version are greater, and it is not form 1
// where a signed roster of form 2 is held. Both are taken to be believed already.
func (r *Roster) NewerThan(held *Roster) bool {
	if held.Room != "" && held.Sig != "" && r.Room == "" {
		return false
	}
	return r.Epoch > held.Epoch || (r.Epoch == held.Epoch && r.Version > held.Version)
}

// Replaces answers whether a reader who holds held takes this roster in its place (both believed): where it is newer
// ([Roster.NewerThan]) and, within one epoch of form 2, where held lets its signer change the roster. An admin's grant
// from the owner doesn't end, so without this one the owner removed could put themselves back.
//
// The owner signs one roster an epoch, its first ([Roster.NextBy]), and only the owner says who may change it: so in an
// epoch an admin's that lets someone new change it, or lifts the owner's ban on an admin, isn't taken, and the owner's
// own takes the place, whatever its version, of an admin's it couldn't have led to.
func (r *Roster) Replaces(held *Roster) bool {
	if r.By == "" || held.By == "" || r.Room == "" || held.Room == "" || r.Epoch != held.Epoch {
		return r.NewerThan(held)
	}
	if r.Version > held.Version {
		return r.IsOwner(r.By) || (held.CanManage(r.By) && r.managersWithin(held))
	}
	return r.IsOwner(r.By) && !r.IsOwner(held.By) && !(r.CanManage(held.By) && held.managersWithin(r))
}

// managersWithin answers whether everyone who may change this roster may change other.
func (r *Roster) managersWithin(other *Roster) bool {
	for id := range r.Assigned {
		if r.CanManage(id) && !other.CanManage(id) {
			return false
		}
	}
	return true
}

// Next answers the next version, unsigned: change what you like, then [Roster.SignedBy]. It stays at [VersionMost]
// there: [Roster.NextBy] says whether going on is allowed. Not for an owner to sign in form 2: an owner's roster starts
// an epoch ([Roster.NextBy]), and of two the owner signed in one epoch either may be put back for the other.
func (r *Roster) Next() *Roster {
	n := r.Clone()
	n.Version = min(n.Version+1, VersionMost)
	n.By, n.ByKey, n.Sig = "", "", ""
	return n
}

// NextBy answers the next roster as signer (an id) may make it. In form 2 the owner always starts a new epoch, so the
// owner's roster replaces whatever an admin signed before it, at any version; an admin can't go past the ceiling.
func (r *Roster) NextBy(signer string) (*Roster, error) {
	if r.Room != "" && r.IsOwner(signer) {
		if r.Epoch >= VersionMost {
			return nil, ErrNotAllowed("the roster's epoch is at its ceiling")
		}
		n := r.Next()
		n.Epoch, n.EpochSig = r.Epoch+1, ""
		if r.Version >= VersionMost {
			n.Version = 1
		}
		return n, nil
	}
	if r.Version >= VersionMost {
		return nil, ErrNotAllowed("the roster's version is at its ceiling: only the owner can go on")
	}
	return r.Next(), nil
}

// SignedBy answers this roster signed by keys; in form 2, signed by the owner, its epoch signed too.
func (r *Roster) SignedBy(keys *Keys) *Roster {
	s := r.Clone()
	s.By, s.ByKey, s.Sig = keys.ID(), keys.PublicHex(), ""
	if s.Room != "" && s.ByKey == s.Owner {
		s.EpochSig = ""
		if s.Epoch > 0 {
			s.EpochSig = hex.EncodeToString(keys.Sign(EpochMessage(s.Owner, s.Room, s.Epoch)))
		}
	}
	s.Sig = hex.EncodeToString(keys.Sign(s.SignedBytes()))
	return s
}

// DropAdmin takes the admin's role from id, where they have it, and the owner's grant with it.
func (r *Roster) DropAdmin(id string) {
	if r.Assigned[id] == RoleAdmin {
		delete(r.Assigned, id)
	}
	delete(r.AdminGrants, id)
}

// GrantAdmin names id an admin: only the owner can.
func (r *Roster) GrantAdmin(owner *Keys, id string) {
	if r.AdminGrants == nil {
		r.AdminGrants = map[string]string{}
	}
	if r.Assigned == nil {
		r.Assigned = map[string]string{}
	}
	r.AdminGrants[id] = hex.EncodeToString(owner.Sign(r.grantBytes(id)))
	r.Assigned[id] = RoleAdmin
}
