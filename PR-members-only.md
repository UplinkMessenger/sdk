# Members-only spaces: a signed member list, epoch keys, a history policy, and the relay's admission check

HelloTrade's Ask 1: paid spaces where only the people the platform lets in can read, and where someone removed loses
access to everything said after they leave. Today a space's key is made from its seed, so whoever once held the link can
read the room forever. A members-only space keeps the seed for its room's name and the few packets about membership, and
seals everything people say with an **epoch key** that is handed to each member alone, sealed to their public key.
Removing anyone starts a new epoch.

Spaces that aren't members-only, global chat among them, are unchanged byte for byte: nothing new is said in them and
nothing they say is read differently. `chat.send` and its errors are unchanged ("blocked by the automod: …", and
`m.automod.action === 'hold'`).

> The brief asked for `CLAUDE.md` to be read first. There is no `CLAUDE.md` in this repository (on any branch), so this
> follows the task as it was handed over.

## What a members-only space is

- `Space.createMembersOnly(name, owner)` makes one (Go `CreateMembersOnlySpace`, Rust `Space::create_members_only`,
  Dart `Space.createMembersOnly`). It has **no link**: `space.link` throws in JavaScript and Dart (`StateError`) and is
  empty in Go and Rust. Its chat room is bound to its owner as a read-only room is
  (`sha256("ghost-members|" ‖ base ‖ owner)`), so nobody else can open it first on the hub.
- People are let in **by public key**: `addMember(publicKey)` signs a new member list and sends the new member an
  **invite** to their name on the hub (`Kind.TO_PEER`, held by the hub while they are away), sealed to their key: the
  space (its seed), the member list and their epoch keys. Nothing anyone can forward opens the space.

## The signed member list

`{t: "members", l: {...}}`, said kept in the room (sealed with the seed's key, which every member and the relay's
admission check can read: it holds no secret), and given to the hub. Signed by the owner, or by an admin the owner named
**in the list** (`a`, each with the owner's form-2 grant), so the hub and every reader check it without the roster:

| field | |
|---|---|
| `rm` | the chat room |
| `v` | version, greater with every change |
| `ke`, `ka` | the current key epoch and when it began (ms) |
| `h`, `hd` | history policy: `all`, `fromJoin`, or `lastDays` with `hd` days |
| `n`, `d` | how many members, and the SHA-256 of all of them (`[[publicKey, joinEpoch, joinedAt], …]`, sorted) |
| `out` | who this update removed (1,000 at most), so a removed reader knows without the whole list |
| `a` | admins who may sign the list: id → the owner's grant |
| `by`, `k`, `s` | the signer, their key, their signature over `ghost-hangout members v1|` and the rest |

The members themselves go in pages of 400 (`{t: "mpage"}`), checked against `d`; a list holds 20,000 members at most.
A bulk add or remove is one signed update. An admin can't change `a` or go past version 2^31 − 1; the owner can.

## Epoch keys and the history policy

- Every packet in a members-only room is `epoch (4 bytes, big-endian) ‖ sealed`. Epoch 0 is the seed's key (the list,
  its pages, key boxes, and asking for them); every other epoch has a random 32-byte key.
- A **box** gives one member one epoch's key and start: AES-GCM under
  `derive(conversationKey(issuer, member), "members key|<room>|<epoch>")`. Only the issuer and the member can make or
  open it, so a box needs no signature; it counts where its issuer may sign the list.
- **Removing** anyone starts a new epoch, and its key goes to everyone left. **Adding** starts one where the policy is
  `fromJoin`, so a newcomer can't read what was said earlier in the epoch they join.
- **History policy**, set by the owner or a list admin (`setHistoryPolicy`), decides which old epochs a newcomer is given:
  `all` every one, `fromJoin` none before they joined, `lastDays: N` those that ended less than N days before they
  joined. For `lastDays` the backend rotates on a schedule (`tick()`, daily) so the window is a day wide at most. Admins
  hold every epoch, to hand them on. A changed policy holds for whoever joins next.
- A member who missed a rotation asks (`mkeys?`); an admin who is there answers with the boxes they are owed.

## The backend admin API (Node, no browser)

`MembersAdmin` (JavaScript, runtime-neutral, in `js/src`): `addMember`, `addMembers`, `removeMember`, `removeMembers`,
`members`, `setHistoryPolicy`, `rotate`, `tick`, and `state()` to persist the keyring and list between runs. The same
methods are on `SpaceChat` in every library, for an admin's own device.

## Two holes found while building it, closed in every library

- **History answers bypassed the policy.** A member answering `sync?` handed on everything it held, so a `fromJoin`
  newcomer got earlier messages as plaintext from a peer. Answers in a members-only space now start at the first epoch
  the asker is owed, and a non-member gets none.
- **A moment between a list and its key.** A member who had taken a list removing someone, but not yet the new epoch's
  box, still sealed under the old key, which the removed member holds. Nothing is now said under an epoch older than
  the list's (`not allowed: this install holds no key of the space's newest epoch yet`) until its key comes.

## Removed clients

A client emits `removed` (`{type: "removed", banned: false}`; `RemovedEvent` in Go and Dart, `ChatEvent::Removed` in
Rust) and closes where a newer list it believes names it in `out`
or leaves it out, or where the hub says it was put out of the room.

## The relay's admission check (specified, not built here)

The relay is `UplinkMessenger/uplink-relay`, not this repository. `PROTOCOL.md` ("Members-only spaces: the hub") says
what it must do; in short:

1. A join carrying `mo: {base, owner}` makes the room members-only where `room = sha256("ghost-members|" ‖ base ‖ owner)[0..16]`.
2. It takes a list (`{"members": room, "l": …}`, then its pages) only by the rules every library holds to, and keeps the newest.
3. It admits a join only from the owner or a member; answers `ok: false, err: "not a member"` otherwise.
4. On taking a list, it puts out every connection in the room that isn't on it (`{"room": …, "out": "members"}`), and
   takes no packet into the room from anyone not on it.
5. It answers a members-only join with `mo: true`, so a client knows it is enforced (`chat.relayChecksMembers`).

The rules to check a list are pure functions in every library (`MemberList.fromJson`, `replaces`, `admits`,
`membersRoom`), so the relay, which is written in Dart, can call the Dart package's.

Until the relay does this, a members-only space still holds: a removed member keeps the room's name and its seed, and
can still be handed packets, but can open nothing sealed after they were removed. What they could still do without the
check: see who is on the list, and say packets nobody else takes.

## With push hints (#2) and nested comments and reactions (#1)

- **Push.** In a members-only space a chat's push keys come from the newest epoch's key it holds, not the seed. A device
  registered for pushes moves its registration to the new scope when it takes a new key (`unreg` the old, `reg` the
  new), and a device told it is removed unregisters. A removed member is left registered, if at all, in a scope nobody
  hints in, and can open none of the hints said after: they can't tell that a leader posted, or who was answered. Before
  this, push keys came from the seed, which a removed member keeps.
- **Threads and reactions.** Comments and replies at every depth, and reactions, go through the same sealing as any
  message, so they are under the epoch key. The removal test now posts a comment, a reply and a reply to that reply, and
  reactions, after the removal, and checks that none of the room's packets opens with anything Bob held.

## Tests

- `vectors/members.json`: the room, a list's signed bytes and signature, its digest, a box, a packet's frame, and which
  epochs each policy owes a member; every library reproduces it.
- In every library: a removed member given every raw packet said after their removal opens none of them with all they
  hold; `fromJoin`, `all` and `lastDays` newcomers open exactly the epochs they are owed; lists are refused from a
  removed admin, with a changed `a` from an admin, and out of order; a space that isn't members-only says the same bytes
  as before.
- The removal test, in every library, runs on a test relay that also takes push registrations and hints: before the
  removal a hint reaches Bob; after it no hint names Bob and none opens with his push keys, while Alice's do. With push
  keys made from the seed, as before, the test fails in each library (checked).

## What passes

Run after merging main (nested comments #1, push hints #2) into this branch, and with push following the epochs:

- JavaScript: `tsc` clean, `npm test` 89 pass, 0 fail (22 live tests skipped without a relay); `members.json`
  regenerates byte for byte.
- Go: `gofmt`, `go vet` clean; `go test ./...` passes, and the members tests under `-race`.
- Rust: `cargo fmt --check` clean; `cargo test --workspace` passes (7 new in `core/tests/members.rs`); `core.json` and
  `push.json` regenerate byte for byte; no new clippy warnings (those it gives are older).
- Dart: `dart analyze` clean; `dart test` 79 pass (26 live tests skipped).
- `web/`: `npm run check`, `npm test` (14 pass) and `npm run build`.
- The relay-run tests in Rust and Dart were run 15 and 6 times over without a failure.
- Not run: the live tests against a real relay (no relay here), and the docs' example check (`uplink-docs`).

## API changes to note

- A new chat event for a changed list: `{type: 'members'}` in JS, `MembersEvent` in Go and Dart, `ChatEvent::Members`
  in Rust. Code that matches every `ChatEvent` exhaustively (a Rust `match`, a Dart `switch` on the sealed class) needs a
  case for it; the CLI's is added.
- `Hub.joinRoom` (JS), `JoinWith` (Go), `join_with` (Rust), `joinWith` (Dart): join with extra fields and get the whole
  answer. `join` is unchanged and sends the same bytes.
- Rust's `Space` gains a public field, `members_only`, so a `Space { … }` literal needs it.
- Opening a members-only space from kept state: `members:` (JS, Dart), `WithMembers` (Go), `SpaceChat::open_with`
  (Rust). Invites: `SpaceChat.onInvite` / `readInvite` (JS), `OnInvite` / `ReadInvite` (Go), `SpaceChat::on_invite` /
  `read_invite` (Rust), `invitesFrom` / `readInvite` (Dart).

## What remains

- The relay's side, above.
- The Uplink app reads none of this yet: a members-only space opens only in the SDK.
- Lists over 20,000 members.

🤖 Generated with [Claude Code](https://claude.com/claude-code)
