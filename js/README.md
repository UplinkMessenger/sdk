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

## Register premium usernames from a local script

Use the current SDK source with a matching build of Uplink. The published 0.1.0 client predates this feature. Open Uplink, sign in, unlock the app and enable its local API in Settings → API. Leave network access off. Supply the full local API token to your trusted process as `UPLINK_API_TOKEN`. Keep it out of websites, source files, command history and logs. This token also grants other app API operations.

Run these commands from `js/` after installing the locked dependencies. The first example checks names and quotes a total without reserving anything. The second opens Wallet for review.

```sh
npm run build
node examples/register-usernames.mjs maya luna
node examples/register-usernames.mjs --review maya luna
```

The [example](examples/register-usernames.mjs) uses the following flow.

```ts
import { UsernameRegistrations } from '@uplinkmessenger/uplink-sdk';

const client = new UsernameRegistrations(process.env.UPLINK_API_TOKEN!);
const plan = await client.prepare(['@Maya', 'maya', 'luna']);
console.log(plan.names, plan.totalWei);  // Deduplicated. Gas is separate.
const request = await client.register(plan.names);
const progress = await client.progress(request.ticket);
console.table(progress.states);
```

The client connects only to 127.0.0.1. Pass a second argument for a custom port (default 8765). Use 1–32 names per request. The app rejects a list containing a protected or malformed entry. A review opens on the signed-in device. The person chooses the wallet and starts the availability checks, then approves each mint separately for 1 MON plus gas. Connecting the username to a profile requires a second approval. All ordinary eligibility, hold and rate limits apply.

Poll the returned ticket while the review is open. Only `registered` confirms a new mint. `ready` means available to review. A `pending` transaction can still settle after the screen closes. Stop if the request closes or becomes unavailable. Never resubmit automatically. Tickets expire after at most one hour or when a later request replaces them. See [Uplink's integration guide](https://github.com/UplinkMessenger/Uplink/blob/main/docs/plugin-guides/username-marketplace.md#bulk-registration) for the full state list.
