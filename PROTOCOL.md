# What every library holds to

The rules a space's chat is read by, written for the audit of 2026-12-11 and held in every library (Rust, TypeScript,
Go, Dart) by `vectors/core.json` and `vectors/refuse.json` (threads and reactions by `vectors/threads.json`). Where the Uplink app reads the same packets it has to
follow them too; until it does, what it writes is read as below under "unsigned".

## Plain text

- **Trimmed** means Unicode `White_Space` taken off both ends: what Rust's `str::trim` and Go's `strings.TrimSpace`
  do. U+0085 is white space; U+FEFF is not.
- **Format characters** are this list, the same in every library whatever its Unicode version:
  U+00AD, U+0600–U+0605, U+061C, U+06DD, U+070F, U+0890–U+0891, U+08E2, U+180E, U+200B–U+200F, U+202A–U+202E,
  U+2060–U+2064, U+2066–U+206F, U+FEFF, U+FFF9–U+FFFB, U+110BD, U+110CD, U+13430–U+1343F, U+1BCA0–U+1BCA3,
  U+1D173–U+1D17A, U+E0001, U+E0020–U+E007F.
- A message's words are trimmed and cut at 4,000 characters (Unicode scalar values); an edit's words the same.
- A name (`n` in a message or a hello, and a hello's `u`) is trimmed and cut at 64 characters.

## Numbers

A number is read only where it is written as a JSON integer (digits, an optional leading `-`, no `.`, `e` or `E`) and
lies in its range. Anything else is not that number: the packet or roster that needs it is not read.

| Field | Range |
|---|---|
| a roster's `v` and `e` | 0 … 2,147,483,647 |
| a role's `r` | −2,147,483,648 … 2,147,483,647 |
| a message's `at`, an edit's `ed`, an approval's `e`, `sync?`'s `amv` and `ame` | 0 … 9,007,199,254,740,991 (2^53 − 1) |
| the automod rules' `v` and `e` | 1 … 9,007,199,254,740,991 |

A message or edit dated more than 5 minutes after the reader's clock is dropped.

`-0` is not an integer.

A key or a point is 33 bytes, the first `02` or `03`; SEC 1's other spellings (`04`, `05`) are no key here.

## JSON

A packet is UTF-8 JSON (RFC 8259) and nothing after it; a string with half a surrogate pair (`"\ud800"`) is not JSON
here. A number too large for a double (`1e999`) isn't either. Objects and arrays nest at most 64 deep in a packet, counted in
its text (a value said again under the same key counts though it is gone once read), and at most 48 in a message (its own object counted), so that
no message makes the history it is handed on in unreadable. Anything else is not read, and a library refuses to send it.

## Rosters

Every id a roster names (the keys of `a` and `g`, the entries of `b` and `m`) is 32 lowercase hex digits, every
value in `a` and `g` a string; otherwise it is not a roster. A role's permissions are strings. Its fields that a library
doesn't know are signed with the rest, so they hold only what every library writes again alike: strings, `true`, `false`,
`null`, whole numbers of 2^53 − 1 at most either way, and lists and objects of those, no key a whole number (`"7"`);
otherwise it is not a roster. `o` is empty or 66 lowercase hex digits.

**Form 2** (written by every library in every space but one that has a signed form-1 roster, below) names its space and its epoch. Its JSON has, after `n`:
`"rm"`: the space's chat room (32 hex), `"sv": 2`, `"e"`: the epoch, and where `e > 0`, `"es"`: the owner's
signature (128 hex) over `ghost-hangout epoch v2|<owner hex>|<room>|<e>`.

- Signed: `ghost-hangout roster v2|` then the JSON of the body and `by` and `k`, in the order
  `o, v, roles, a, g, b, m, n, rm, sv, e, es (where e > 0), by, k`.
- An admin's grant in form 2: `ghost-hangout admin v2|<owner hex>|<room>|<id>`.
- Believed in a space where, besides form 1's rules: `rm` is the space's chat room, `sv` is 2, every grant is form 2,
  and where `e > 0` the epoch signature is the owner's.
- Whoever signs: an admin keeps `e` and `es` as held. **The owner's signature always starts a new epoch**: `e` is the
  held `e` plus one, with its `es`, and `v` the held `v` plus one (or 1 where the held `v` is at its ceiling). An admin
  can't go past the ceiling; the owner can.

**Form 1** (the app's, until it writes form 2) is read as before: `ghost-hangout roster|<json>`, grants
`ghost-hangout admin|<owner>|<id>`, no room, epoch 0.

The owner, and an admin who isn't banned, may change the roster.

A roster replaces the one held where it is believed and `(e, v)` is greater, compared epoch first; a form-1 roster
never replaces a signed form-2 one. Within one epoch of form 2, besides:

- one with a greater `v` is taken only where the roster **held** lets its signer change the roster. The owner's grant to
  an admin doesn't end, so without this an admin the owner removed could put themselves back;
- and, where an admin signed it, only where everyone it lets change the roster is let by the one held too: only the owner
  names an admin, and only the owner lifts a ban on somebody still named one;
- the owner's own takes the place of one an admin signed, whatever its `v`, where the admin's couldn't have followed from
  it: it doesn't let that admin change the roster, or the admin's lets somebody it doesn't.

All this rests on the owner signing **one** roster an epoch, its first, as every library does. Of two signed by the owner
in one epoch, anyone may put either back for the other.

A library's ban takes an admin's role and grant away with it, and so does an admin's lifting a ban.

What this doesn't do: whoever holds no roster of the epoch yet and hears a removed admin's first believes it until the
owner's own is heard. The hub keeps only a room's newest packets, so after enough others are said a newcomer may be
handed the forged one alone. So keep the roster held, and hand it back when the chat is opened again (`<uplink-chat>`
does, in the site's storage). In form 1 only `v` is compared, as in the app.

In a space that already has a signed form-1 roster the libraries go on writing form 1,
since the app made it and reads nothing else yet: such a space has no epochs and its admins' grants name no space until
the app writes form 2 and its owner signs one.

## Signed packets

A message (`msg`), an edit (`edit`), a deletion (`del`) and a kick (`kick`) are signed by whoever says them.

- The writer makes `S`, the packet's fields as a compact JSON object without `t` and `sg` and with `"k"`: its public
  key (66 hex), and signs `ghost-hangout signed v1|<chat room>|<t>|` then `S`.
- The packet as said: `{"t":"<t>","sg":"<128 hex>",` then `S` without its first `{`. Its top-level fields are the same
  as an unsigned packet's, so a reader that knows nothing of signing reads it as before.
- A reader that finds `sg` in a packet takes it only where the text begins exactly `{"t":"<t>","sg":"<128 lowercase
  hex>",`, the rest after a `{` is `S`, `S` is an object with no `t` or `sg` and a `k` that is a key, and the signature
  checks out. Its writer is the id of `k`, whatever the hub said; its fields are read from `S`. Anything else with an
  `sg` is dropped.
- A library signs these four kinds; a packet of another kind with an `sg` is held to the same check.
- **Unsigned** packets (no `sg`) are read as before, their writer the one the hub says sent them.
- `sl`, `sh` and `se` in a packet are the app's own signatures, in another form. A library passes over them and writes
  no field by those names.
- A signed packet whose writer is banned is dropped, whoever sent it on.
- A signed message is edited only by a signed edit from its writer. It is deleted by a signed deletion, from its writer
  or from the owner or somebody above its writer who may manage messages.
- **An unsigned deletion** of a signed message counts too, as the app signs none yet: only where the hub says it came
  from the owner, or from somebody above the message's writer who may manage messages. It never counts from the writer,
  nor of a message by whoever runs the chat: the owner, and anyone not banned who may manage messages, may change the
  roster, or has a role of rank 20 (a moderator's) or more. It is one message a packet, as a signed one, and isn't taken
  from a history.
  So in a feed, what a leader signed is out of its reach only where the leader's role is of rank 20 or more, or may
  manage messages.
- A deletion from somebody with no right to it by the roster held is kept and judged again by each roster taken: the hub
  may hand a newcomer a moderator's deletion before the roster that names them one. Of more than 5,000, the sender (as the
  hub names them) with the most kept loses their oldest.
  **What is left:** before a roster comes, 5,000 senders with a deletion each can fill the places before a moderator's one
  deletion arrives (once here it stays), and fewer can push out the oldest of many. The reader then goes on showing what was taken away, until they open the chat again with
  the roster held, while the hub still keeps the deletion.

  **What an unsigned deletion costs:** who sent it is only the hub's word. A dishonest relay can take any other writer's messages away
  from whoever reads through it, as many as it likes, in the owner's name. It could leave them out already; now it can
  also take away what is on the screen. It can't change words, write in anybody's name, or take away what the owner, the
  admins and the moderators signed.
- An edit is taken only where its `ed` is later than the message's last edit, and only of words: a poll (`pl`), a
  sticker (`st`), a plugin's note (`pn`) and a voice message (`vo` 1) aren't edited.
- An edit or a deletion of a message that isn't here is passed over, not kept for it.
- A kick is taken only from whoever signed it: nobody hands one on, so one the hub says came from anyone else is an old
  one said again.
- A message's id says nothing of who it belongs to. An event of an edit or a deletion names the message's writer, and
  whoever keeps a list of their own (over a reconnect, say) changes only a message of that writer's.

## History

An answer to `sync?` (`hist`) lists messages. A signed message goes as `{"f": <writer>, "p": <the signed packet's
text>}`, with the message's own fields (its words as last edited, and `ed`) beside them where the entry stays under 24,000 bytes, for readers that don't
know `p`. A reader:

- takes an entry with `p` (a signed `msg` or `edit`; nothing else) as it would that packet said live. A message that
  was edited goes as its packet and then, in an entry of its own, its latest signed edit's;
- takes an entry without `p` (unsigned) only where the writer it names is the answerer, as the app does: any other is
  only the answerer's word, the owner's and an admin's too. So what the app's people wrote comes to a newcomer from the
  hub, which keeps a room's newest packets, or from whoever wrote it.

An entry over 64,000 bytes is left out (a packet grows when it is written as a string in `p`, and the hub closes whoever
sends more than it takes).

`sync?` carries the asker's roster epoch in `e` beside its version in `v`; a roster is sent back where the answerer's
`(e, v)` is greater. A device answers one asker at most 3 times in 30 seconds.

What this doesn't do: nobody remembers a deletion, so a deleted signed message said again by somebody who kept it is
taken again; and catching up asks for messages newer than the last one held, so an edit to an older message is missed
where the relay no longer keeps it. Comments waiting for a post (below) wait as long as the chat is open, so somebody who
fills the 1,000 places keeps later early comments out until then.

## Threads

A message's `th` is 1 to 64 characters, not its own id; anything else is no thread. `th` names the **post**, at every
depth. A reply under a comment or a reply also has `pa`, what it answers, read as `th` is (anything else is no `pa`;
one beside no `th` is passed over, and one equal to `th` is the same as none). A message's parent is its `pa`, else its
`th`.

- Depth: a post is 0, a comment 1, a reply 2, a reply to that 3, and no deeper (`THREAD_DEPTH_MOST`). A library refuses
  to write deeper, and a reader drops a message whose parent is at 3, whose parent hangs from another post than its
  `th`, or whose `pa` names a post.
- A message in a thread is held only once its parent is shown. Until then it waits under its parent's id (the most
  1,000 waiting, at every depth); its parent being shown lets it in, looked at as if it came then, its writer held to
  the roster then.
- A post needs `chat`; a comment or reply at any depth needs `comment` (which `chat` covers).
- A shown message deleted while replies are shown or held under it stays as a placeholder (no words, no writer), its
  replies under it, and a reply that comes later for it is taken; one with nothing under it goes. At most 5,000
  placeholders are kept.
- A reader that doesn't know `pa` shows a reply as a comment on its post.

## Reactions

`react` is a signed packet, kept: `{"t":"react","sg":…,"id":<message id>,"e":<emoji>,"on":true|false,"at":<ms>,"k":…}`.

- Only a signed one is read, from a writer not banned who may `comment`. `id` is 1 to 64 characters; `at` is a time as
  above, and one more than 5 minutes ahead is dropped; `on` is `true` or `false`.
- `e` is 1 to 16 characters, trimmed, with no white space, control or format character but U+200D and U+E0020–U+E007F
  (the joiners and the tags emoji are made of).
- One for each message, writer and emoji: the one with the greatest `at`, and of two as late the one whose packet's
  text sorts last. `on: false` takes the reaction back, and is kept, so an older one said again doesn't bring it back.
- One person has at most 20 emoji on one message: a writer refuses more, a reader drops them. At most 50,000 are kept,
  the oldest heard going first. A reaction may come before its message, so it is kept for it.
- With a history, after `amoks`, the answerer hands on `reacts`: `{"t":"reacts","r":[<packet text>, …]}`, the latest of
  each reaction on the messages handed on, 100 a packet, each read by its own signature, whoever hands it on.

## Pinned messages

`pins` is a signed packet, kept: `{"t":"pins","sg":…,"ids":[<message id>, …],"at":<ms>,"k":…}`. It is the whole
ordered list: the first is pinned message #1.

- Only a signed one is read. `ids` is a list of 0 to 20 ids, each 1 to 64 characters and each once; `at` is a time as
  above, and one more than 5 minutes ahead is dropped. Anything else is no pin list. An empty list unpins everything.
- A reader keeps, for each signer, their newest: the greatest `at`, and of two as late the one whose packet's text sorts
  last. It keeps 64 signers at most. When there are more, it lets go the signer heard longest ago among those the roster
  held doesn't let pin, and only if there are none of those, the one heard longest ago of all.
- **The pins** are the newest list kept from a signer who may pin by the roster held **now**: the owner, or someone not
  banned who may `manageMessages`. So a list heard before the roster that lets its signer pin counts once that roster
  comes, and a list whose signer the roster no longer lets pin stops counting.
- A pinned id names a message whether or not it is held. A reader shows the ones it holds, in the list's order.
- With a history, after `reacts`, the answerer hands on `marks`: `{"t":"marks","p":[<packet text>, …]}`, 100 a packet.
  It holds the pin list that counts, the comment switches (below) on the messages handed on, and in a group its list of
  channels and its profile (below), and the moderation packets ("Moderation"). Each is read by its own
  signature, whoever hands it on.

## Comments turned off

`cmts` is a signed packet, kept: `{"t":"cmts","sg":…,"id":<post id>,"on":true|false,"at":<ms>,"k":…}`. It turns
comments on a post on or off. A post may also be sent with them off: `"nc": true` in a message with no `th`. A message
in a thread with an `nc` is passed over as if it had none.

- Only a signed one is read. `id` is 1 to 64 characters, `on` is `true` or `false`, and `at` is a time as above (one
  more than 5 minutes ahead is dropped).
- A reader keeps, for each post and signer, the newest switch, as for pin lists. It keeps 20 signers a post, letting go
  the one heard longest ago, and switches on 5,000 posts at most, letting go the post heard longest ago.
- A switch **counts** where its post is held and its signer is the post's writer, or the owner, or someone above the
  writer who may `manageMessages` (as for deleting), by the roster held now. A post with `nc` counts as an off switch by
  its writer at the post's `at`. A channel listed with `nc` turns them off on every post in it (see "Groups and
  channels").
- **Whether a comment is taken:** a comment or reply under the post, at any depth, is shown only where the switch that
  counts with the greatest `at` no later than its own `at` is `on`, or where there is none. Of two switches as late,
  the one whose packet's text sorts last wins, and `nc` sorts before any packet.
- A comment that isn't taken is kept aside (1,000 at most, the oldest going first) and looked at again whenever the
  post's switches or the roster change. A shown comment that a new switch closes is taken out of sight and kept aside,
  deepest and latest first, so nothing is left as a placeholder. Turned on again, it is shown again.
- A writer refuses to send a comment where comments on the post are off.
- **Stamping, so the writer and its readers agree:** a switch's `at` is later than the post's `at` where it has `nc`,
  than every switch held on the post, and than every comment shown under it. A comment's `at` is no earlier than every
  switch held on its post. A switch may be stamped ahead of the clock, so a comment stamped by the clock alone could
  fall before a switch its writer has already seen, and readers would turn it away while its writer showed it.

What this doesn't do: the time a comment carries is its writer's word. A writer whose clock is behind, or who lies about
it, writes a comment that is dated before the switch, and it is shown. Turning comments off stops comments being
written from then on. It doesn't stop someone who sets out to get round it; a moderator deletes what they write.

## Groups and channels

A **group** is a space whose chat room also holds a list of **channels**: rooms of their own that share the group's
roster and, in a members-only group, its member list and keys. A community, a class, a team or a creator's audience
uses one group with a channel per topic instead of a space per topic with a roster each. A space with no list of
channels is as above, byte for byte.

- **The list.** `group` is a signed packet, kept, said in the group's chat room:
  `{"t":"group","sg":…,"v":<n>,"ch":[<channel>, …],"at":<ms>,"k":…}`. Only a signed one whose signer is the group's
  owner is read (an admin can't sign one yet). `v` is 1 … 2^53 − 1 and `at` a time; one more than 5 minutes ahead is
  dropped. `ch` is a list of 50 at most; otherwise it is no list. The list held is the one with the greatest `v`, then
  the greatest `at`, then the packet whose text sorts last. It is handed on in `marks` with a history.
- **A channel** is an object: `id`, 1 to 32 of `a`–`z`, `0`–`9`, `_` and `-`; `n`, its name (a string, trimmed and cut
  to 64; empty is no channel); `k`, what it is for (a string of 1 to 16 characters: `"chat"` or `"posts"`); and
  optionally `e`, an emoji (as a reaction's), `ds`, a line about it (cut to 200), `o`, its place (0 … 2^31 − 1, 0 where
  missing), and `nc: true`. An entry that isn't a channel is passed over, as is one whose `id` an earlier entry has; the
  rest are read. Channels are shown by `o`, then `id`.
- **Its room.** A channel's chat room is `sha256("ghost-channel|" ‖ group room ‖ id)`, its first 16 bytes, where the
  group room is its 16 bytes and `id` its UTF-8. Its seed is `derive(group seed, "channel|<id>")`, and from that, as for
  any space, its chat token (`"hangout token"`), its key (`"voice key"`) and its call's room and token. Anyone with the
  group's seed has every channel's. A channel has no link of its own.
- **Its roster** is the group's: a roster is believed in a channel where it is believed in the group (`rm` is the group's
  chat room). The libraries say every change to it in the group room and hand it to the group's channels open there.
- **Posting.** In a channel whose `k` is `"chat"`, whoever may `chat` posts. In any other (`"posts"`, or a kind a reader
  doesn't know), a post is taken only from one who may `chat` and **hosts** the group: the owner, or one whose role
  outranks the role newcomers get (as push says). Everyone who may `comment` comments, in either. A writer refuses to
  post where it may not.
- **Comments off.** A channel with `nc: true` has comments off on every post in it from the start, as if each post had an
  off switch by the owner before any other (see "Comments turned off": a later switch that counts turns them on).
  Whether a comment is taken is judged by the list held when it comes, and looked at again when the list changes.
- **Members-only groups.** A channel of a members-only group is members-only too, with the group's list: its frames are
  as above, its epoch-`e` key is `derive(the group's epoch-e key, "channel|<id>")`, and nothing is read under epoch 0 in
  it (the list, pages and boxes are said in the group room). A join to it carries
  `"mo": {"base": …, "owner": …, "g": <group room>, "c": <id>}`. One invite and one update of the list cover every
  channel, and a removal shuts the removed out of all of them at once.

## Group profiles

`gprof` is a signed packet, kept, said in the group's chat room: what is shown of a group to anyone, its members or
not. `{"t":"gprof","sg":…,"v":<n>,"at":<ms>, …,"k":…}`, read as `group` is (signed by the owner, `v` and `at` as there,
the newest held, handed on in `marks`). Its other fields, each optional, and passed over where not as here:

| field | |
|---|---|
| `n` | the name, cut to 64 |
| `ds` | what it is, cut to 1,000 |
| `ab` | about who runs it, cut to 1,000 |
| `av`, `bn` | its picture and banner: a link as a card's (`https://`, 1,024 characters at most) |
| `ln` | links: 8 at most of `{"k": <label, 1 to 16 characters>, "u": <a link as a card's>}`; others passed over |
| `tp` | topics: 16 at most, each a string trimmed and cut to 32, not empty, each once |
| `rq` | the keys (66 hex, 8 at most) a request to join goes to |

Since it is a signed packet bound to the group's room, the packet's text alone is the profile: a server may hand it to
someone who isn't a member (a directory, a page to join from), who checks it with the group's room and the owner's key.

## Moderation

What the owner, the admins and the moderators do to keep a space or a group in order, from inside any app: who may do
what, hiding a message for review, timing someone out, a moderator's ban, and reports. Every packet here is a signed
packet, kept, said in the space's room (a group's own room, for the whole group), and handed on in `marks` with a
history, so a newcomer holds them too. Each **counts** by the roster held **now**: one heard before the roster that lets
its signer act counts once that roster comes, and stops counting when a roster takes the right away. A reader that
knows none of these passes over them; nothing a reader read before changes.

Member ids in these packets go in `mb`, never `to`: a packet with a `to` is for that one reader alone.

**Who may** (every library has the same checks, and each action is refused exactly where its check says no):

| action | who |
|---|---|
| delete a message | its writer; the owner; one above its writer who may `manageMessages` |
| hide a message for review, let a held one through | the owner; one above its writer who may `manageMessages` (never one's own) |
| time someone out | the owner; one above them who may `muteOthers` |
| ban | the owner; one above them who may `ban`, not banned by the roster |
| put someone out (`kick`) | one above them who may `removeMembers`; in a members-only space, one who may also sign its member list |
| give a role | the owner, an admin; admin only the owner gives; nobody changes the owner's |
| say where reports go | the owner, an admin |

A roster a library makes for a new space (form 2) gives its Moderator role `ban` too. One that names no roles still
reads as before.

### Hiding for review

`hide`: `{"t":"hide","sg":…,"id":<message id>,"on":true|false,"at":<ms>,"k":…}`. `id` is 1 to 64 characters, `on`
`true` or `false`, `at` a time (one more than 5 minutes ahead is dropped).

- A reader keeps, for each message and signer, the newest (as for pin lists): 20 signers a message, 5,000 messages, the
  one heard longest ago going first. A switch counts where its signer may hide a message of the message's writer, by
  the roster held now. **The message is hidden** where the newest switch that counts (the greatest `at`, then the
  packet's text sorting last) is `on`.
- A hidden message is held, as the automod holds one, for everyone but its writer: taken out of the timeline into the
  held list, with the reason `moderator`, and what is under it in its thread waits for it, as under any held message. Its
  writer still sees it, marked hidden. Shown again (`on: false`), it comes back, and what waited with it.
- Letting a hidden message through says `on: false` first. A deletion takes it away, held or not.
- A switch's `at` is later than every switch held on the message.

### Timeouts

`tmo`: `{"t":"tmo","sg":…,"mb":<member id>,"u":<until, ms>,"at":<ms>,"ch"?:<channel id>,"rs"?:<reason>,"k":…}`.
`mb` is 32 hex; `u` is a time, 0 to lift, `2^53 − 1` until lifted, else later than `at`; `ch` is a channel id; `rs` is
trimmed and cut to 200. Anything else is no timeout.

- A reader keeps the last 64 for each member and scope (`ch`, or none), 10,000 at most. One counts where its signer may
  time the member out, by the roster held now.
- **Who is timed out at a time `t`** in a scope: the latest timeout that counts with `at` no later than `t` (of two as
  late, the one whose text sorts last) holds them where its `u` is later than `t`. So a later one replaces an earlier
  from its own `at` on, and lifting one early (`u` 0) doesn't bring back what was said before the lift.
- In a group, a timeout with no `ch` holds in the group's room and every channel; one with `ch` in that channel alone.
  A timeout is said in the group's room; one heard in a channel is taken as the group's.
- A message, a reaction or an edit from a member timed out at its own time (`at`, or an edit's `ed`) isn't taken. A
  message is kept aside (1,000 at most) and looked at again when the member's timeouts or the roster change; a shown one
  a new timeout covers is taken out of sight and kept aside. A writer refuses to send, react or edit while timed out.
- A timeout's `at` is no earlier than now, and later than every timeout held for the member in its scope.
- What this doesn't do: the time a message carries is its writer's word. A writer who dates a message before the
  timeout gets it shown, in the past; a moderator deletes it. A reader that doesn't know `tmo` shows what a timed-out
  member says. `mute` in the roster stays calls only.

### A moderator's ban

`ban`: `{"t":"ban","sg":…,"mb":<member id>,"on":true|false,"at":<ms>,"rs"?:<reason>,"k":…}`, kept as timeouts are (one
scope a member). One counts where its signer may ban the member by the roster held now, judged by the roster's own
bans, so two `ban` packets never decide each other.

- **Banned by a packet**: where the latest that counts is `on`. A reader treats them as banned as if the roster's `b`
  named them: what they sign is dropped, they may do nothing. The roster's `b` always wins: a packet doesn't lift it.
- Whoever may sign the roster bans in it, as before; whoever may not (a moderator) says a `ban` packet. Either also says
  a `kick`. A ban in the roster is lifted by one who may sign it; a packet's by one who may ban.
- In a members-only space a ban also takes the member off the list where the banner may sign it; a backend that runs
  the list (`MembersAdmin`) takes off everyone banned, by the roster or by a packet that counts, whoever banned them.
- What this doesn't do: a reader that doesn't know `ban` goes on showing what the banned say until someone writes `b`.

### Reports

A report goes to the keys reports go to, sealed to each, so nobody else in the space reads it.

- **Where reports go.** `rkeys`: `{"t":"rkeys","sg":…,"ks":[<key, 66 hex>, …],"at":<ms>,"k":…}`, 0 to 8 keys, each
  once. The list that counts is the newest from one who may say where reports go (the owner, an admin), kept as pin
  lists are. Where none counts, reports go to the owner's key; a space with no owner takes none.
- **A report**: the reporter's key (33 bytes), then, sealed under `derive(conversationKey(reporter, receiver),
  "uplink report")`, `{"t":"report","rm":<room>,"ch"?:<channel id>,"tg":{"m":<message id>}|{"u":<member id>},
  "r":<reason>,"nt"?:<note, cut to 500>,"ev"?:<evidence>,"at":<ms>}`, sent to the receiver's name on the hub, as an
  invite is. `r` is `spam`, `abuse`, `scam`, `impersonation` or `other`; another is read as `other`. A report whose
  sealer isn't who the hub says sent it, or that is anything else, isn't read.
- **Evidence** is a JSON list of a message's signed packet and its latest signed edit, where it has one: the receiver
  checks both signatures for the room, that the edit is its writer's of the same message, and so reads who said what,
  which nobody can put in their mouth.
- A reporter's library sends 10 reports a minute at most in a space. A receiver keeps one for each reporter, room and
  target.
- Why not a field of the roster: a roster's fields are all signed, and a reader that doesn't know one can't check the
  signature, so it would no longer believe the roster.
- A receiver that isn't connected misses a report unless the relay holds packets to a name while they're away (the
  in-memory relay of the tests does); a backend that takes reports stays connected.

## The automod

What it finds, and its two signed packets (`automod`, `amok`), are in `automod/README.md`. With the rules above:

- A message is looked at only once it would be shown: its signature checked, its writer held to the roster, its
  parent shown. A comment or reply under a message that is held waits as if that message weren't here, and is looked
  at when it is let through, at every depth.
- A held message is changed as a shown one is: where it was signed, only by its writer's signed edit, later than its
  last, or a deletion as above. It is looked at again after an edit.
- A held message goes in a history as any other, its packet and its latest edit's; then the approvals (`amoks`).
- Names are cut before they are looked at, and words too: what is read is what would be shown.
- An unsigned message is taken as the hub says who sent it here too: the owner's and the moderators' are never looked
  at, so a relay that says one in their name isn't held back by the automod either.

- An approval holds the SHA-256 of the words it lets through, so other words its writer signs under the same id and time
  are held as if it weren't there. One without it (written before 2026-12-11) isn't read.
- The rules have epochs, as form 2's rosters have: only the owner starts one, and rules of a later epoch win whatever
  their versions. With a roster that no longer lets their signer set them, the rules are let go.

What this doesn't do: the words are what the automod reads (a message's text, its poll's answers, its files' names, and
what its cards say). A writer who changes only what it doesn't read, as a card's link or what is in a file, keeps the
approval.

## People here

At most 1,000 people are held as present; a hello from one more is not held.

## Cards

A card's link (and a button's) is `https://` and more, 1,024 characters at most, with no white space, control or
format characters and no `\`. What stands between `https://` and the next `/`, `?` or `#` (the host) is not empty and
has no `@`: a browser skips more slashes, so `https:///bank.example@evil.example/` would open evil.example.

## Signing in

- A library signs in with the host bound in (v2) and refuses a hub that offers only v1, unless asked to allow it.
- The host is lower case, with its port where it is not the scheme's own (`ws` 80, `wss` 443); one longer than 255
  bytes is refused. An IPv6 address keeps its brackets and is best given in its shortest form, and a name that
isn't ASCII is best given in its `xn--` form, since the libraries differ in turning one into the other and the hub knows
its names by their letters. The hub's number is at least 16 bytes.
- `ws://` is taken only for a host on this machine (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`), unless asked.

## Members-only spaces

A space whose `membersOnly` is set (`mo: true` in an invite) is read only by those on its signed member list, held by
`vectors/members.json`. Every other space, global chat among them, is as above, byte for byte.

- **The space.** It has an owner (a key) and no link. Its chat room is bound to the owner:
  `sha256("ghost-members|" ‖ base ‖ owner)`, its first 16 bytes, where `base` is the first 16 bytes of
  `derive(seed, "hangout room")` (an open space's chat room). Its chat token is an open space's. A join to it carries
  `"mo": {"base": <32 hex>, "owner": <66 hex>}`.
- **Frames.** Every packet in the room is the epoch (4 bytes, big-endian) and then the packet sealed as any other.
  Epoch 0 is sealed with the space's key (`derive(seed, "voice key")`) and carries only `members`, `mpage`, `mkeys`,
  `mkeys?` and `members?`; none of those is read under any other epoch, nor anything else under epoch 0. Every other
  epoch has a random 32-byte key. A frame shorter than 4 + 12 + 16 bytes is not read.
- **The list** (`{"t": "members", "l": …}`, kept) is an object of exactly these fields, signed over
  `ghost-hangout members v1|` and its JSON without `s`, in this order:

  | field | |
  |---|---|
  | `rm` | the chat room (32 hex) |
  | `v` | its version: 1 … 2^53 − 1 |
  | `ke`, `ka` | the current epoch (1 … 2^31 − 1) and when it began (ms) |
  | `h`, `hd` | the history policy: `"all"`, `"fromJoin"`, or `"lastDays"` with `hd` 1 … 36,500 days (and only then) |
  | `n`, `d` | how many members (0 … 20,000), and the SHA-256 (64 hex) of the JSON of all their entries `[key, joinEpoch, joinedAt]`, sorted by key |
  | `out` | the ids this update removed: 1,000 at most, ascending, each once |
  | `a` | who besides the owner may sign the list: id → the owner's form-2 grant (`ghost-hangout admin v2|<owner hex>|<room>|<id>`), keys sorted |
  | `by`, `k`, `s` | the signer's id, key, and signature (128 hex) |

  A list is **believed** in its space where `rm` is the room, `by` is the id of `k`, `s` is `k`'s, every grant in `a`
  is the owner's, and its signer is the owner or in `a`. It **replaces** the one held where it is believed and, with
  one held, its `v` is greater and its `ke` no less; and where not the owner's, its signer is in the held list's `a`,
  its `a` is the same, and its `v` is 2^31 − 1 at most. A member's entry has `joinEpoch` 1 … 2^31 − 1 and `joinedAt` a
  time.
- **Pages.** `{"t": "mpage", "v", "d", "p", "m"}`: page `p` of the list whose version and digest these are, its `m` 400
  entries at most, in order. The members are known once every page of a list is here, each entry whole, keys strictly
  ascending, `n` of them, their digest `d`.
- **Boxes.** An epoch's key goes to one member as a box: 40 bytes (the key, then its start in ms as 8 bytes
  big-endian) sealed under `derive(conversationKey(issuer, member), "members key|<room>|<epoch>")`, 136 hex.
  `{"t": "mkeys", "k": <issuer's key>, "x": [[id, epoch, box], …]}` carries 200 at most; a reader takes those to it
  whose issuer may sign the list it holds.
- **Asking.** `{"t": "mkeys?", "h": [epochs held]}` and `{"t": "members?"}` are answered, to the asker alone, by one who
  may sign the list: the boxes the policy owes a member (or the owner) besides those held; the list and its pages to a
  member. Each at most 3 times in 30 seconds an asker. A reader keeps up to 1,000 frames of an epoch whose key it
  hasn't got, and asks at most every 10 seconds.
- **Updates.** Removing anyone, any rotation, the first list, and adding anyone where the policy is `fromJoin`, start a
  new epoch; its key goes to everyone on the list and to the owner. Whoever is added joins in the current epoch, at the
  update's time, and is given the epochs the policy owes them. Only the owner sets `a` (its admins on the roster who may
  manage, who are members).
- **Owed epochs.** Of the epochs held, in order, each ending where the next begins (the newest never): all of them to
  the owner and to whoever may sign the list; otherwise those from `joinEpoch` on, every one under `all`, and under
  `lastDays` also those that ended after `joinedAt − hd` days.
- **Invites.** A member is let in by key. The invite goes to their name (`Kind.TO_PEER`): the inviter's key (33
  bytes), then sealed under `derive(conversationKey(inviter, member), "members invite")`:
  `{"t": "invite", "sp": {"s", "n", "o", "kd", "rl"?, "mo": true}, "l": <the list>, "x": [[epoch, box], …]}`, its
  newest 200 boxes. Read where its sender is the inviter's id, the list is believed in the space, and the inviter may
  sign it.
- **Reading.** Under an epoch, a packet from one the full list doesn't hold (the owner aside) is not read. A reader is
  **removed** (it emits `removed` and leaves) where a list it believes names it in `out` or, once all its pages are
  here, doesn't hold it, or where the hub says it is out (below).
- **Saying.** Under the newest epoch held; nothing while the list held names an epoch whose key hasn't come, since it
  would be read by whoever that list removed.
- **History.** `sync?` is answered in a members-only space only with what was said from the start of the first epoch
  the asker is owed (as above, of those the answerer holds); to one who isn't on the list, with none.

What this doesn't do: whoever was removed keeps what they could read before, and so does the hub where it keeps
packets; nothing stops a member from handing on a key or the words. Whoever holds the seed reads the list (keys, and
when each joined) and can say packets under epoch 0, which nobody believes unless signed or sealed as above. Under
`lastDays`, the window is as fine as the epochs are short: a backend rotates daily (`tick`).

## Members-only spaces: the hub

What the relay (`UplinkMessenger/uplink-relay`) must do so a removed member can't stay in the room. Every rule it
needs is a pure function in each library (`membersRoom`, `MemberList.fromJson`, `replaces`, `membersFrom`, `admits`).
Until a relay does this, the space still holds: a removed member opens nothing sealed after their removal, but can
stay in the room, read the list, and say packets nobody takes.

1. **The room.** A join carrying `mo` is refused (`"err": "not that room"`) unless the room is
   `membersRoom(mo.base, mo.owner)` and `mo.owner` is a key. The room is then members-only, owned by `mo.owner`, for
   good: every later join to it is checked, with `mo` or without. The hub keeps what it holds of the room (owner, list,
   members) as long as it keeps its packets.
2. **The list.** `{"members": <room>, "l": <list>}` from a connection in the room is taken where it replaces the list
   held, by the rules above, as pending; `{"members": <room>, "p": <page>}` adds a page to it. Once every page is here
   and they check out (`membersFrom`), it is the list held. A list of no members needs no page.
3. **Admission.** A join to the room is admitted only from the owner, or from one the held list holds; before any list,
   only from the owner. Otherwise: `"ok": false, "err": "not a member"`, for a fresh key as for a returning one.
4. **Putting out.** When a list is taken, every connection in the room that it doesn't admit is put out of the room
   and told so: `{"room": <room>, "out": "members"}`. No packet into the room (kept, to all, or to one) is taken from
   anyone it doesn't admit.
5. **Saying so.** The answer to an admitted members-only join has `"mo": true`. A client tells the hub of each list it
   says, and its pages, only where it was told that.
6. **Channels.** A join carrying `mo` with `g` and `c` is to a channel of a members-only group (see "Groups and
   channels"). It is refused (`"err": "not that room"`) unless `g` is `membersRoom(mo.base, mo.owner)` and the room is
   `sha256("ghost-channel|" ‖ g ‖ c)`, its first 16 bytes. The room is then the group's for good: admission and putting
   out (3 and 4) go by the list held for `g`, and a list taken there puts out of each of its channels whoever it doesn't
   admit. Lists are said only in the group room.

What the hub still can't do: read anything. It checks who is let in, never what is said.

## Push

A phone that isn't in the chat can be woken when a leader posts or when somebody answers it, without the relay, Apple or
Google learning what was said. Each library does the device's side (`push` in each, held to `vectors/push.json`); the
relay's side is below, for the relay to build. Nothing here changes what a chat believes: a push is only a reason to
open the chat.

### Keys

Everything comes from one key `K`: the space's key, or in a members-only space the newest epoch's key the device holds,
so that the names move when it turns. There a device registered for pushes, on taking a newer epoch's key (or making
one), says `unreg` for the old scope and `reg` for the new; a device told it is removed says `unreg`:

- the **scope** `derive(K, "push scope")`, its first 16 bytes as hex: what the relay files registrations and hints under;
- its **token** `derive(K, "push token")` as hex: whoever registers or hints in a scope shows it, as with a room's;
- the **hint key** `derive(K, "push hint")`: what a hint is sealed with;
- the **reply key** `derive(K, "push reply")`. An install's **bucket** is the first byte of HMAC-SHA256 of its id
  (32 hex, as UTF-8) under the reply key: 0 to 255.

**Kept keys.** An app opens hints where the chat isn't open (a background push handler, a notification service
extension), so it keeps these four where that code can read them, in this form, the keys in this order:

```json
{"v":1,"s":<scope, 32 hex>,"t":<token, 64 hex>,"h":<hint key, 64 hex>,"r":<reply key, 64 hex>}
```

All hex is lowercase. A reader takes it only where it is an object with exactly these five fields, `v` the number 1,
`s` 32 hex digits and `t`, `h` and `r` 64 each; anything else is refused, not read in part. It holds no key that opens a
message: the hint key opens only hints, and the token only registers and hints. An app keeps this, **not the space's
key** (or an epoch's), which opens everything said; it is still a secret, kept in the device's secure store (Keychain,
Keystore). In a members-only space the keys change when the epoch key turns, or when the first comes: the chat says so
(`pushKeys` in JavaScript, `ChatEvent::PushKeys` in Rust, `PushKeysEvent` in Go and Dart) whenever its push keys' scope
is no longer the last it told of, never at open and never in a space that isn't members-only. The app keeps the new keys
in place of the old, which name a scope nobody hints in and open nothing said since. `vectors/push.json` (`kept`) holds
the form, byte for byte, and forms that must be refused.

### The hint

Sent beside each message that may wake someone, never instead of it:

- **`lp`, a leader's post**: a message not in a thread whose writer leads. A leader is the owner, or someone not banned
  who may chat and whose role's rank is above that of the role newcomers get (the role of an id the roster names
  nowhere). In a feed, whoever posts; in an open chat, the moderators and admins.
- **`rm`, a reply**: a message answering someone, its **parent**: the message it replies to (`rp`), else the post
  whose thread it is in (`th`). The parent's writer is named, where the parent is held and isn't the sender's own.
  Deeper threads change only which message is the parent.
- Nothing for a message the automod holds, nor where neither applies.

What is sealed is a signed packet (above) of kind `push`, signed for the **scope** in place of a chat room, its fields
in this order: `id` (the message's, 1 to 64 characters), `at` (when it was written), `n` (the name it was written under,
trimmed and cut at 64), `w` (the kinds, `lp` and `rm`, each once, in the order said), `to` (the ids it answers, sorted,
each once, 8 at most), then `rp` and `th` where the message has them. The text is padded with spaces (U+0020) to a
multiple of 256 bytes and sealed with the hint key; a reader takes the spaces off the end before reading the packet.

A hint is read only where it opens, is UTF-8, is a signed packet of kind `push` for this scope, its `id` is 1 to 64
characters, `at` a time, `n` a string, `w` a list with a kind it knows (the rest are passed over), and `to` a list of 8
ids at most. An `rp` or `th` that isn't 1 to 64 characters is no reply or thread. Its writer is who signed it.

A device shows a hint as a reply where it wants replies, the hint says `rm` and names it; otherwise as a leader's post
where it wants those, the hint says `lp`, the message is in no thread and its writer leads by the roster the device holds.
Never its own, a banned writer's, or one dated more than 5 minutes ahead of its clock. The words aren't in the hint: to
show them, the app opens the chat and reads the message by its id.

### Frames

JSON text frames on the signed-in connection. A relay that takes them says `"push": true` in its hello; a library sends
none to one that doesn't.

| Frame | Fields |
|---|---|
| Register | `{"push":"reg","s":<scope>,"st":<token>,"p":"apns"\|"fcm","tok":<device token>,"w":["lp","rm"],"rb":<bucket>,"env":…,"app":…,"ios":…}` |
| Unregister | `{"push":"unreg","s":<scope>}`; without `s`, every scope of this device |
| Hint | `{"push":"hint","s":<scope>,"st":<token>,"w":["lp"\|"rm",…],"rb":[<bucket>,…],"h":<base64 of the sealed hint>}` |
| Answers | `{"push":"ok","about":"reg"\|"unreg","s":<scope>}`, or `{"push":"err","about":…,"s":…,"err":<why>}` (no `s` where the frame had none) |

`w` in a registration is what the device wants, `lp` before `rm`; `rb` is there where it wants `rm`. A device token is
1 to 4,096 printable ASCII characters. `env` (`sandbox`, `production`), `app` (the bundle id, APNs's topic) and `ios`
(`bg` or `nse`) are for APNs, each where the app gives it. A hint's `rb` holds the buckets of whoever `to` names (sorted,
each once) and is there only with `rm`. A device registers again whenever its token changes, and unregisters when it
signs out (every scope) and when it is put out of a space; a library does the last itself.

### The relay

1. **Registrations.** Kept by `(scope, id, device)`, the id and device being the connection's own, the newest taking
   the place of any before: platform, token, kinds, bucket, `env`, `app`, `ios`, and when it was last made. The first
   frame in a scope sets its token, kept as a hash; one with another token is refused (`err`). A device may hold
   registrations in 500 scopes; a scope, 100,000 registrations.
2. **Unregistering** drops what it names and answers `ok`, whether or not there was any.
3. **A hint**, its token checked, wakes each device registered in the scope, but none of the sender's own id: where the
   hint says `lp` and the device wants `lp`, or says `rm`, the device wants `rm` and its bucket is in `rb`. Once a hint
   a device, whatever it matches. Nothing is answered to a hint; a hint with more than 8 buckets, or `h` over 4,096
   bytes, is dropped.
4. **Pushes carry only the hint**: FCM a data message, `{"data": {"u": "1", "s": <scope>, "h": <h>}}`, high priority
   for `rm` and normal for `lp`; APNs `{"aps": {"content-available": 1}, "u": {"s": <scope>, "h": <h>}}` with push type
   `background` and priority 5, or, where the registration says `"ios": "nse"`, `{"aps": {"alert": {"title": "Uplink",
   "body": "New activity"}, "mutable-content": 1}, "u": {…}}` with push type `alert` and priority 10, for the app's
   notification service extension to open and write over (or, with Apple's filtering entitlement, drop). No title, name,
   space or words of the relay's own beyond that placeholder.
5. **What goes stale.** A token APNs or FCM says is gone (410, `Unregistered`, `BadDeviceToken`) is dropped at once;
   a registration not made again in 30 days is dropped; a device that hasn't been woken in that time loses nothing.
6. **Limits.** 30 hints a minute from one id in one scope, 20 pushes a minute to one device, 10 registrations a minute
   from one connection; past them, dropped (a registration answered `err`).
7. **Logs** hold the scope, counts and outcomes, and nothing that can be opened or followed: no device token (its
   SHA-256's first 8 bytes at most), no `h`, no buckets, and no tie between a hint's sender and who was woken.

### What it gives away

- The relay sees who registered in a scope (by id and device, as everything else it carries), when each hint is sent and
  by whom, and its kinds. It can't open a hint, and doesn't hold `K`.
- Of a reply, it sees the buckets: every device that wants replies in a bucket is woken, and only the one named shows it.
  With *n* people registered for replies, about *n*/256 share a bucket. In a space of a few thousand that hides who was
  answered among a dozen or more; **in a small space a bucket is often one person, and the relay can tell who was
  answered.** A bucket is a keyed hash under the space's key, so it says nothing of the same person in another space.
- APNs and FCM see that a device was woken, when, and a sealed blob of a fixed size.
- A member put out of an open space keeps `K`: unless they unregistered, they keep being woken and can open the hints
  (ids, names and times, never words). In a members-only space removal turns the key, so the scope moves with it: the
  removed device unregisters, and if it doesn't, its registration is left where nobody hints and it can open none of
  the hints said after. Nor can they register in the new scope: its token comes from a key they are never given.
- A member can send hints that claim anything. A device believes a leader's post only of a leader by its own roster, a
  reply only where it is named, and opens the chat to see the message; the relay's limits bound the noise.
