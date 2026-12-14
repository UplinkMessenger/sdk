# Test vectors

`core.json` holds what every Uplink library must reproduce byte for byte, from fixed inputs: keys and names, the
conversation key, a derived key, a signature, the hub's sign-in messages, a space's link, rooms, tokens and key, a
sealed packet, a signed roster, signed packets and rosters of form 2 ([PROTOCOL.md](../PROTOCOL.md)). Its `reads` part is
JSON text with whether it is read: what is a roster, a message or a card's link to every library, and what is not JSON.

- Written by the Rust core: `cargo run -q --example vectors > vectors/core.json`.
- Checked with the Uplink app's own code (`test/sdk_vectors_test.dart` in the app): its first parts agree,
  signatures included (both sign deterministically, RFC 6979). `signed_packets`, `rosters_v2` and `reads` are newer than
  the app's code: it has yet to follow them.
- Every language's library has a test that reads this file.

`refuse.json` holds what every library must refuse: private keys that are not 64 hex digits or not a number on the
curve, points that are not a compressed point on the curve, signatures and sealed packets that are bent, cut or of the
wrong length. Every language's library has a test that reads it (`refuse` in each test folder).

Its `signed` part is signed packets to refuse, `role_reads` roles with whether they are read, and `roster_order` signed
rosters with which takes another's place (an admin who was removed or banned and signs on doesn't come back, nor does
another admin bring them back).

`members.json` holds members-only spaces ([PROTOCOL.md](../PROTOCOL.md), "Members-only spaces"): the room bound to its
owner, a member list's entries, digest, signed bytes and signature, a key box and the key it is sealed with, a frame, an
invite's key, the epochs each history policy owes, which list takes another's place (`order`), and what is read as a
list (`reads`). Written by the TypeScript library: `node scripts/members-vectors.ts > ../vectors/members.json` in `js/`.
Every language's library has a test that reads it.

`push.json` holds what every library's pushes must do (`PROTOCOL.md`, "Push"): the push keys and reply buckets made
from a space's key, hints each library seals byte for byte (signatures are deterministic) and the frames that carry
them, which hints open, which a device shows by the roster it holds, and the frames that register a device. Written by
the Rust core: `cargo run -q --example push_vectors > vectors/push.json`.

`threads.json` holds comments three levels deep and reactions ([PROTOCOL.md](../PROTOCOL.md), Threads and Reactions):
signed packets a reader hears in order, and the tree, the counts and the reactions it must then hold, the same in
every library. Written by `node vectors/threads.ts > vectors/threads.json` (every key fixed, so it comes out the same).

`pins.json` holds pinned messages and comments turned off ([PROTOCOL.md](../PROTOCOL.md), Pinned messages and Comments
turned off): signed packets a reader hears in order, with checks after some of them of the pins, the comments shown and
hidden, and whether each post's comments are open, by the roster held then. Written by
`node vectors/pins.ts > vectors/pins.json`.

`groups.json` holds groups and channels, and group profiles ([PROTOCOL.md](../PROTOCOL.md), Groups and channels, Group
profiles): what is made from a group's seed for it and its channels (members-only too), signed packets a reader hears
in the group's room and its channels' in order, with checks of the channels, the profile and what each channel shows,
and profile packets read alone. Written by `node vectors/groups.ts > vectors/groups.json`.

`moderation.json` holds moderation ([PROTOCOL.md](../PROTOCOL.md), Moderation): signed `hide`, `tmo`, `ban` and `rkeys`
packets a reader hears in order with the messages they act on, and what it then shows, holds for review, takes as banned
and sends reports to, by the roster held then; who may do what to whom (`may`); evidence that checks out and evidence
that doesn't; and a sealed report with what it opens to. Written by `node vectors/moderation.ts > vectors/moderation.json`.
