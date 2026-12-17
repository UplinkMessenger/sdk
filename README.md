# Uplink SDK

Build chat rooms, comment feeds, bots and custom interfaces for [Uplink](https://uplinkmessenger.com/).

## Add live chat to a website

[Create a space in Uplink Admin](https://satellite.im/app/admin/). Keep the owner key private.
Replace `YOUR_SPACE_LINK` with the public space link and paste both lines inside your HTML body.
Anyone with the link can read the room. Use a separate private channel for sensitive support requests.

```html
<script src="https://satellite.im/sdk/uplink-chat-0.1.0-6ea9920f0f6c.js" integrity="sha384-Lv5C9dlB/m/qzWzAL5mV7DNvC/l9AbtV5fP68h1nVUih5QyTKKk7VKEUGgiD8aCz" crossorigin="anonymous" defer></script>
<uplink-chat space="YOUR_SPACE_LINK" mode="chat" theme="auto"></uplink-chat>
```

Visitors pick a name and can talk to each other from their browsers. Use `mode="live"` beside a livestream
or `mode="feed"` for posts with comments. Set writing permissions in Admin. No npm installation is needed.
[Configure the widget](https://uplinkmessenger.com/docs/sdk/web/) or try the [HTML, React and Next.js examples](examples/website-chat/).

## Build a custom chat client or bot

```sh
npm install @uplinkmessenger/uplink-sdk@0.1.0
```

Try the [welcome bot](examples/welcome-bot/) to greet players and answer `!rules` with an interactive card.
The [first TypeScript program](https://uplinkmessenger.com/docs/sdk/#hello) runs with this release.
Examples below cover the source tree. Reactions, pins, push registration and members-only creation in
TypeScript require [a newer source build](https://uplinkmessenger.com/docs/sdk/install/#source).

## What is here

| Folder | What it is |
| --- | --- |
| `core/` | `uplink-core`: the Uplink protocol in Rust. Identity, the relay's hub, spaces and their chat, sealing. The reference every other library is held to. |
| `js/` | `@uplinkmessenger/uplink-sdk`: TypeScript, for the browser, Node, Deno and Bun, written natively (audited `@noble` cryptography). |
| `go/` | `github.com/UplinkMessenger/uplink-sdk/go`: Go, written natively on the standard library's cryptography. |
| `dart/` | `uplink_sdk`: Dart and Flutter (the web too), written natively on the cryptography the app itself uses. |
| `cli/` | `uplink`: a command line to make a space, write in it, moderate it and keep it, from a terminal or a server. |
| `web/` | [Live chat widget](web/README.md) and Uplink Admin. Load the pinned script above or build from source. |
| `vectors/` | Test vectors every library must reproduce byte for byte: keys, names, signatures, a space's room, token and key, sealed and signed packets. |
| [`PROTOCOL.md`](PROTOCOL.md) | The rules a space's chat is read by, the same in every library. |

The guide and reference, with every example in each language, are at
[uplinkmessenger.com/docs/sdk](https://uplinkmessenger.com/docs/sdk/).

Each language has its own library, written the way that language's developers expect, where that makes sense. The
Rust core is the reference: it is checked against the real app and relay, and it writes the vectors the others are
checked against.

## A global chat in a few lines

Rust:

```rust
let keys = Keys::generate();                       // your platform's key: keep its scalar safe
let space = Space::create("Lobby", Some(&keys));   // you own it: your signed roster decides who may write
let hub = Hub::connect("wss://satellite.im/hub", keys, "bot").await?;
let chat = SpaceChat::open(&hub, space.clone(), "Lobby bot").await?;
chat.send("Welcome!").await?;
println!("{}", space.link());                      // anyone opens this in the app or a browser to join
```

TypeScript:

```ts
import { Keys, Space, Hub, SpaceChat } from '@uplinkmessenger/uplink-sdk';
const keys = Keys.generate();
const space = Space.create('Lobby', keys);
const hub = await Hub.connect('wss://satellite.im/hub', keys, 'bot');
const chat = await SpaceChat.open(hub, space, 'Lobby bot');
chat.on((e) => { if (e.type === 'message') console.log(e.message.name, e.message.text); });
await chat.send('Welcome!');
```

Go:

```go
keys, _ := uplink.GenerateKeys()
space := uplink.CreateSpace("Lobby", keys)
hub, _ := uplink.Connect(ctx, "wss://satellite.im/hub", keys, "bot")
chat, _ := uplink.OpenChat(ctx, hub, space, "Lobby bot")
chat.On(func(e uplink.ChatEvent) {
	if m, ok := e.(uplink.MessageEvent); ok {
		fmt.Println(m.Message.Name, m.Message.Text)
	}
})
chat.Send("Welcome!")
```

Dart and Flutter:

```dart
final keys = Keys.generate();
final space = Space.create('Lobby', keys);
final hub = await Hub.connect('wss://satellite.im/hub', keys, 'bot');
final chat = await SpaceChat.open(hub, space, 'Lobby bot');
chat.events.listen((e) { if (e is MessageEvent) print('${e.message.name}: ${e.message.text}'); });
await chat.send('Welcome!');
```

## Who said it

A message, an edit, a deletion and a kick carry their writer's key and signature, and every library checks them, live and
in a history somebody else hands on: neither the relay nor another member can say one in someone's name. A roster and an
admin's grant name the space they are for, and what the owner signs always stands over what an admin did.

- `signed` on a message says whether it was. The Uplink app doesn't sign yet: what is written there reads `signed: false`,
  and its writer is the one the relay says sent it. Nor does the app believe the rosters these libraries now write for a
  space made here; it has to follow [`PROTOCOL.md`](PROTOCOL.md) before a space is shared between the two.
- Connecting refuses a hub that offers only the older sign-in (v1), which names no hub, so one hub could pass it to
  another and sign in as you; and a `ws://` address that isn't this machine's. Each can be allowed when you connect:
  `ConnectOptions { allow_v1, allow_insecure }` with `Hub::connect_with` (Rust), `{ allowV1, allowInsecure }` (TypeScript),
  `ConnectWith` and `ConnectOptions{AllowV1, AllowInsecure}` (Go), `allowV1:` and `allowInsecure:` (Dart).
- A space's key is in its link. Whoever has the link reads everything said there.

## Cards in messages

A message can carry up to four cards: a title, a line or two, facts, up to three buttons, an accent colour, an
`https://` link, and data of your app's own (a JSON object, 2 KB at most) that your screens read to open the thing the
card is about. The app and `<uplink-chat>` draw them; an older reader shows a line per card instead.

```ts
await chat.send('New position', {
  embeds: [{
    kind: 'trade',                                   // your word for what it is
    title: 'Long BTC-PERP',
    link: 'https://trade.example.com/t/42',          // what a tap opens where your app doesn't take it
    color: '#22aa66',
    fields: [{ name: 'Entry', value: '64,200' }, { name: 'Stop', value: '63,100' }],
    actions: [{ label: 'Open trade', id: 'open' }, { label: 'Chart', link: 'https://trade.example.com/c/42' }],
    data: { trade: 42 },                             // yours: sealed with the message, read back as sent
  }],
});
```

Rust: `chat.send_embeds("New position", &[Embed::new("trade").title("Long BTC-PERP").field("Entry", "64,200")
.action("Open trade", None, Some("open")).data(json!({"trade": 42}))])`; Go: `chat.SendWith("New position",
uplink.SendOptions{Embeds: []uplink.Embed{…}})`; Dart: `chat.send('New position', embeds: [Embed('trade', …)])`. On a
page, `<uplink-chat>` fires `uplink-embed` when a card or one of its buttons is clicked; `preventDefault()` keeps the
link from opening, so your own app opens the trade in place (see [`web/README.md`](web/README.md)).

## A leader's feed

A feed is a space where leaders post and everyone else comments under a post, in its thread. The `comment` permission
is that: it writes in a thread, under a post, and nowhere else. Send messages (`chat`) covers it, so Member and up
write anywhere. Give newcomers a role with `comment` only and make your leaders members:

```ts
chat.updateRoster((r) => {
  r.roles.push(new Role({ id: 'commenter', name: 'Commenter', rank: 5, perms: ['invite', 'comment'] }));
  r.newcomer = 'commenter';
});
chat.setRole(leaderId, 'member');

await chat.send('In with you.', { thread: post.id });   // a commenter's comment under a post
await chat.send('A post of my own');                    // refused: "this space's roles let you comment, not post"
```

Rust: `Role::new("commenter", "Commenter", 5, [Perm::Invite, Perm::Comment])` and `chat.send_with(text, None,
Some(&post.id))`; Go: `uplink.PermComment` and `chat.SendWith(text, uplink.SendOptions{Thread: post.ID})`; Dart:
`Perm.comment` and `chat.send(text, thread: post.id)`. Every reader holds the writer to it: a post from someone who
may only comment is dropped. `<uplink-chat mode="feed">` lays a space out this way and its dashboard sets the roster up
("Leaders post, everyone comments"); a second space, where newcomers write as members, is the room anyone talks in.

Comments nest three levels deep under a post: `thread` takes a post, a comment or a reply, and a commenter may write at
every depth. Anyone who may comment reacts, once per emoji:

```ts
const c = await chat.send('A comment', { thread: post.id });         // depth 1
const r = await chat.send('A reply', { thread: c.id });              // depth 2
await chat.send('A reply to the reply', { thread: r.id });           // depth 3; one more is refused: "too deep"
chat.tree(post.id);        // { id, depth, message, children: [...] }, oldest first; a deleted comment with replies is message: null
chat.children(c.id); chat.childCount(c.id); chat.replyCount(post.id);
chat.react(r.id, '👍'); chat.unreact(r.id, '👍'); chat.reactions(r.id);   // [{ emoji, count, by, mine }]
```

A reader that doesn't know replies yet (the app, until it does) shows them as comments on their post.

## Pinned messages and comments turned off

The owner, and anyone who may manage messages, pins up to 20 messages, in order; every reader holds the same list. A
post's writer, or a moderator above them, turns its comments off (from the start, or later) and on again:

```ts
chat.pin(m.id);            // pinned message #1; chat.unpin(m.id); chat.setPins([a.id, b.id]) sets the whole list
chat.pins; chat.pinned;    // the ids, and the messages held, #1 first; a 'pins' event when they change
const post = await chat.send('No comments on this one', { comments: false });
chat.setComments(post.id, true);   // or false; chat.commentsOpen(post.id), chat.mayTurnComments(post.id), a 'comments' event
```

A comment under a post whose comments are off is refused when sent, and not taken by readers.

## Moderation

The owner, the admins and the moderators act from inside any app built on Uplink. Each action has a check that says
whether this install may do it, the very one the action makes, so a menu shows only what will work:

```ts
chat.mayDelete(m.id); chat.mayHide(m.id); chat.mayApprove(m.id);          // a message's menu
chat.mayTimeout(id); chat.mayRemove(id); chat.mayBan(id); chat.maySetRole(id, 'moderator');  // a member's
chat.roleOf(id); chat.assignableRoles(id);                                 // their badge, and the roles you may give

chat.hide(m.id);                    // held for review for everyone but its writer, its replies with it; chat.unhide(m.id)
chat.held; chat.heldCount;          // what waits for review: chat.approve(m.id) or chat.reject(m.id)
chat.timeout(id, { until: Date.now() + 10 * 60_000, reason: 'cool off' });  // no writing, reacting or editing until then
chat.timeout(id, { until: TIMEOUT_FOREVER, channel: 'general' });           // in one channel of a group, until lifted
chat.timedOut(id); chat.endTimeout(id);                                     // a 'timeout' event when it changes
chat.kick(id);                      // out now, may come back; in a members-only space, off the list too
chat.ban(id, { reason: 'spam' });   // for good: { removedFromList } says whether they are off the member list
chat.messagesBy(id, { acrossChannels: true });   // what they said, of what this device holds, newest first

await chat.report({ message: m.id }, { reason: 'scam', note: 'asks for money' });  // or { member: id }
chat.setReportKeys([moderationServiceKey]);      // where reports go: the owner's key until an admin says otherwise
chat.on((e) => e.type === 'report' && queue(e.report));          // on a key reports go to
SpaceChat.verifyEvidence(report.evidence, room);  // who said what, by their own signature
```

A moderator can't sign the roster, so their ban goes as a signed `ban` packet that every library takes as the roster's
own; a backend running a members-only space (`MembersAdmin`) takes whoever is banned off the member list. `mute` stays
calls only: a timeout is what stops someone writing. A report is sealed to each key reports go to, so the reported and
the other members never read it.

## Groups and channels

A group is a space whose owner lists **channels**: rooms of their own that share the group's roster and, in a
members-only group, its member list and keys. One invite, one role and one removal cover every channel. A study group,
a creator's community, a club or a team uses one group with a channel per topic.

```ts
const group = Space.create('Book club', ownerKeys);                 // or Space.createMembersOnly(...)
const chat = await SpaceChat.open(hub, group, 'Host');
chat.setChannels([
  { id: 'general', name: 'General' },                                 // kind 'chat': anyone who may chat posts
  { id: 'announcements', name: 'Announcements', kind: 'posts', emoji: '📣', place: 1 },  // only hosts post
  { id: 'questions', name: 'Questions', kind: 'posts', noComments: true },  // comments off until a post's switch
]);
chat.setProfile({ name: 'Book club', description: 'One book a month', topics: ['books'], links: [{ kind: 'web', url: 'https://club.example' }] });
const general = await chat.openChannel('general');                   // a SpaceChat: send, threads, pins, all as ever
general.channel;  // { id, name, kind, emoji, about, place, noComments }
chat.channels; chat.profile;                                         // 'channels' and 'profile' events when they change
openGroupProfile(chat.profilePacket, group.chatRoom, group.owner);   // a profile checked from its packet alone, for non-members
```

Only the owner sets the channels and the profile. A role given in a channel is given in the group. A channel's id makes
its room, so it never changes; its name, kind, place and the rest can.

## Members-only spaces

A paid space: only those on its signed member list read it, and whoever is removed reads nothing said after. It has no
link; you let people in by their public key, and each gets an invite on the hub. What is said is sealed with a key that
changes whenever anyone is removed, handed to each member alone.

```ts
const space = Space.createMembersOnly('Pro traders', platformKeys);
const chat = await SpaceChat.open(hub, space, 'Platform');
chat.addMembers([alicePublicKey, bobPublicKey]);         // one signed update; each gets an invite
chat.setHistoryPolicy({ lastDays: 30 });                 // or 'all', or 'fromJoin'
chat.removeMember(bobId);                                // a new key, for everyone but Bob

// A backend, in Node with no browser:
const admin = await MembersAdmin.open({ url, keys: platformKeys, space });
admin.removeMembers(lapsed);
```

A member opens an invite with `SpaceChat.onInvite(hub, (i) => SpaceChat.open(hub, i.space, name, { members: i.members }))`.
The same is in Rust, Go and Dart; the rules are in [PROTOCOL.md](PROTOCOL.md), with what a relay must do to keep a
removed member out of the room.

## The automod

Every space has one, on by default. Each reader's device reads each message as it comes (the chat is sealed, so no
server can): slurs, hate and urging self-harm are blocked; threats, abuse aimed at someone and scams are held until the
owner or a moderator lets them through; swearing is fine. It is no language model. It reads words after undoing the
usual ways of hiding them (look-alike letters, accents, digits for letters, letters spaced out or repeated), from one
lexicon every library carries alike (`automod/`, its rules in `automod/README.md`, held to `vectors/automod.json`).

```ts
await chat.send('n1gg3r');               // refused: "blocked by the automod: slur"; nothing is sent
const m = await chat.send('kys loser');  // blocked too (self-harm); a threat or an insult aimed at someone is sent,
                                         // marked m.automod.action === 'hold', and shown to nobody else yet
chat.on((e) => e.type === 'held' && console.log('to review:', e.message.text, e.verdict.reasons));
for (const { message } of chat.held) chat.approve(message.id);  // the owner or a moderator: shown to everyone
chat.setAutomod({ ...chat.automod, level: 'strict', block: ['mixtape'] });  // signed, for everyone in the space
```

Levels: `off`, `relaxed` (only the worst blocked), `standard`, `strict` (insults and swearing held too). A space's own
words are blocked or held as well, and an unfit name is shown as "Member" and four letters of the id. The owner and
whoever may manage messages are never held. Rust: `uplink_core::automod`, `chat.approve`, `chat.set_automod`; Go:
`AutomodCheck`, `chat.Approve`, `chat.SetAutomod`; Dart: `automodCheck`, `chat.approve`, `chat.setAutomod`. The
dashboard and `<uplink-chat>` show it: what is held waits in the dashboard's review list, and a visitor is told why a
message wasn't sent, or that theirs is held. Uplink's app reads the same lexicon, and its circles set the rules for
all their spaces at once.

## Push notifications

A phone can be woken when a leader posts or when someone answers it, without the relay, Apple or Google reading a word.
Each message that may wake someone goes with a **hint**: its kind in the clear, and, sealed with a key made from the
space's, its id and who wrote it. A reply names whom it answers only by a bucket of 256, so the relay wakes every phone
in it that wants replies and only the one answered shows it. The words are never in a push: the app opens the chat at
the message. The relay's side is in `PROTOCOL.md` ("Push"); the hosted relay is yet to send them.

```ts
await chat.registerPush({ platform: 'fcm', token, wants: ['leaderPost', 'replyToMe'] });   // again when it changes
// Keep the push keys (not the space's key) and roster where the push handler can read them: at open, and again
// whenever they change. In a members-only space the keys turn when someone is put out.
const keep = () => secureStore.set(chat.room, JSON.stringify({ keys: chat.pushKeys, roster: chat.roster }));
keep();
chat.on((e) => { if (e.type === 'pushKeys' || e.type === 'roster' || e.type === 'members') keep(); });
// In the app's push handler, with the chat closed:
const kept = JSON.parse(await secureStore.get(room));
const hint = openHint(PushKeys.fromJson(kept.keys)!, data.h);
const why = hint && hintShows(hint, { me, roster: Roster.fromJson(kept.roster)!, wants: ['leaderPost', 'replyToMe'] });
if (why) notify(hint.id, why === 'replyToMe' ? `${hint.name} replied to you` : `${hint.name} posted`);
await unregisterAllPush(hub);  // signing out; a chat unregisters by itself when its install is put out
```

The kept keys (`{"v":1,"s":…,"t":…,"h":…,"r":…}`) open hints and nothing else: no message. Keep them in the device's
secure store all the same.

Rust: `uplink_core::push`, `chat.register_push`, `PushKeys::to_json` / `from_json`, `ChatEvent::PushKeys`; Go:
`RegisterPush`, `OpenHintBase64`, `HintShows`, `PushKeys.JSON` / `PushKeysFromJSON`, `PushKeysEvent`; Dart:
`registerPush`, `openHintBase64`, `hintShows`, `PushKeys.toJson` / `fromJson`, `PushKeysEvent`. Examples:
`js/examples/react-native-push.ts` (React Native, with Firebase Messaging and Notifee) and `dart/example/push.dart`
(Flutter). Held to `vectors/push.json`.

## From the command line

`uplink` (in `cli/`, `cargo install --path cli`) makes a space and runs it without writing any code:

```sh
uplink new "Acme Lobby" --key-file acme.key   # a key, in a file only you can read, and a space it owns
export UPLINK_SPACE=…                         # the link it prints; the key from --key-file, or UPLINK_KEY
uplink send "Welcome!"
uplink send "New position" --embed '{"kind":"trade","title":"Long BTC-PERP","data":{"trade":42}}'
uplink tail                      # the chat as JSON lines: what is held, then what comes
uplink role <id> moderator       # and ban, unban, remove, mute, unmute, delete <message id>
uplink keep                      # run on a server: hands latecomers the history and the roster
```

The relay is the one the link names, or `--hub` / `UPLINK_HUB`. The space's signed roster is kept beside the key file (or in
`--state`) between runs, so a change of roles starts from the last one even where the relay no longer has it.

## Testing

- `cargo test`, `cd js && npm test`, `cd go && go test ./...` and `cd dart && dart test`: each library against
  `vectors/core.json`, and `vectors/members.json` for members-only spaces.
- With a relay of your own (`GHOST_HUB_NAMES=127.0.0.1:8787 dart run bin/relay.dart --port 8787` in
  [uplink-relay](https://github.com/UplinkMessenger/uplink-relay)) and `UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub`, the
  live tests run too: two installs talk, a latecomer catches up, a ban holds, and JavaScript, Go and Dart each hear the
  Rust core
  (`cargo build --example chat` first).
- `cd web && npm test`, and with `UPLINK_TEST_HUB` and Chrome, `npm run test:browser`: the dashboard makes a space and
  two visitors talk, reply, edit and delete while the owner sets who writes, bans and posts, a card's clicks reach
  the page, and in a feed a leader posts while a newcomer may only comment.
- The docs' examples: `node sdk/check.mjs <this checkout>` in
  [uplink-docs](https://github.com/UplinkMessenger/uplink-docs) builds every example the docs show against these
  libraries. Run it after changing a public name.

`.github/workflows/test.yml` runs all of it on every push, the live tests on a relay it starts itself.

## Roadmap

- [x] **Core protocol (Rust):** identity, hub sign-in, rooms, a space's seed → room, token and key, its chat and roles
- [x] **Test vectors** shared by every language, checked against the app's own
- [x] **Headless libraries:** Rust, JavaScript/TypeScript, Go and Dart, each held to the vectors and to the Rust core on
  a live relay
- [x] **Global chat:** create a space for a platform, owned by the platform's key, with signed roles for moderators
  ([the guide](https://uplinkmessenger.com/docs/sdk/global-chat/), and `uplink new` / `uplink keep` from the command line)
- [x] **Automod** in every library alike: hate, slurs and threats blocked or held without a language model, a review
  list for moderators, unfit names hidden (`automod/`)
- [x] **Push notifications** that carry no words: a leader's post and a reply to you, a reply named only by a bucket
  (`PROTOCOL.md`, "Push"); the relay's side to come
- [ ] **A local model's second look** at what is held, from the SDK (the app has one: Qwen, Ollama or llama-server)
- [ ] **Embed a circle's spaces** through one platform-agnostic API
- [ ] **UI kits** for Flutter, React Native, iOS and Android that match the app's look and behaviour
- [x] **Drop-in modules:** live chat, global chat and more, with a web dashboard for admins (`<uplink-chat>` in
  [`web/`](web/), [embed instructions](https://uplinkmessenger.com/docs/sdk/web/) and
  [Uplink Admin](https://satellite.im/app/admin/))
- [x] **API documentation** for every feature, with a picker for the language of the examples
  ([uplinkmessenger.com/docs/sdk](https://uplinkmessenger.com/docs/sdk/); grows with each feature below)
- [ ] **All of the app's major features** reachable through the APIs

## Licence

MIT, like the rest of Uplink. See `LICENSE`.
