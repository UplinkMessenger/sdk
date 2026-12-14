package uplink

// Moderation (PROTOCOL.md): the shared vectors, and the chat's own sending, on the relay in memory of threads_test.go
// and the relay in this process of members_test.go (js/test/moderation.test.ts).

import (
	"context"
	"encoding/hex"
	"errors"
	"os"
	"slices"
	"strings"
	"testing"
	"time"
)

func moderationVectors(t *testing.T) Obj {
	t.Helper()
	b, err := os.ReadFile("../vectors/moderation.json")
	if err != nil {
		t.Fatal(err)
	}
	v, err := ParseJSON(b)
	if err != nil {
		t.Fatal(err)
	}
	return v.(Obj)
}

func strList(v any) []string {
	out := []string{}
	for _, x := range asList(v) {
		out = append(out, x.(string))
	}
	return out
}

func TestVectorModerationHidesTimeoutsBansAndReportKeys(t *testing.T) {
	vs := moderationVectors(t)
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
		for _, id := range strList(check.Get("shown")) {
			if _, ok := c.Message(id); !ok {
				t.Errorf("%s not shown: %s", id, about)
			}
		}
		for _, id := range strList(check.Get("hidden")) {
			if _, ok := c.Message(id); ok {
				t.Errorf("%s shown: %s", id, about)
			}
		}
		if check.Has("held") {
			var got []string
			for _, h := range c.Held() {
				got = append(got, h.Message.ID)
			}
			want := strList(check.Get("held"))
			slices.Sort(got)
			slices.Sort(want)
			if !slices.Equal(got, want) {
				t.Errorf("held: %s: %v, not %v", about, got, want)
			}
		}
		if check.Has("banned") {
			if got, want := c.Banned(), strList(check.Get("banned")); !slices.Equal(got, want) {
				t.Errorf("banned: %s: %v, not %v", about, got, want)
			}
		}
		if check.Has("reportKeys") {
			if got, want := c.ReportKeys(), strList(check.Get("reportKeys")); !slices.Equal(got, want) {
				t.Errorf("report keys: %s: %v, not %v", about, got, want)
			}
		}
		if r, ok := check.Get("reactions").(Obj); ok {
			for _, f := range r {
				if n, _ := r.Int(f.Key); int64(len(c.Reactions(f.Key))) != n {
					t.Errorf("reactions on %s: %s", f.Key, about)
				}
			}
		}
	}
}

func TestVectorModerationWhoMayDoWhatToWhom(t *testing.T) {
	vs := moderationVectors(t)
	space, err := SpaceFromLink(strOf(vs, "link"))
	if err != nil {
		t.Fatal(err)
	}
	r := RosterFromJSON(vs.Get("mayRoster"))
	if r == nil || !r.TrustedIn(space.Owner, space.ChatRoom()) {
		t.Fatal("the roster isn't believed")
	}
	keys := vs.Get("keys").(Obj)
	id := func(n string) string { return strOf(keys.Get(n).(Obj), "id") }
	rows := vs.Get("may").([]any)
	if len(rows) != 36 {
		t.Fatalf("%d rows", len(rows))
	}
	for _, x := range rows {
		row := x.(Obj)
		a, tg := id(strOf(row, "actor")), id(strOf(row, "target"))
		at := strOf(row, "actor") + " → " + strOf(row, "target")
		for _, w := range []struct {
			what string
			got  bool
		}{
			{"delete", MayDeleteBy(r, a, tg)}, {"hide", MayHideBy(r, a, tg)}, {"timeout", MayTimeoutBy(r, a, tg)},
			{"ban", MayBanBy(r, a, tg)}, {"remove", MayRemoveBy(r, a, tg)},
		} {
			if w.got != (row.Get(w.what) == true) {
				t.Errorf("%s: %s", w.what, at)
			}
		}
		for _, f := range row.Get("setRole").(Obj) {
			if MaySetRoleBy(r, a, tg, f.Key) != (f.Value == true) {
				t.Errorf("%s: %s", f.Key, at)
			}
		}
	}
}

func TestVectorModerationEvidenceAndReports(t *testing.T) {
	vs := moderationVectors(t)
	for _, x := range vs.Get("evidence").([]any) {
		e := x.(Obj)
		got, ok := VerifyEvidence(strOf(e, "text"), strOf(e, "room"))
		want, reads := e.Get("reads").(Obj)
		if ok != reads || (ok && got != (Evidence{strOf(want, "from"), strOf(want, "id"), strOf(want, "text")})) {
			t.Errorf("%s: %+v", strOf(e, "about"), got)
		}
	}
	keys := vs.Get("keys").(Obj)
	key := func(n string) *Keys {
		k, err := KeysFromHex(strOf(keys.Get(n).(Obj), "scalar"))
		if err != nil {
			t.Fatal(err)
		}
		return k
	}
	owner, admin, member := key("owner"), key("admin"), key("member")
	reports := vs.Get("reports").(Obj)
	sealed, _ := hex.DecodeString(strOf(reports, "sealed"))
	r, ok := OpenReport(owner, member.ID(), sealed)
	o := reports.Get("opened").(Obj)
	tg := o.Get("target").(Obj)
	at, _ := o.Count("at")
	want := Report{From: strOf(o, "from"), FromKey: strOf(o, "fromKey"), Room: strOf(o, "room"),
		Target: ReportTarget{Message: strOf(tg, "message")}, Reason: ReportReason(strOf(o, "reason")),
		Note: strOf(o, "note"), Evidence: strOf(o, "evidence"), At: at}
	if !ok || r != want || o.Get("channel") != nil {
		t.Errorf("opened: %+v", r)
	}
	if _, ok := OpenReport(admin, member.ID(), sealed); ok {
		t.Error("for its key alone")
	}
	if _, ok := OpenReport(owner, admin.ID(), sealed); ok {
		t.Error("from whoever sealed it")
	}
	for _, x := range reports.Get("reads").([]any) {
		c := x.(Obj)
		read, ok := ReportOf(c.Get("json"), member.ID(), member.PublicHex())
		if ok != (c.Get("reads") == true) || (ok && string(read.Reason) != strOf(c, "reason")) {
			t.Errorf("%s", strOf(c, "about"))
		}
	}
}

// --- on a relay in memory ------------------------------------------------------------------------------------------

type modSpace struct {
	relay
	space         Space
	o, a, m, w, r *SpaceChat
}

// moderated opens a space: its owner, an admin, a moderator, a member and a reader.
func moderated(t *testing.T) *modSpace {
	t.Helper()
	g := &modSpace{}
	owner := generated(t)
	g.space = CreateSpace("Moderated", owner)
	g.o = g.open(t, owner, g.space, "Owner")
	g.a = g.open(t, generated(t), g.space, "Admin")
	g.m = g.open(t, generated(t), g.space, "Moderator")
	g.w = g.open(t, generated(t), g.space, "Member")
	g.r = g.open(t, generated(t), g.space, "Reader")
	g.settle()
	if err := g.o.GrantAdmin(g.a.me); err != nil {
		t.Fatal(err)
	}
	if err := g.o.SetRole(g.m.me, RoleModerator); err != nil {
		t.Fatal(err)
	}
	g.settle()
	return g
}

func (g *modSpace) send(t *testing.T, c *SpaceChat, text string, o SendOptions) Message {
	t.Helper()
	m, err := c.SendWith(text, o)
	if err != nil {
		t.Fatal(err)
	}
	g.settle()
	return m
}

// says says whether err says what.
func says(err error, what string) bool { return err != nil && strings.Contains(err.Error(), what) }

func roleIDs(rs []Role) []string {
	out := []string{}
	for _, r := range rs {
		out = append(out, r.ID)
	}
	return out
}

func TestModerationEveryMutatorIsRefusedExactlyWhereItsMaySaysNo(t *testing.T) {
	g := moderated(t)
	o, a, m, w := g.o, g.a, g.m, g.w
	post := g.send(t, w, "a post", SendOptions{})
	mine := g.send(t, m, "the moderator's", SendOptions{})
	// A new space's moderators may ban.
	if !m.Roster().RoleOf(m.me).Perms[PermBan] || m.RoleOf(m.me).ID != RoleModerator {
		t.Fatal("a moderator may ban")
	}
	if got := []bool{m.MayDelete(post.ID), m.MayHide(post.ID), m.MayDelete(mine.ID), m.MayHide(mine.ID)}; !slices.Equal(got, []bool{true, true, true, false}) {
		t.Errorf("the moderator's may: %v", got)
	}
	if got := []bool{w.MayDelete(mine.ID), w.MayHide(post.ID), w.MayDelete(post.ID)}; !slices.Equal(got, []bool{false, false, true}) {
		t.Errorf("the member's may: %v", got)
	}
	if !m.MayTimeout(w.me) || !m.MayBan(w.me) || !m.MayRemove(w.me) {
		t.Error("a moderator acts on a member")
	}
	if m.MayTimeout(a.me) || m.MayBan(a.me) || m.MayRemove(a.me) || w.MayTimeout(m.me) || w.MayBan(m.me) || w.MayRemove(m.me) {
		t.Error("nobody acts on one above them")
	}
	if m.MaySetRole(w.me, RoleModerator) {
		t.Error("a moderator gives a role")
	}
	if got := roleIDs(a.AssignableRoles(w.me)); !slices.Equal(got, []string{RoleModerator, RoleMember}) {
		t.Errorf("an admin gives %v", got)
	}
	if got := roleIDs(o.AssignableRoles(w.me)); !slices.Equal(got, []string{RoleAdmin, RoleModerator, RoleMember}) {
		t.Errorf("the owner gives %v", got)
	}
	if got := a.AssignableRoles(o.me); len(got) != 0 {
		t.Errorf("the owner's role: %v", got)
	}
	if err := w.Delete(mine.ID); !says(err, "not allowed: you can't delete that message") {
		t.Error(err)
	}
	if err := w.Hide(post.ID); !says(err, "not allowed: you can't hide that message") {
		t.Error(err)
	}
	if err := w.Timeout(m.me, TimeoutOptions{Until: nowMs() + 60_000}); !says(err, "not allowed: you can't time them out") {
		t.Error(err)
	}
	if err := w.Ban(m.me); !says(err, "not allowed: you can't ban them") {
		t.Error(err)
	}
	if _, err := w.Kick(m.me); !says(err, "not allowed: you can't remove them") {
		t.Error(err)
	}
	if err := m.SetRole(w.me, RoleModerator); !says(err, "not allowed: you can't give them that role") {
		t.Error(err)
	}
	if err := a.SetRole(o.me, RoleMember); !says(err, "not allowed: you can't give them that role") {
		t.Error(err)
	}
	if err := m.Hide("nothing"); !errors.Is(err, ErrNoSuchMessage) || !says(err, "no such message") {
		t.Error(err)
	}
}

func TestModerationAHiddenPostIsHeldItsCommentsWaitItsWriterSeesItMarked(t *testing.T) {
	g := moderated(t)
	m, w, r := g.m, g.w, g.r
	post := g.send(t, w, "a post", SendOptions{})
	c := g.send(t, r, "a comment", SendOptions{Thread: post.ID})
	var told []HiddenEvent
	w.On(func(e ChatEvent) {
		if h, ok := e.(HiddenEvent); ok {
			told = append(told, h)
		}
	})
	if err := m.Hide(post.ID); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if got := r.Messages(); len(got) != 0 {
		t.Errorf("out of sight, its comment with it: %d", len(got))
	}
	if h := r.Held(); len(h) != 1 || h[0].Message.ID != post.ID || h[0].Verdict.Reasons[0].Category != AutomodModerator {
		t.Errorf("held: %+v", h)
	}
	if m.HeldCount() != 1 || !m.MayApprove(post.ID) || r.MayApprove(post.ID) {
		t.Error("held for those who review")
	}
	if len(told) != 1 || !told[0].On || told[0].By != m.me {
		t.Errorf("told %+v", told)
	}
	if own, _ := w.Message(post.ID); own.Hidden == nil || own.Hidden.By != m.me {
		t.Error("its writer still sees it, marked")
	}
	if err := m.Unhide(post.ID); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if got := ids(r.Messages()); len(got) != 2 || !slices.Contains(got, post.ID) || !slices.Contains(got, c.ID) {
		t.Errorf("shown again, its comment with it: %v", got)
	}
	if own, _ := w.Message(post.ID); own.Hidden != nil {
		t.Error("no longer marked")
	}
	// Approving a hidden message shows it again.
	if err := m.Hide(post.ID); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if r.HeldCount() != 1 {
		t.Fatal("hidden again")
	}
	if err := m.Approve(post.ID); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if _, ok := r.Message(post.ID); !ok || r.HeldCount() != 0 {
		t.Error("approved")
	}
	// And rejecting one takes it away.
	if err := m.Hide(post.ID); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if err := m.Reject(post.ID); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if _, ok := r.Message(post.ID); ok || r.HeldCount() != 0 {
		t.Error("rejected")
	}
	if err := m.Reject(post.ID); !says(err, "no such held message") || !errors.Is(err, ErrNoSuchMessage) {
		t.Error(err)
	}
}

func TestModerationATimedOutMemberIsRefusedAndWhatTheyWriteIsDropped(t *testing.T) {
	g := moderated(t)
	m, w, r := g.m, g.w, g.r
	post := g.send(t, w, "before", SendOptions{})
	var told []TimeoutEvent
	r.On(func(e ChatEvent) {
		if x, ok := e.(TimeoutEvent); ok {
			told = append(told, x)
		}
	})
	// A timeout holds from its own time on: one as late as a message covers it.
	time.Sleep(5 * time.Millisecond)
	if err := m.Timeout(w.me, TimeoutOptions{Until: nowMs() + 60_000, Reason: "cool off"}); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if len(told) != 1 || told[0].Member != w.me || told[0].Until <= nowMs() {
		t.Errorf("told %+v", told)
	}
	if to, ok := w.TimedOut(w.me, ""); !ok || to.By != m.me || to.Reason != "cool off" {
		t.Errorf("timed out: %+v", to)
	}
	if _, err := w.Send("during"); !says(err, "not allowed: you are timed out until 20") || !strings.HasSuffix(err.Error(), "Z") {
		t.Error(err)
	}
	if err := w.React(post.ID, "👍"); !says(err, "you are timed out") {
		t.Error(err)
	}
	if err := w.Edit(post.ID, "changed"); !says(err, "you are timed out") {
		t.Error(err)
	}
	if err := m.EndTimeout(w.me, ""); err != nil {
		t.Fatal(err)
	}
	g.settle()
	// Stamped later than the timeout, which may be this millisecond.
	time.Sleep(5 * time.Millisecond)
	if _, ok := w.TimedOut(w.me, ""); ok {
		t.Error("ended")
	}
	g.send(t, w, "after", SendOptions{})
	var texts []string
	for _, x := range r.Messages() {
		texts = append(texts, x.Text)
	}
	if !slices.Equal(texts, []string{"before", "after"}) {
		t.Errorf("texts %v", texts)
	}
	if err := m.Timeout(w.me, TimeoutOptions{Until: TimeoutForever}); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if _, err := w.Send("again"); !says(err, "until it is lifted") {
		t.Error(err)
	}
	if err := m.Timeout(w.me, TimeoutOptions{Until: nowMs() - 1}); !says(err, "not a timeout: it ends after it starts") {
		t.Error(err)
	}
	if err := m.Timeout(w.me, TimeoutOptions{Until: nowMs() + 1000, Channel: "nope"}); !errors.Is(err, ErrNoSuchChannel) {
		t.Error(err)
	}
	// What a timed-out member writes isn't taken, even sent around the refusal.
	sealed, _ := Seal(g.space.Key(), []byte(SignPacket(w.hub.Keys(), g.space.ChatRoom(), "msg", Obj{{"id", "sneaky"}, {"x", "hi"}, {"at", nowMs()}, {"n", "M"}})))
	r.heard(w.me, sealed)
	if _, ok := r.Message("sneaky"); ok {
		t.Error("taken while timed out")
	}
}

func TestModerationATimeoutInAGroupHoldsEverywhereOrInOneChannel(t *testing.T) {
	ctx := context.Background()
	rl := newTestRelay(t)
	ownerKeys, _ := GenerateKeys()
	group := CreateSpace("Group", ownerKeys)
	owner := newTester(t, rl, ownerKeys)
	owner.open(t, group, nil)
	o := owner.chat
	must[[]Channel](t)(o.SetChannels([]Channel{NewChannel("general", "General"), NewChannel("side", "Side")}))
	member := newTester(t, rl, nil)
	member.open(t, must[Space](t)(SpaceFromLink(group.Link())), nil)
	wg := member.chat
	eventuallyIn(t, func() bool { return len(wg.Channels()) == 2 })
	og, oside := must[*SpaceChat](t)(o.OpenChannel(ctx, "general")), must[*SpaceChat](t)(o.OpenChannel(ctx, "side"))
	wgen, wside := must[*SpaceChat](t)(wg.OpenChannel(ctx, "general")), must[*SpaceChat](t)(wg.OpenChannel(ctx, "side"))
	settleGo()
	wk := member.keys.ID()
	if err := og.Timeout(wk, TimeoutOptions{Until: nowMs() + 60_000, Channel: "general"}); err != nil {
		t.Fatal(err)
	}
	eventuallyIn(t, func() bool { _, ok := wgen.TimedOut(wk, ""); return ok })
	if _, err := wgen.Send("in general"); !says(err, "timed out") {
		t.Fatal(err)
	}
	must[Message](t)(wside.Send("in side"))
	settleGo()
	must[Message](t)(wg.Send("in the group room"))
	eventuallyIn(t, func() bool { return len(oside.Messages()) == 1 && len(o.Messages()) == 1 })
	if to, ok := og.TimedOut(wk, ""); !ok || to.By != ownerKeys.ID() {
		t.Error("a channel's own by default")
	}
	if _, ok := oside.TimedOut(wk, ""); ok {
		t.Error("not in side")
	}
	if err := o.Timeout(wk, TimeoutOptions{Until: nowMs() + 60_000}); err != nil {
		t.Fatal(err)
	}
	eventuallyIn(t, func() bool { _, ok := wside.TimedOut(wk, ""); return ok })
	if _, err := wside.Send("again"); !says(err, "timed out") {
		t.Error(err)
	}
	if _, err := wg.Send("again"); !says(err, "timed out") {
		t.Error(err)
	}
	var texts []string
	for _, x := range og.MessagesBy(wk, MessagesByOptions{AcrossChannels: true}) {
		texts = append(texts, x.Text)
	}
	if !slices.Equal(texts, []string{"in the group room", "in side"}) {
		t.Errorf("newest first, across channels: %v", texts)
	}
	if n := len(oside.MessagesBy(wk, MessagesByOptions{})); n != 1 {
		t.Errorf("in side: %d", n)
	}
}

func TestModerationAModeratorsBanIsAPacketAnAdminsIsInTheRosterAndKickLetsThemBack(t *testing.T) {
	g := moderated(t)
	a, m, w, r := g.a, g.m, g.w, g.r
	var removed []RemovedEvent
	w.On(func(e ChatEvent) {
		if x, ok := e.(RemovedEvent); ok {
			removed = append(removed, x)
		}
	})
	var banned []BannedEvent
	r.On(func(e ChatEvent) {
		if x, ok := e.(BannedEvent); ok {
			banned = append(banned, x)
		}
	})
	res, err := m.BanMember(w.me, "spam")
	if err != nil || res.RemovedFromList != nil {
		t.Fatal(res, err)
	}
	g.settle()
	if got := r.Banned(); !slices.Equal(got, []string{w.me}) {
		t.Errorf("banned %v", got)
	}
	if len(r.Roster().Banned) != 0 {
		t.Error("not in the roster: a moderator signs none")
	}
	if len(removed) != 1 || !removed[0].Banned {
		t.Errorf("removed %+v", removed)
	}
	if len(banned) != 1 || banned[0] != (BannedEvent{w.me, true}) {
		t.Errorf("told %+v", banned)
	}
	// Lifted by another who may ban.
	if err := a.Unban(w.me); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if got := r.Banned(); len(got) != 0 {
		t.Errorf("banned %v", got)
	}
	if res, err := a.BanMember(w.me, ""); err != nil || res.RemovedFromList != nil {
		t.Fatal(res, err)
	}
	g.settle()
	if !r.Roster().Banned[w.me] {
		t.Error("an admin writes it in the roster")
	}
	if err := m.Unban(w.me); !says(err, "not allowed: you can't lift that ban") {
		t.Error(err)
	}
	if err := a.Unban(w.me); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if res, err := m.Kick(w.me); err != nil || res.RemovedFromList {
		t.Error(res, err)
	}
}

func TestModerationInAMembersOnlySpaceTheBackendTakesTheBannedOffTheList(t *testing.T) {
	rl := newTestRelay(t)
	ownerKeys, _ := GenerateKeys()
	space := CreateMembersOnlySpace("Members", ownerKeys)
	backend := newTester(t, rl, ownerKeys)
	backend.open(t, space, nil)
	stop := backend.chat.KeepBannedOffList()
	defer stop()
	host, bad := newTester(t, rl, nil), newTester(t, rl, nil)
	must[*MemberList](t)(backend.chat.AddMembers([]string{host.keys.PublicHex(), bad.keys.PublicHex()}))
	host.openInvite(t)
	settleGo()
	if err := backend.chat.GrantAdmin(host.keys.ID()); err != nil {
		t.Fatal(err)
	}
	h := host.chat
	eventuallyIn(t, func() bool { return h.Roster().CanManage(host.keys.ID()) })
	if h.MayRemove(bad.keys.ID()) {
		t.Error("not one of the list's admins")
	}
	if _, err := h.Kick(bad.keys.ID()); !says(err, "not allowed: only the owner and the list's admins remove members") {
		t.Error(err)
	}
	res, err := h.BanMember(bad.keys.ID(), "")
	if err != nil || res.RemovedFromList == nil || *res.RemovedFromList {
		t.Fatal(res, err)
	}
	eventuallyIn(t, func() bool {
		return !slices.ContainsFunc(backend.chat.Members(), func(m Member) bool { return m.ID == bad.keys.ID() })
	})
}

func TestModerationReportsAreSealedToTheKeysReportsGoTo(t *testing.T) {
	g := moderated(t)
	o, a, m, w, r := g.o, g.a, g.m, g.w, g.r
	post := g.send(t, w, "send me your seed phrase", SendOptions{})
	if got := r.ReportKeys(); !slices.Equal(got, []string{g.space.Owner}) {
		t.Errorf("the owner's by default: %v", got)
	}
	var heard []Report
	o.On(func(e ChatEvent) {
		if x, ok := e.(ReportEvent); ok {
			heard = append(heard, x.Report)
		}
	})
	for _, x := range []struct {
		target ReportTarget
		o      ReportOptions
	}{
		{ReportTarget{Message: post.ID}, ReportOptions{ReportScam, "asks for keys"}},
		{ReportTarget{Message: post.ID}, ReportOptions{Reason: ReportScam}},
		{ReportTarget{Member: w.me}, ReportOptions{Reason: ReportSpam}},
	} {
		if err := r.Report(x.target, x.o); err != nil {
			t.Fatal(err)
		}
	}
	g.settle()
	if len(heard) != 2 {
		t.Fatalf("one for each reporter and target: %d", len(heard))
	}
	rep := heard[0]
	if rep.From != r.me || rep.Reason != ReportScam || rep.Note != "asks for keys" || rep.Target != (ReportTarget{Message: post.ID}) {
		t.Errorf("report %+v", rep)
	}
	if e, ok := VerifyEvidence(rep.Evidence, g.space.ChatRoom()); !ok || e != (Evidence{w.me, post.ID, post.Text}) {
		t.Errorf("evidence %+v", e)
	}
	if len(o.Reports()) != 2 {
		t.Error("reports kept")
	}
	// An admin says they go to the moderator instead; the owner hears no more.
	if err := a.SetReportKeys([]string{m.hub.Keys().PublicHex()}); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if err := m.SetReportKeys(nil); !says(err, "not allowed: only the owner and admins say where reports go") {
		t.Error(err)
	}
	if err := a.SetReportKeys([]string{g.space.Owner, g.space.Owner}); !says(err, "not a list of report keys") {
		t.Error(err)
	}
	var toMod []Report
	m.On(func(e ChatEvent) {
		if x, ok := e.(ReportEvent); ok {
			toMod = append(toMod, x.Report)
		}
	})
	if err := w.Report(ReportTarget{Member: r.me}, ReportOptions{Reason: ReportAbuse}); err != nil {
		t.Fatal(err)
	}
	g.settle()
	if len(toMod) != 1 || len(heard) != 2 {
		t.Errorf("to the moderator: %d, the owner: %d", len(toMod), len(heard))
	}
	if err := w.Report(ReportTarget{Message: "nothing"}, ReportOptions{Reason: ReportSpam}); !says(err, "no such message") {
		t.Error(err)
	}
	if err := w.Report(ReportTarget{Member: r.me}, ReportOptions{Reason: "rude"}); !says(err, "not a reason: one of spam, abuse, scam, impersonation, other") {
		t.Error(err)
	}
	for i := 0; i < 9; i++ {
		if err := w.Report(ReportTarget{Member: strings.Repeat(string(rune('0'+i)), 32)}, ReportOptions{Reason: ReportSpam}); err != nil {
			t.Fatal(err)
		}
	}
	if err := w.Report(ReportTarget{Member: r.me}, ReportOptions{Reason: ReportSpam}); !says(err, "too many reports") {
		t.Error(err)
	}
	if err := m.Report(ReportTarget{Member: r.me}, ReportOptions{Reason: ReportSpam}); !says(err, "no one takes reports here") {
		t.Error(err)
	}
}
