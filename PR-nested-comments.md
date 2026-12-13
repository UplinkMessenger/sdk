# Ask 2: comments three levels deep, and reactions

The brief pointed at `CLAUDE.md` for the asks. No `CLAUDE.md` is in the repository or on any branch, so this follows the
brief the session was given. The plan comes first; what was built and tested is at the end.

## On the wire

A message keeps `th`, the **post** its thread hangs from, as it does now. A reply to a comment adds **`pa`**, the
comment or reply it answers. For an ordinary comment (depth 1) `pa` is left out, so those messages are the same bytes
as before.

| depth | what           | `th`      | `pa`          |
|-------|----------------|-----------|---------------|
| 0     | post           | —         | —             |
| 1     | comment        | post's id | —             |
| 2     | reply          | post's id | comment's id  |
| 3     | reply to reply | post's id | reply's id    |

**Why `th` stays the post:** a reader from before this change (the app, and every library at `main`) ignores `pa`. It
shows a reply as a plain comment on the right post, so the reply is flattened, not lost. If `th` named the parent
instead, an old reader would throw every reply away ("a thread hangs from a post"), and it would wait among the 1,000
early comments and keep real comments out.

`pa` is read the way `th` is. It must be 1 to 64 characters and not the message's own id; otherwise there is no `pa`.
A `pa` without a `th` is ignored, and a `pa` equal to `th` means no `pa`.

## Reading (every library)

- `THREAD_DEPTH_MOST = 3`, a named constant in each library (post = 0).
- A message's parent is `pa` if it has one, else `th`. Its depth is the parent's depth plus one. The depth is set when
  the message is taken and kept on the message (`depth`).
- A message is **dropped** in these cases:
  - Its parent is here at depth 3, so the message would be at depth 4.
  - Its parent hangs from a different post than its `th` names.
  - Its `pa` names a post (depth 0).
- A message whose parent isn't here yet, or is held by the automod, **waits** (`#waiting`). It waits under the
  parent's id, at every depth, with the same limit of 1,000. When any message at depth 0–2 is shown, its waiting
  children are taken again, and each is checked again as if it had just arrived.
- Permissions: depth 0 needs `chat`, depth 1–3 need `comment` (which `chat` covers), as now. So a comment-only member
  can reply at every depth.
- The automod looks at every depth, as now (`#consider`). A held reply's children wait. Approving the reply shows it
  and lets its children in.

## Writing

`send(text, { thread: id })` takes a post, a comment or a reply:

- `id` is a message here at depth 0–2: the new message is one deeper, with `th` its post and `pa = id` from depth 2.
- `id` is at depth 3: throws `too deep: replies nest 3 levels at most` before anything is said.
- `id` is not here: sent as a comment on it, as now.

Permission errors and automod errors stay word for word as they are (`blocked by the automod: …`,
`m.automod.action === 'hold'`).

## Read APIs

- `tree(postId)`: the post, then its comments and replies as nodes (`{ id, depth, message | null, children }`),
  oldest first by (`at`, `id`). The order is the same in every library.
- `children(id)`: the messages shown directly under a post, comment or reply, in the same order.
- `childCount(id)`: how many children `id` has. `replyCount(id)` counts all of its descendants.

## Deleting a parent

A deleted message that has replies stays as a placeholder (`message: null` in `tree`), and its replies stay under it.
A message with no replies goes away as now. Any library can do this alone; no packet changes. Placeholders with nothing
under them are left out of `tree`. A reply that arrives late for a placeholder is taken. At most `KEEP` placeholders
are kept.

The `deleted` event is unchanged. A UI that wants to show the placeholder checks `childCount(id) > 0`.

Another rule we considered, not built: the replies go with their parent. That loses other people's words when one
writer deletes their own comment. The owner can still delete each reply.

## Reactions

A new signed packet, `react`. It is kept by the hub and signed like `msg`, `edit`, `del` and `kick`:

```
{"t":"react","sg":"…","id":"<message id>","e":"<emoji>","on":true,"at":<ms>,"k":"<key>"}
```

- **One per person per emoji:** each (message, writer, emoji) holds the reaction with the greatest `at`. When two
  have the same `at`, the one whose packet text sorts last wins, so every library picks the same one. `on: false`
  removes a reaction and is kept, so an older "on" said again doesn't bring it back.
- Only signed reactions are taken. The writer must be allowed to `comment` (which `chat` covers) and not be banned.
  An `at` more than 5 minutes ahead of the reader's clock is dropped.
- The emoji, `e`, is 1 to 16 characters (Unicode scalar values), already trimmed, with no control or format
  characters. These format characters are allowed because emoji use them: U+200D (zero-width joiner), U+FE0F, and the
  tag characters U+E0020–U+E007F used in flags. Anything else isn't a reaction.
- A person has at most 20 emoji on one message. More are refused at the writer and dropped by readers. At most 50,000
  reactions are kept, and the oldest heard goes first.
- A reaction can arrive before its message, for example the hub's kept packets before a history. It is kept and
  counted once the message is here.
- History: after `hist` and `amoks`, the answerer sends **`reacts`**: the latest packet of each reaction on the messages
  handed on, 100 a packet. Each is read by its own signature, as `amoks` are. An older build passes over the kind.
- API: `react(id, emoji)`, `unreact(id, emoji)`, `reactions(id) → [{ emoji, count, by, mine }]`, ordered by count
  (most first), then by when the emoji was first used. Event: `{ type: 'reaction', id, from, emoji, on }`.

## Every library and the vectors

JS first, then Dart, Go and Rust follow the JS step by step, as the automod did. `vectors/threads.json` is new: a
space, a signed roster with a comment-only role, and signed packets fed in a set order. They include:

- a child before its parent
- a depth-4 reply
- a reply whose `pa` names a post
- a reply whose `th` doesn't match its parent's
- replies from a comment-only member at every depth
- a post from a comment-only member, which is refused
- reactions: added, said twice, removed, an old add said again, too many, and badly formed

It also gives the tree each library must build (ids, depths, order), the ids dropped, the counts, and the reaction
tallies. Each library feeds the packets to a chat through a hub of its own: a fake in JS and Dart, and the chat state
directly in Go and Rust.

Tests the brief asks for:

1. A three-level tree with the same order in JS and Dart. Both libraries, and Go and Rust too, compare against the same
   `vectors/threads.json`.
2. Depth 4: refused at `send` and dropped by readers, in the vectors and in each library's unit test.
3. A comment-only member replies at every depth, in the vectors and in the JS unit test through `send`.
4. An automod hold and approval on a depth-3 reply, in the JS and Dart unit tests: held, its child waits, approved,
   shown, then the child is shown.

## What this doesn't do

- Old readers (the app, libraries at `main`) show replies flattened under the post and ignore `react`. The app needs
  to read `pa` and `react` before it shows nested comments or reactions.
- As now, nobody remembers a deletion. A newcomer who never saw a deleted parent keeps its replies waiting, among the
  1,000 waiting, until the chat closes.
- Only `msg` and `edit` packets go in `hist`. Reactions go in `reacts`, so a relay that keeps only the newest packets
  may drop old reactions before a newcomer asks.

## What was built

Commits on `claude/nested-comments-ab656d`. Base is `main` at `73c2641`.

- **JS:** `js/src/chat.ts` and the new `js/test/threads.test.ts`, which runs on a relay held in memory.
- **Dart:** `dart/lib/src/chat.dart` and the new `dart/test/threads_test.dart`, which uses a fake `Hub`.
- **Go:** `go/chat.go` and the new `go/threads_test.go`, which drives the real `Send`, `Approve` and `React` through
  in-package hubs.
- **Rust:** `core/src/chat.rs` (with the new `mod thread_tests`), `core/src/lib.rs`, and the `reaction` event in
  `cli/src/main.rs`.
- **Vectors:** `vectors/threads.json` and the `vectors/threads.ts` that writes it.
- **Docs:** the `PROTOCOL.md` sections Threads and Reactions, the root README, and `vectors/README.md`.

### Test results

Run on 2026-12-13, against a local relay (`UPLINK_TEST_HUB`):

| Library | Command                                 | Result                 |
|---------|-----------------------------------------|------------------------|
| JS      | `npm test`, `tsc --noEmit`              | 79 pass, 1 skipped     |
| web     | `npm run check`, `npm test`             | 14 pass, unchanged     |
| Dart    | `dart analyze`, `dart test`             | 85 pass, 1 skipped     |
| Go      | `gofmt`, `go vet`, `go test`            | ok                     |
| Rust    | `cargo fmt --check`, `cargo test --workspace` | all pass         |

`vectors/core.json` is unchanged.

### Review notes

- **Rust refactor:** packet reading moved from `SpaceChat::read` into `State`, unchanged, so the vectors can drive it
  without a hub. This makes the diff in `core/src/chat.rs` large. The members-only and push-hint branches also change
  that file, so expect merge conflicts there.
- **Errors in each language's style:**
  - Dart throws `ArgumentError` or `StateError`.
  - Go wraps "no such message" and "not allowed" as `uplink: …`.
  - Rust uses `Error::NotAllowed` and `Error::Other`.
  - The wording otherwise matches JS.
- **`js/src`:** uses no Node module (`Array.from`, `codePointAt`, `Map` only), so it runs under Hermes.

### Merged with Ask 3 (push hints)

`main` took push hints (#2) after this branch began. Its `PR.md` is that PR's, so this one's moved to
`PR-nested-comments.md`. One thing the merge changed:

- **Who a reply wakes:** push hints wake the writer of the message a message answers. That was `replyTo ?? thread`, and
  `thread` is now always the post, so a reply under a comment would have woken the post's writer. It is now
  `replyTo ?? parent ?? thread` in all four libraries, each with a test. `vectors/push.json` is unchanged.

The Dart test's fake hub also gained the `info` that `send` now reads.
