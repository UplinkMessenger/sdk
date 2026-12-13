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
