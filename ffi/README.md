# uplink-ffi: Uplink for game engines, in C

One library, built from this crate over `uplink-core`, that the Unity package (`UplinkMessenger/uplink-unity`) and the
Unreal plugin (`UplinkMessenger/uplink-unreal`) call. Its interface is [`include/uplink.h`](include/uplink.h): read the
header first, it says how every call behaves.

- A client is one key on one hub. It connects, joins or makes spaces, sends and edits and deletes messages, sees the
  automod's holds, lists members, mutes, blocks and bans, and comes into a space's call.
- Nothing calls back into the game. The game calls `uplink_poll` in a loop once a frame on its main thread and gets
  what happened as `uplink_event`s.
- Opaque handles, UTF-8 strings, `uplink_result` codes and `uplink_last_error`.
- Sound is float PCM, mono, at the engine's rate, one stream per speaker so the engine can place each voice in 3D.

## Building

```sh
cargo build -p uplink-ffi --release
```

gives, in `target/release/`:

| Platform | File | Engines take it from |
|---|---|---|
| Windows (x64, MSVC) | `uplink.dll` (+ `uplink.dll.lib`, `uplink.pdb`) | Unity `Plugins/Windows/x86_64/`, Unreal `Source/ThirdParty/Uplink/Win64/` |
| macOS | `libuplink.dylib` | Unity `Plugins/macOS/`, Unreal `Source/ThirdParty/Uplink/Mac/` |
| Linux | `libuplink.so` | Unity `Plugins/Linux/x86_64/`, Unreal `Source/ThirdParty/Uplink/Linux/` |
| iOS | `libuplink.a` (`--target aarch64-apple-ios`) | Unity `Plugins/iOS/` (P/Invoke `__Internal`), Unreal `Source/ThirdParty/Uplink/IOS/` |
| Android | `libuplink.so` (`--target aarch64-linux-android`, with the NDK's linker) | Unity `Plugins/Android/arm64-v8a/`, Unreal `Source/ThirdParty/Uplink/Android/arm64-v8a/` |

On Windows that needs Rust (rustup, the `x86_64-pc-windows-msvc` toolchain, its default) and the Visual Studio Build
Tools' C++ workload, which `ring` (TLS) compiles with. Nothing has been built for Windows yet.

`examples/smoke.c` drives two clients on one hub without an engine:

```sh
cargo build -p uplink-ffi
cc ffi/examples/smoke.c -Iffi/include -Ltarget/debug -luplink -o target/smoke
target/smoke ws://127.0.0.1:8811/hub
```

It passed on a Mac against a local relay (2026-12-12): both connect, A makes a voice space, B joins it by its link,
each hears the other's message, A lists B, both come into the call and see each other's `me`, A's loopback plays back
a tone pushed at 44.1 kHz as 48 kHz, and A's talking flag goes on and off.

## What is real and what is stubbed

**Real** (over `uplink-core`, the same code as the Rust SDK):

- keys, signing in to a hub, spaces made or joined by link, the chat (send, reply, edit, delete, typing, catching up),
  every message signed and checked;
- the automod as the core runs it: `HELD` events with category, severity and the word found, a send the automod blocks
  coming back as `SEND_FAILED` with the category, `uplink_may_review` and `uplink_approve` for moderators;
- members (who said they are here and who is in the call, with their roles), mute for everyone and ban through the
  roster, a local block (messages, edits, typing and sound) and a local mute;
- coming into a space's call: its room on the hub, who else is in it, the `me` each says (name, muted), `moved` when the
  same key comes in elsewhere, the roster held to (banned leave, muted for everyone or a role that may not speak is
  silenced, this client's own mute locked).

**Stubbed** (voice's sound): WebRTC and Opus are not in the Rust core, so

- no sound is sent or received: the microphone given to `uplink_call_push_microphone` is measured (talking flag, push
  to talk, level) and dropped;
- `uplink_call_pull_speaker` answers silence for everyone else, and `uplink_call_talking` / `speaker_level` say
  nothing of them;
- offers, answers and ways to connect from the app's people are passed over: in the app, a game player in the call
  shows as connecting and then stuck;
- the relay's TURN server (`ice` in the hub's answer to a join) isn't asked for.

`uplink_call_set_loopback` plays one's own microphone back as a speaker under one's own id, so an engine's capture,
playback and 3D placement can be tried before real sound comes.

What real sound needs, in the order to build it: WebRTC in Rust (`webrtc-rs`, or `libwebrtc` through a C++ shim) with
Opus at a constant 128 kbps as `PROTOCOL.md` says, the offer rules there (who offers, crossing offers, mending), the
relay's TURN server only (no address of one's own unless direct is asked), and each connection's decoded sound into
the speaker's ring that `uplink_call_pull_speaker` reads. The header doesn't change for it.

## Not here yet

- Reconnecting by itself: after `DISCONNECTED`, call `uplink_connect` again and join the spaces again.
- A space made here names no relay in its link; a link from another relay is joined on the hub the client is connected to.
- Threads, cards (embeds), files, the automod's rules being set, roles being assigned: the core has them; the engines
  didn't need them yet.
- Big lobbies (a forwarding server for voice) and consoles.

MIT.
