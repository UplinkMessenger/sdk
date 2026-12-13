# Push notifications that say nothing (Ask 3)

HelloTrade wants a phone to light up when a leader posts, and when someone replies to you, without the relay (or Apple,
or Google) learning what was said or, as far as we can, who was replied to. This PR adds that to all four libraries,
with shared vectors, and writes down what the relay must do. The relay itself is `UplinkMessenger/uplink-relay`, not
this repository: its part is specified, not built.

> The brief pointed at `CLAUDE.md` for Ask 3's write-up; no such file is in the repository or its history, so this
> follows the brief as given to this session.

## What a device does

1. **Registers** for a space: `chat.registerPush({ platform: 'apns' | 'fcm', token, wants: ['leaderPost', 'replyToMe'] })`.
   One JSON frame to the hub, over the signed-in connection, so the relay knows the install and device it belongs to.
2. **Unregisters**: `chat.unregisterPush()` for one space; `unregisterAllPush(hub)` on sign-out (every space of this
   device). The chat unregisters by itself when this install is put out of the space (`removed`).
3. **Sends a hint** with each message, where the hub says it takes them (`hello.push`):
   - `leaderPost` where the message is a post (no thread) and its writer is a **leader**: the owner, or someone who may
     post and whose role outranks the one newcomers get. In a feed that is whoever posts; in an open chat, the
     moderators and admins, so every member's every line doesn't buzz everyone's phone.
   - `replyToMe` where it answers someone: the writer of its **parent** (the message it replies to, else the post whose
     thread it is in). Ask 2's deeper threads only change what the parent is (`parentOf` in each library); the hint
     goes to the parent's writer at any depth.
   - Nothing while the automod holds the message: the others don't see it yet.
4. **Opens a pushed hint** in the app: `openHint(pushKeys, h)` checks it was sealed for this space and signed by its
   writer, and `hintShows(hint, { me, roster, wants })` says whether to show it (`'leaderPost'`, `'replyToMe'`, or
   null), checking the writer against the roster the app holds. The hint carries the message's id (and thread and
   parent), its writer and the writer's name: never its words.

## What the relay sees

| | Relay sees | Relay doesn't see |
|---|---|---|
| Registration | the install and device (as signed in), the scope, the APNs/FCM token, the kinds wanted, a **reply bucket** (0–255) | the space's name, seed or key |
| Hint | the scope, the sender (as signed in), the kinds, the buckets of whoever is replied to, a sealed blob padded to 256 bytes | the words, the message id, who exactly is replied to |

**Scope.** Every push name comes from one key, `K` (the space's key today; see Ask 1): scope =
`derive(K, 'push scope')[0..16]`, its token `derive(K, 'push token')`, the hint key `derive(K, 'push hint')`, and the reply
key `derive(K, 'push reply')`. The relay holds the token's hash as it does a room's: only whoever holds the key can
register or hint in a scope.

**Who is replied to.** A reply hint carries buckets, not people: one byte of `HMAC(reply key, id)`. The relay wakes every
device in those buckets that wants replies; each opens the hint and shows it only if it names them. In a space of
thousands, a bucket is dozens of people. In a small one it is often one person, and the relay can tell who was replied
to: said plainly in `PROTOCOL.md`. Pushes are data-only (FCM `data`, APNs background or a service extension's
`mutable-content`), so a device that isn't named drops it unseen.

## Members-only spaces (Ask 1)

The push names all come from `K`, which each chat gets from one place (`pushKey` in each library: the space's key now).
Ask 1 points it at the key the members hold now. Removing someone then moves the scope: the removed device's
registration sits in a scope nobody hints to any more, and can't open a new hint. Members re-register under the new
scope when the key turns (Ask 1's event for it calls `registerPush` again). Until Ask 1 rotates a key, a removed member
who doesn't unregister keeps getting hints they can open (ids and names, no words): the roster check in `hintShows`
hides them in an honest app only.

## Ask 2 (threads 3 deep)

`replyToMe` goes to the parent's writer, found by `parentOf(message)`: `replyTo`, else `thread`. Ask 2 makes the parent of
a deep comment the comment it hangs from; it changes `parentOf` (or the field it reads) and nothing else here.

## Changes

- `js/src/push.ts`, `dart/lib/src/push.dart`, `go/push.go`, `core/src/push.rs`: push keys, buckets, sealing and opening a
  hint, whether it shows, the frames. `SpaceChat`: `registerPush`, `unregisterPush`, the hint on send, unregistering when
  removed. `Hub`: `info.push`.
- `vectors/push.json`, written by `cargo run --example push_vectors`: keys, buckets, sealed hints byte for byte, what
  opens and what doesn't, what shows to whom, the frames. Each library's test reads it; CI checks the Rust output.
- `PROTOCOL.md`: "Push" (the device's side, and the relay's: storing registrations, matching, data-only pushes,
  limits, logs).
- Examples: `js/examples/react-native-push.ts` (React Native: Firebase Messaging and Notifee as stand-ins passed in),
  `dart/example/push.dart` (Flutter's `firebase_messaging` shape).
- `chat.send` and its errors are as they were: "blocked by the automod: …", and a held message's `automod.action` is
  `hold`. A hint that fails to go never fails the send.

## What the relay team builds (`uplink-relay`)

All of it is in `PROTOCOL.md`, "Push" → "The relay". In short:

1. Say `"push": true` in the hello. The libraries send no push frame to a relay that doesn't.
2. `{"push":"reg"}`: the first frame in a scope sets its token (kept as a hash); store
   `(scope, id, device) → platform, token, kinds, bucket, env, app, ios, when`; answer `{"push":"ok","about":"reg","s":…}`
   or `{"push":"err",…}`.
3. `{"push":"unreg"}`, with `s` or without (every scope of the device): drop, answer ok.
4. `{"push":"hint"}`: check the token; wake each device in the scope but the sender's own where `lp` is hinted and
   wanted, or `rm` is hinted and wanted and the device's bucket is in `rb`. Once a hint a device. No answer.
5. Push data only: FCM `data: {u: "1", s, h}`; APNs `{"aps":{"content-available":1},"u":{s,h}}` (push type `background`),
   or a placeholder alert with `mutable-content` where the registration says `"ios":"nse"`.
6. Drop tokens APNs/FCM say are gone, and registrations not renewed in 30 days.
7. Limits (proposed, the relay team's to tune): 30 hints/min a sender a scope, 20 pushes/min a device, 10
   registrations/min a connection, 500 scopes a device, 100,000 registrations a scope, 8 buckets and 4,096 bytes of `h`
   a hint.
8. Logs: scope, counts and outcomes only. No tokens (a short hash at most), no `h`, no buckets, no tie between a
   hint's sender and who was woken.

## Status

- Rust, JS, Go and Dart each pass `vectors/push.json` (hints sealed byte for byte, what opens, what shows, the
  frames) and a chat test against a stand-in hub: registering, a leader's post, a comment answering it, an answer to
  that comment (the parent's writer, not the post's), nothing for a member's post, a reply to oneself or a held
  message, unregistering, unregistering by itself when kicked, and nothing at all to a relay without pushes.
- Every suite passes as before: `cargo test --workspace`, `npm test` and `tsc` (and the RN example type-checks),
  `go vet` and `go test`, `dart analyze` and `dart test`, and `web/`'s check, tests and build. The live tests against a
  relay weren't run here: they need `uplink-relay`, which doesn't send pushes yet, so no push frame is sent there.
- CI: the push vectors are checked against the Rust output, and the RN example is type-checked.

## Not done here

- The relay (above).
- Ask 1's key rotation and Ask 2's deeper parents: hooks only.
- A live test of pushes: the relay in CI doesn't send them. The libraries' tests check frames against a stand-in hub.
