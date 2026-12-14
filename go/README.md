# uplink-go

Uplink for Go: spaces, their chat and roles, sealed end to end. Pure Go, one dependency
([coder/websocket](https://github.com/coder/websocket)); the cryptography is the standard library's.

Held byte for byte to the Uplink app and the Rust core by the repository's shared test vectors
(`../vectors/core.json`): the same keys, names, links, rooms, sealed packets and signatures, so a space made here opens
in the app and the other way round.

```sh
go get github.com/UplinkMessenger/uplink-sdk/go
```

```go
import uplink "github.com/UplinkMessenger/uplink-sdk/go"

keys, _ := uplink.KeysFromHex(os.Getenv("PLATFORM_KEY")) // or uplink.GenerateKeys(), then keep keys.ScalarHex()
space, _ := uplink.SpaceFromLink(os.Getenv("LOBBY_LINK")) // or uplink.CreateSpace("Lobby", keys)
hub, err := uplink.Connect(ctx, "wss://satellite.im/hub", keys, "bot")
if err != nil {
	return err
}
chat, err := uplink.OpenChat(ctx, hub, space, "Lobby bot")
if err != nil {
	return err
}

chat.On(func(e uplink.ChatEvent) {
	if m, ok := e.(uplink.MessageEvent); ok {
		fmt.Println(m.Message.Name+":", m.Message.Text)
	}
})
chat.Send("Welcome!")

// Moderation, enforced by every device from the owner's signed roster:
chat.SetRole(someoneID, "moderator")
chat.Ban(spammerID)
```

Listeners given to `On` run on the goroutine that hears the relay and must not block. To wait for something, start
waiting before you cause it:

```go
heard := chat.Expect(func(e uplink.ChatEvent) bool { _, ok := e.(uplink.MessageEvent); return ok })
chat.Send("anyone there?")
e, err := heard(ctx) // the first message after Expect, or ctx's error
```

## What is in it

| | |
| --- | --- |
| `Keys`, `Seal`, `Open`, `Derive`, `ConversationKey`, `Verify` | P-256 keys and an install's name, AES-256-GCM sealing, HMAC-SHA256 key making, ECDSA (RFC 6979) |
| `Space` | A space from its seed: link, rooms, tokens and key; `ReadOnlyRoom()` for a room only the owner and named admins post in |
| `Hub` | Signing in to a relay's hub (`wss://`, or `ws://` on this machine; `ConnectWith` for a hub with only the v1 sign-in or without TLS elsewhere); rooms, packets to a room or a person, reactions, presence, the directory |
| `Roster`, `Role` | A space's signed roles: who may write (or only comment, under posts), moderate, remove and ban |
| `SpaceChat` | A space's chat: messages, replies, threads, edits, deletions, typing, catching up, moderation |
| `SignPacket`, `OpenSigned` | The signed packets messages, edits, deletions and kicks go as (`../PROTOCOL.md`); `Message.Signed` says whether one was |
| `Embed`, `EmbedField`, `EmbedAction` | Cards in messages (`SendOptions.Embeds`): title, facts, buttons, a link and the app's own data |
| `MayDeleteBy`, `MayHideBy`, `MayTimeoutBy`, `MayBanBy`, `OpenReport`, `VerifyEvidence` | Moderation (`../PROTOCOL.md`, "Moderation"): who may act on whom; in `SpaceChat`, the `May…` checks, `Hide`, `Unhide`, `Reject`, `Timeout`, `EndTimeout`, `TimedOut`, `BanMember`, `Kick`, `Banned`, `SetReportKeys`, `Report`, `Reports`, `MessagesBy`, `KeepBannedOffList` |
| `AutomodCheck`, `AutomodCheckName`, `AutomodRules` | The automod (`../automod/README.md`): a message shown, held for a moderator or blocked, a name fit to show; in `SpaceChat`, `Held`, `Approve`, `SetAutomod`, signed beside the roster |
| `PushKeysOf`, `OpenHintBase64`, `HintShows`, `UnregisterAllPush` | Push notifications that carry no words (`../PROTOCOL.md`, "Push"): in `SpaceChat`, `RegisterPush`, `UnregisterPush`, `PushKeys`; a hint goes with a leader's post or a reply. `PushKeys.JSON` / `PushKeysFromJSON`: the keys a background handler keeps, again on a `PushKeysEvent` |
| `JSON`, `ParseJSON`, `Obj` | JSON as the app writes it (what is signed must match byte for byte), keeping the order of keys |

## Tests

```sh
go test ./...                                              # the shared vectors and the unit tests
UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub go test ./...      # and against a relay of your own
```

With a relay running, the live tests have two installs talk, a latecomer catch up (edits and all), a ban hold, the
automod block, hold and let through (the approval handed to a latecomer), and Go and the Rust core hear each other
(`cargo build --example chat` at the repository's root first).
