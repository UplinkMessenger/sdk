# uplink-cli

`uplink`: make an [Uplink](https://uplinkmessenger.com/) space for your platform (its global chat, say), and run it from a
terminal or a server. Everything said is sealed end to end.

```sh
cargo install uplink-cli
```

```sh
uplink new "Acme Lobby"        # a key and a space it owns: keep the two lines it prints
uplink tail                    # the chat as JSON lines, what is held and then what comes
uplink send "Welcome!"
uplink role <id> moderator     # and admin, member, ban, unban, remove, mute, unmute, delete
uplink keep                    # stay in the room, so whoever comes is handed the history and the roster
```

The space and its owner's key come from `UPLINK_SPACE` and `UPLINK_KEY`, or `--space` and `--key-file`. The relay comes
from `UPLINK_HUB` or `--hub`, else the one the link names, else Uplink's own. `uplink help` lists every command.

Keep the owner's key off shared machines: whoever has it runs the space. The space's link is also its key, so whoever
has it can read the space.

[The guide](https://uplinkmessenger.com/docs/sdk/cli/) · built on [`uplink-core`](https://crates.io/crates/uplink-core) ·
MIT licensed.
