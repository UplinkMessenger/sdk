package uplink

// A group's chat and its channels' (groups.go): the list of channels and the profile, said and heard; channels opened
// from their group, sharing its roster and, in a members-only group, its list and keys. As js/src/chat.ts.
//
// Locks: a channel's chat never takes its group's c.mu while holding its own, nor the other way round. What a group hands
// its channels (a roster, its list, keys) is handed once its own c.mu is let go.

import (
	"context"
	"errors"
	"fmt"
	"slices"
)

// markKinds are what "marks" hands on: pin lists, comment switches, a group's channels and its profile, hide switches,
// timeouts, bans and where reports go.
var markKinds = map[string]bool{"pins": true, "cmts": true, "group": true, "gprof": true, "hide": true, "tmo": true,
	"ban": true, "rkeys": true}

// mayPost says whether id may post here: one who may chat, and in a channel for posts, one who hosts the group. Holds
// c.mu.
func (c *SpaceChat) mayPost(id string) bool {
	return c.roster.Can(id, PermChat) && (c.channel == nil || c.channel.Kind == "chat" || IsLeader(c.roster, id))
}

// takeGroupList keeps l where it is newer than the list held. Holds c.mu.
func (c *SpaceChat) takeGroupList(l *groupList) bool {
	var held *signedVersion
	if c.groupList != nil {
		held = &c.groupList.signedVersion
	}
	if !l.newerThan(held) {
		return false
	}
	c.groupList = l
	return true
}

// takeProfile keeps p where it is newer than the profile held. Holds c.mu.
func (c *SpaceChat) takeProfile(p *HeldProfile) bool {
	if !p.version().newerThan(c.profile.version()) {
		return false
	}
	c.profile = p
	return true
}

// channelChats answers a group's channels open from it.
func (c *SpaceChat) channelChats() []*SpaceChat {
	c.chansMu.Lock()
	defer c.chansMu.Unlock()
	return slices.Clone(c.chans)
}

// forget lets go of channel ch, closed.
func (c *SpaceChat) forget(ch *SpaceChat) {
	c.chansMu.Lock()
	c.chans = slices.DeleteFunc(c.chans, func(x *SpaceChat) bool { return x == ch })
	c.chansMu.Unlock()
}

// shareRoster hands a group's roster to its channels open from it.
func (c *SpaceChat) shareRoster() {
	chans := c.channelChats()
	if len(chans) == 0 {
		return
	}
	c.mu.Lock()
	r := c.roster
	c.mu.Unlock()
	for _, ch := range chans {
		ch.emit(ch.takeRoster(r))
	}
}

// shareChannels hands each channel open from a group its entry in the group's list: where its comments were turned off
// or on, what is under every post in it is looked at again.
func (c *SpaceChat) shareChannels(channels []Channel) {
	for _, ch := range c.channelChats() {
		i := slices.IndexFunc(channels, func(x Channel) bool { return x.ID == ch.space.ChannelOf.ID })
		ch.mu.Lock()
		was := ch.channel != nil && ch.channel.NoComments
		ch.channel = nil
		if i >= 0 {
			e := channels[i]
			ch.channel = &e
		}
		var out []ChatEvent
		if now := ch.channel != nil && ch.channel.NoComments; now != was {
			for _, post := range slices.Clone(ch.messages) {
				if post.Thread == "" {
					out = append(out, ch.lookAgainUnder(post.ID, ch.openAtIn(post, ^uint64(0), was))...)
				}
			}
		}
		ch.mu.Unlock()
		ch.emit(out)
	}
}

// keysTaken reads, in a members-only group's channels open from it, what waited there for keys the group now holds.
func (c *SpaceChat) keysTaken() {
	for _, ch := range c.channelChats() {
		if ch.mo == nil {
			continue
		}
		ch.mo.mu.Lock()
		lot := ch.mo.stalled
		ch.mo.stalled = nil
		ch.mo.mu.Unlock()
		ch.followPushKey()
		for _, p := range lot {
			ch.heard(p.from, p.payload)
		}
	}
}

// Channels answers a group's channels, by place and then id: as its owner listed them. Empty in a space that lists
// none, and in a channel.
func (c *SpaceChat) Channels() []Channel {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.groupList == nil || c.group != nil {
		return nil
	}
	return slices.Clone(c.groupList.channels)
}

// Group answers, in a channel, its group's chat; nil in any other.
func (c *SpaceChat) Group() *SpaceChat { return c.group }

// Channel answers, in a channel, the channel as its group's list says it now; false where the list no longer names it,
// and in any other chat.
func (c *SpaceChat) Channel() (Channel, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.channel == nil {
		return Channel{}, false
	}
	return *c.channel, true
}

// SetChannels sets the group's whole list of channels, signed: only its owner can. A channel's room is made from its
// id, so an id names the same channel for good; its name, kind, place and the rest can change.
func (c *SpaceChat) SetChannels(channels []Channel) ([]Channel, error) {
	if c.group != nil {
		return nil, errors.New("uplink: a channel has no channels: set them on its group")
	}
	if err := checkChannels(channels); err != nil {
		return nil, err
	}
	ch := []any{}
	for _, x := range channels {
		ch = append(ch, channelJSON(x))
	}
	c.mu.Lock()
	if !c.roster.IsOwner(c.me) {
		c.mu.Unlock()
		return nil, ErrNotAllowed("only the owner sets a group's channels")
	}
	v, at := uint64(1), nowMs()
	if h := c.groupList; h != nil {
		v, at = h.v+1, max(at, h.at+1)
	}
	c.mu.Unlock()
	packet, err := c.saySigned("group", Obj{{"v", v}, {"ch", ch}, {"at", at}}, true)
	if err != nil {
		return nil, err
	}
	read, _ := ParseJSON(JSON(Obj{{"ch", ch}}))
	list, _ := channelsOf(read.(Obj).Get("ch"))
	c.mu.Lock()
	took := c.takeGroupList(&groupList{signedVersion{v, at, packet}, list})
	c.mu.Unlock()
	if took {
		c.events.emit(ChannelsEvent{slices.Clone(list)})
		c.shareChannels(list)
	}
	return c.Channels(), nil
}

// OpenChannel opens channel id of this group, as this install (and under its name): it shares the group's roster and,
// in a members-only group, its member list and keys. Closed with the group, or on its own.
func (c *SpaceChat) OpenChannel(ctx context.Context, id string) (*SpaceChat, error) {
	if c.group != nil {
		return nil, errors.New("uplink: a channel has no channels: open them from its group")
	}
	c.mu.Lock()
	var entry *Channel
	if c.groupList != nil {
		if i := slices.IndexFunc(c.groupList.channels, func(x Channel) bool { return x.ID == id }); i >= 0 {
			e := c.groupList.channels[i]
			entry = &e
		}
	}
	name, roster := c.name, c.roster
	c.mu.Unlock()
	if entry == nil {
		return nil, fmt.Errorf("uplink: no such channel: %s", id)
	}
	space, err := ChannelSpace(c.space, id, entry.Name)
	if err != nil {
		return nil, err
	}
	return openSpaceChat(ctx, c.hub, space, name, chatOptions{roster: roster}, c, entry)
}

// Profile answers a group's profile: what is shown of it to anyone. False where its owner has set none.
func (c *SpaceChat) Profile() (GroupProfile, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.profile == nil {
		return GroupProfile{}, false
	}
	return c.profile.Profile, true
}

// ProfilePacket answers the signed packet of the group's profile, to hand to anyone who isn't a member (a directory, a
// page to join from): [OpenGroupProfile] checks it with the group's chat room and its owner's key. "" where none.
func (c *SpaceChat) ProfilePacket() string {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.profile == nil {
		return ""
	}
	return c.profile.Packet
}

// SetProfile sets the group's profile, signed, in place of the last: only its owner can. Fields left empty are none.
func (c *SpaceChat) SetProfile(p GroupProfile) (GroupProfile, error) {
	if c.group != nil {
		return GroupProfile{}, errors.New("uplink: a channel's profile is its group's")
	}
	fields, err := profileJSON(p)
	if err != nil {
		return GroupProfile{}, err
	}
	c.mu.Lock()
	if !c.roster.IsOwner(c.me) {
		c.mu.Unlock()
		return GroupProfile{}, ErrNotAllowed("only the owner sets a group's profile")
	}
	v, at := uint64(1), nowMs()
	if h := c.profile; h != nil {
		v, at = h.V+1, max(at, h.At+1)
	}
	c.mu.Unlock()
	all := append(append(Obj{{"v", v}}, fields...), Field{"at", at})
	packet, err := c.saySigned("gprof", all, true)
	if err != nil {
		return GroupProfile{}, err
	}
	read, _ := ParseJSON(JSON(all))
	held := &HeldProfile{V: v, At: at, Profile: profileOf(read.(Obj)), Packet: packet}
	c.mu.Lock()
	took := c.takeProfile(held)
	c.mu.Unlock()
	if took {
		c.events.emit(ProfileEvent{held.Profile})
	}
	return held.Profile, nil
}
