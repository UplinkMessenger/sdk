# Kept push keys: a background push handler opens hints in members-only spaces too

In a members-only space, a chat's push keys come from the newest epoch key, not the space's key. An app's background
push handler had no way to keep them, so it could not open hints there:

- `js/examples/react-native-push.ts` kept `chat.space.key` and rebuilt `PushKeys.of(space.key)` in
  `handleBackgroundPush`. In a members-only space that scope never matches a push, so every background push was dropped
  without a word. It also kept the whole space key, which opens every message, where only the push names were needed.
- `dart/example/push.dart`'s `HeldForPushes` kept `PushKeys` objects in memory, which a background isolate can't read.
  It refreshed on roster events only, not when the epoch key turned.
- `PushKeys` could only be made from the key itself, in every library.

This PR gives `PushKeys` a saved form, adds an event for when a space's push keys change, and fixes both examples.
Spaces that aren't members-only behave exactly as before. `chat.send` and its errors are unchanged, and so are
`PushKeys.of`, `pushKeys` and `registerPush`.

## The saved form

```json
{"v":1,"s":"<scope, 32 hex>","t":"<token, 64 hex>","h":"<hint key, 64 hex>","r":"<reply key, 64 hex>"}
```

The keys come in exactly that order, and all hex is lowercase. Reading is strict. The value must be an object with
exactly these five fields, `v` must be the number 1, and the hex fields must have the right lengths. Anything else is
refused, never read in part.

| | Save | Read (refused →) |
|---|---|---|
| JavaScript | `keys.toJSON()` (so `JSON.stringify(keys)`), typed `KeptPushKeys` | `PushKeys.fromJson(parsed)` → `null` |
| Rust | `keys.to_json()` → `serde_json::Value` | `PushKeys::from_json(&Value)` → `None` |
| Go | `keys.JSON()` → `Obj` (write it with `JSON(…)`) | `PushKeysFromJSON(any)` → `(PushKeys, false)` |
| Dart | `keys.toJson()` → `Map<String, Object?>` | `PushKeys.fromJson(Object?)` → `null` |

Each read fails the way that library's other `fromJson` functions do. Go returns `(value, bool)`, like `RoleFromJSON`
and `EmbedFromJSON`, because `PushKeys` is a value type there.

The saved form holds no key that opens a message. The hint key opens only hints, and the token only registers and
hints. Apps keep this **in place of the space key**, but it is still a secret, so it belongs in the device's secure
store (Keychain, Keystore). `PROTOCOL.md` ("Push" → "Keys" → "Kept keys") says so, and so does each library's doc
comment.

## The event

| | Event |
|---|---|
| JavaScript | `{ type: 'pushKeys'; keys: PushKeys }` |
| Rust | `ChatEvent::PushKeys(PushKeys)` |
| Go | `PushKeysEvent{Keys PushKeys}` |
| Dart | `PushKeysEvent(keys)` |

A chat sends this event whenever the scope of its push keys differs from the last scope it reported. That happens when
it takes a newer epoch key from a box, or makes one: adding the first members, removing someone, or rotating. The chat
tracks the last scope whether or not the device registered. It is set when the chat opens, and nothing is sent then.

Spaces that aren't members-only never send it. Channels of a members-only group follow the group's key and send it
too. JavaScript and Dart now also re-follow the push key of the group's open channels when the group itself makes a new
key. Before, those channels only followed it when keys were taken.

The owner's own chat sends the event twice in the usual flow: once when it makes the first epoch key along with the
first members, and once at each turn after that.

> **Rust: a breaking change for exhaustive matches.** `ChatEvent` isn't `#[non_exhaustive]`, so the new variant breaks
> any `match` on it that has no `_` arm. The CLI's `event_json` now prints it as `{"type":"pushKeys","scope":…}`. It
> prints the scope only, because the keys are the app's to keep. PR #3 made the same change for `Members`.

## The examples

- **React Native** (`js/examples/react-native-push.ts`):
  - `PushState.spaces[scope]` is now `{ room, keys: KeptPushKeys, roster }`. It no longer keeps `key`.
  - `pushStateOf(chat, state)` saves `chat.pushKeys.toJSON()`. It replaces the entry saved from the same chat room, so
    the old scope's entry is dropped after a turn.
  - The new `keepPushState(chat, load, save)` calls it at open and on `roster`, `pushKeys` and `members` events. It
    drops the space when the install is removed, and saves one at a time, in order.
  - `handleBackgroundPush` rebuilds the keys with `PushKeys.fromJson`. It drops a push whose scope isn't the kept
    keys' scope.
- **Flutter** (`dart/example/push.dart`):
  - `HeldForPushes` keeps JSON as `{scope: {room, keys, roster}}`, which the app writes to secure storage as text.
  - It refreshes at open and on `RosterEvent`, `MembersEvent` and `PushKeysEvent`, replacing the entry by room.
  - The background handler reads the text back with `HeldForPushes.read` and `PushKeys.fromJson`. No objects are held
    across isolates.

## Vectors

`vectors/push.json` has a new `kept` case, written by `cargo run -q --locked -p uplink-core --example push_vectors` as
before. It holds:

- `json`: the saved form of the existing vector's key.
- `text`: the same form written out byte for byte. JavaScript, Go and Dart each check that their output matches it.
- `refused`: eleven malformed forms that every library must refuse:
  - not an object;
  - version 2, version as text, and no version;
  - no reply key;
  - a scope 15 bytes long, and a scope in capitals;
  - a token 33 bytes long;
  - a hint key that isn't hex, and a reply key that is a number;
  - an extra field (the space's key).

The generator asserts all of this itself. `core.json` is unchanged.

## Tests

Every library adds the same tests:

- The vector case: the round trip and every refusal.
- A members-only test on the in-process relay:
  - Alice, who never registered, gets no event when her chat opens.
  - The owner removes Bob, so the epoch turns. Alice gets exactly one event, with her chat's new keys and a new scope.
  - Keys rebuilt from the saved JSON text open the hint of a post sent after the turn.
  - Keys saved before the turn don't open it.

## Also

The error for opening a channel directly in JavaScript named `group.channel(id)`, which doesn't exist. All four
libraries now say `a channel is opened from its group's chat: group.openChannel(id)`, using their own spelling of the
call (`group.OpenChannel(id)` in Go, `group.open_channel(id)` in Rust).
