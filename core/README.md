# uplink-core

[Uplink](https://uplinkmessenger.com/)'s protocol in Rust: an install's keys and name, signing in to a relay's hub, and spaces
with their chat, roles and automod, all sealed end to end. The relay carries bytes it cannot read.

It is the reference the TypeScript, Go and Dart libraries are held to, by shared test vectors.

```sh
cargo add uplink-core
cargo add tokio --features full
```

```rust,no_run
use uplink_core::{Error, Hub, Keys, Space, SpaceChat};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let keys = Keys::generate(); // your platform's key: keep it safe
    let space = Space::create("Lobby", Some(&keys)); // you own it: your signed roster decides who may write
    let hub = Hub::connect("wss://satellite.im/hub", keys, "bot").await?;
    let chat = SpaceChat::open(&hub, space.clone(), "Lobby bot").await?;
    chat.send("Welcome!").await?;
    println!("{}", space.link()); // anyone opens this in the app or a browser to join
    Ok(())
}
```

A space's link is also its key: whoever has it can read the space.

## More

- [The guide and reference](https://uplinkmessenger.com/docs/sdk/), with every example in each language
- [What a space's chat believes](https://github.com/UplinkMessenger/uplink-sdk/blob/main/PROTOCOL.md): who may say what,
  and how it is checked
- [`uplink-cli`](https://crates.io/crates/uplink-cli), the command line built on this library

Early work: until 1.0, a new minor version may change the API.

MIT licensed.
