# @uplinkmessenger/uplink-sdk

Uplink for JavaScript and TypeScript: spaces, their chat and roles, sealed end to end. Runs in the browser, Node 22 or
later, Deno and Bun; elsewhere pass a `WebSocket` in (`Hub.connect(url, keys, device, { WebSocket })`).

For a ready-made [website chat widget](https://uplinkmessenger.com/docs/sdk/web/), use the two-line HTML embed.
For a custom interface or bot, install the TypeScript library and follow the [quickstart](https://uplinkmessenger.com/docs/sdk/#hello).

```sh
npm install @uplinkmessenger/uplink-sdk@0.1.0
```

This README also describes features in the source tree. Reactions, pins, push registration and members-only
creation require a [source build](https://uplinkmessenger.com/docs/sdk/install/#source).

Held byte for byte to the Uplink app and the Rust core by the repository's shared test vectors
(`../vectors/core.json`): the same keys, names, links, rooms, sealed packets and signatures, so a space made here opens
in the app and the other way round.

```ts
import { Keys, Space, Hub, SpaceChat } from '@uplinkmessenger/uplink-sdk';

const keys = Keys.fromHex(process.env.PLATFORM_KEY!);   // or Keys.generate(), then keep keys.scalarHex
const space = Space.fromLink(process.env.LOBBY_LINK!); // or Space.create('Lobby', keys)
const hub = await Hub.connect('wss://satellite.im/hub', keys, 'bot');
const chat = await SpaceChat.open(hub, space, 'Lobby bot');

chat.on((e) => {
  if (e.type === 'message') console.log(`${e.message.name}: ${e.message.text}`);
});
await chat.send('Welcome!');

// With the owner's key, you can also assign roles and moderate the room.
// chat.setRole(someoneId, 'moderator');
// chat.ban(spammerId);
```

A message, an edit, a deletion and a kick are signed by whoever says them, and `message.signed` says whether a
message was: its `from` is then the key that signed it, whatever the relay said. What is believed is in
[`PROTOCOL.md`](../PROTOCOL.md).

`Hub.connect` refuses `ws://` to another machine and a hub with only the older sign-in, which another hub could answer
as you: `{ allowInsecure: true }` and `{ allowV1: true }` take them. JSON that a roster or a message is read from goes
through `parse`, not `JSON.parse`, which can't tell `1.0` from `1`.

## What is in it

| | |
| --- | --- |
| `Keys`, `seal`, `open`, `derive`, `conversationKey`, `verify` | P-256 keys and an install's name, AES-256-GCM sealing, HMAC-SHA256 key making, ECDSA |
| `Space` | A space from its seed: link, rooms, tokens and key; `readOnlyRoom()` for a room only the owner and named admins post in |
| `Hub` | Signing in to a relay's hub; rooms, packets to a room or a person, reactions, presence, the directory |
| `Roster`, `Role` | A space's signed roles: who may write (or only comment, under posts), moderate, remove and ban |
| `SpaceChat` | A space's chat: messages, replies, threads, edits, deletions, typing, catching up, moderation |
| `automodCheck`, `automodCheckName`, `AutomodRules`, `SpaceAutomod`, `AutomodApproval` | The automod (`../automod/README.md`): a message shown, held or blocked; `chat.held`, `chat.approve`, `chat.setAutomod` |
| `PushKeys`, `openHint`, `hintShows`, `unregisterAllPush` | Push notifications that carry no words (`../PROTOCOL.md`, "Push"): `chat.registerPush`, `chat.unregisterPush`, `chat.pushKeys`; a hint goes with a leader's post or a reply. `PushKeys.toJSON` / `fromJson`: the keys a background handler keeps, again on a `pushKeys` event. React Native: `examples/react-native-push.ts` |
| `Embed`, `checkEmbed`, `embedFallback` | Cards in messages (`send(text, { embeds })`): title, facts, buttons, a link and the app's own data |
| `mayDeleteBy`, `mayHideBy`, `mayTimeoutBy`, `mayBanBy`, `TIMEOUT_FOREVER`, `verifyEvidence`, `Report` | Moderation (`../PROTOCOL.md`, "Moderation"): `chat.hide`, `chat.timeout`, `chat.kick`, `chat.ban`, `chat.report`, a `may*` check for each, `chat.messagesBy` |

## Tests

```sh
npm test                                             # the shared vectors and the unit tests
UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub npm test     # and against a relay of your own
```
