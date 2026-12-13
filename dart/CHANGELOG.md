# Changelog

## Unreleased

- Push notifications that carry no words: `chat.registerPush`, `unregisterPush`, `unregisterAllPush`, a sealed hint
  sent with a leader's post or a reply, and `openHintBase64` and `hintShows` for the app's push handler
  (`PROTOCOL.md`, "Push"; `example/push.dart`). `HubInfo.push` says whether a relay sends them.

## 0.1.0

The first version on pub.dev.

- Spaces, their chat, roles and signed rosters, sealed end to end, as `PROTOCOL.md` at the top of the repository says.
- The automod: held messages, approvals that cover what a message says, and the owner's rules.
- Held to the vectors the Rust, TypeScript and Go libraries are held to.
