# Add a welcome bot to a website or game lobby

Use Node 22.18 or newer and a test space where newcomers can post. [Create the room in Admin](https://satellite.im/app/admin/) and open the [website widget](https://uplinkmessenger.com/docs/sdk/web/) with the same public link. Anyone with that link can read the room.

```sh
npm ci
UPLINK_SPACE='YOUR_SPACE_LINK' npm start
```

Replace the placeholder inside the quotes. Join from another browser and type `!rules`. Expect a greeting and a reply with a clickable guidelines card. [The example](welcome.ts) uses the released TypeScript SDK 0.1.0. It generates a fresh bot identity on startup, so it needs no owner key. Stopping it with Ctrl+C clears its list of greeted visitors.

This example targets a small test lobby. Before using it in a busy room, add rate limits, reconnection and a persistent bot identity. See [roles and moderation](https://uplinkmessenger.com/docs/sdk/moderation/).

To test locally, [run a local relay](https://uplinkmessenger.com/docs/sdk/install/#relay) and use `UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub npm test`. To connect the bot to that relay manually, set `UPLINK_HUB` to the same WebSocket URL when starting it.
