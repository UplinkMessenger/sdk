# Add live chat to a website

Each example loads the same pinned web component. For a copyable two-line embed, [configure the widget](https://uplinkmessenger.com/docs/sdk/web/). HTML alone needs no npm install.

1. [Create a space in Uplink Admin](https://satellite.im/app/admin/). Keep the owner key private. Anyone with the public space link can read the room, so use a test space and sample messages.
2. For plain HTML, run `python3 -m http.server 8000 --bind 127.0.0.1 --directory public` from this folder and open [the chat room](http://127.0.0.1:8000/html.html).
3. To run all three examples together, use Node 22 or newer in this folder.

```sh
npm ci
npm run dev
```

| Example | Local page | Implementation |
| --- | --- | --- |
| Shared room | [HTML](http://127.0.0.1:3000/html.html) | [Set the space attribute](public/html.html) |
| Posts with comments | [React 19.3.1](http://127.0.0.1:3000/react.html) | [Load the script](public/react.html) and [render a feed](react.jsx) |
| Livestream chat | [Next.js 16.5.3](http://127.0.0.1:3000/) | [Load with next/script](app/page.jsx) |

Open the same example in two separate browser profiles. Paste the same public space link in each, click **Open chat**, choose different names and send messages. Each visitor should see the other's message. The two React examples share [Room.jsx](Room.jsx). For a production page you can pass your public link directly to the component.

The mode controls presentation. To restrict announcements to leaders while letting readers comment, [set the writing permissions in Admin](https://uplinkmessenger.com/docs/sdk/dashboard/#write). Use an open test room for the two-way test.

## Check the examples

With Chrome installed, run [a local relay](https://uplinkmessenger.com/docs/sdk/install/#relay) and install the browser tools with `npm ci --prefix ../../web`. Then run:

```sh
npm run build
UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub npm test
```

The tests load the published script with integrity checking and send messages only to the local relay.
