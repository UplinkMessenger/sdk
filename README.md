[![Uplink Chat SDK · View the latest CI results](https://raw.githubusercontent.com/UplinkMessenger/Uplink/project-status/sdk.svg)](https://uplinkmessenger.com/tests/?repo=sdk)

[![SDK CI](https://uplinkmessenger.com/ci-badges/sdk.svg)](https://github.com/UplinkMessenger/sdk/actions/workflows/test.yml?query=branch%3Amain)

Add chat to a website, build a bot or write your own client in TypeScript, Rust, Go or Dart.

**[SDK docs](https://uplinkmessenger.com/docs/sdk/)  ·  [Install a client](https://uplinkmessenger.com/docs/sdk/install/)  ·  [API reference](https://uplinkmessenger.com/docs/sdk/reference/)**

[Prepare and review premium usernames in bulk](js/README.md#register-premium-usernames-from-a-local-script) with a local TypeScript script and the Uplink Wallet. Requires matching source builds.

### Add chat to your website

[Create a space](https://satellite.im/app/admin/), then replace `YOUR_SPACE_LINK` with the public link. Anyone with the link can read the room. **Keep the owner key private.**

```html
<script src="https://satellite.im/sdk/uplink-chat-0.1.0-6ea9920f0f6c.js" integrity="sha384-Lv5C9dlB/m/qzWzAL5mV7DNvC/l9AbtV5fP68h1nVUih5QyTKKk7VKEUGgiD8aCz" crossorigin="anonymous" defer></script>
<uplink-chat space="YOUR_SPACE_LINK" mode="chat" theme="auto"></uplink-chat>
```

[Configure the widget](https://uplinkmessenger.com/docs/sdk/web/) · [Try an example](examples/) · [Source guide](GUIDE.md) · [Protocol](PROTOCOL.md)
