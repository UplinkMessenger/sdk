# Uplink live chat widget for websites

[Create a space in Uplink Admin](https://satellite.im/app/admin/). Keep the owner key private.
Replace `YOUR_SPACE_LINK` with the public space link and paste both lines inside your HTML body.
Anyone with the link can read the room. Use a separate private channel for sensitive support requests.

```html
<script src="https://satellite.im/sdk/uplink-chat-0.1.0-6ea9920f0f6c.js" integrity="sha384-Lv5C9dlB/m/qzWzAL5mV7DNvC/l9AbtV5fP68h1nVUih5QyTKKk7VKEUGgiD8aCz" crossorigin="anonymous" defer></script>
<uplink-chat space="YOUR_SPACE_LINK" mode="chat" theme="auto"></uplink-chat>
```

Visitors pick a name and can talk to each other from their browsers. Use `mode="live"` beside a livestream
or `mode="feed"` for posts with comments. Set writing permissions in Admin. No npm installation is needed.
[Configure the widget](https://uplinkmessenger.com/docs/sdk/web/) or try the [HTML, React and Next.js examples](../examples/website-chat/).

Keep the versioned script URL and its integrity hash together. To upgrade, copy both again from the guide.

Each visitor's browser makes a key the first time and keeps it in this site's storage, so they come back as the same
person. They pick a name before they first write. People in the Uplink app who have the link are in the same chat.

The space's roster, who owns it and who may moderate, is kept in this site's storage too. So a visitor who comes back
knows the owner's newest one from the start, and an admin the owner has removed can't pass off an old one to them. A
**first-time visitor** (or one whose storage was cleared) has nothing to hold it against: until they hear the owner's
roster, somebody who was once an admin can still show them one that says they are. To that visitor they then look like an
admin and can hide messages, shut that visitor out or change what the automod holds. They can't write as the owner. It
ends when the owner's roster is heard, which the relay hands out while it is among the space's newest packets: in a busy
space, open the dashboard now and then, which says it again.

Uplink's app and Uplink Admin don't sign their deletions yet, so the chat takes the relay's word that the owner or a
moderator sent one. A dishonest relay could use that to hide visitors' messages from the people reading through it, also
ones already on the screen. It can't change what anyone wrote, write in their name, or hide what the owner, the admins and
the moderators signed here. In a feed, give whoever posts a role of rank 20 or more, or one that may manage messages, and
their signed posts are out of its reach too.

The link is in the page, so anyone who can read the page can read the chat. That is what a site's chat is for; for
anything private, use a space whose link you don't publish.

The page is trusted with its visitors' chat. Every script on it runs beside the chat and can write as the visitor, read
what they read, and reach the key this site's storage keeps for them; nothing in the chat can stop that. So put it on
pages whose scripts you trust (a `Content-Security-Policy` helps), hand in only keys made for this site's chat, never
somebody's Uplink account key, and treat an XSS hole in the site as one in its visitors' chat identities too. A key can be
handed in (`chat.keys = …`) but the element doesn't give it back.

## Attributes

| Attribute | |
| --- | --- |
| `space` | The space's link. Required. |
| `name` | A name to write under, for a page that knows who its visitor is. Leaves out the step where they pick one. |
| `hub` | A relay's hub (`wss://…/hub`), where it isn't the one the link names or Uplink's own. |
| `mode` | `chat` (the default); `feed`: each message a post with its comments a click away; or `live`: one line a message, as beside a stream. |
| `theme` | `auto` (the default: as the visitor's system), `dark` or `light`. |
| `header` | `off` leaves out the bar with the space's name, who is here and "Open in Uplink". |

Give the element a height (`uplink-chat { height: 520px }`); it fills it.

## Threads and feeds

A message's thread opens over the list, with a way back, in every mode but `live`. In `chat` it is "Reply in thread"
under a message; in `feed` every message is a post and its thread is its comments.

The space's roles say who writes where. Send messages (`chat`) writes anywhere; `comment` writes only in a thread,
under someone else's post. So a feed where leaders post and everyone else comments is a roster whose newcomers have
`comment` and whose leaders have a role with `chat` (Member and up). The dashboard sets this up as "Leaders post,
everyone comments", and someone who may only comment sees "Open a post's comments to join in" in place of the box.

```html
<uplink-chat space="https://satellite.im/join/#…" mode="feed"></uplink-chat>
<uplink-chat space="https://satellite.im/join/#…"></uplink-chat>   <!-- another space: the room anyone writes in -->
```

```js
await chat.send('In with you.', { thread: post.id });   // a comment under a post
```

## In script

```js
const chat = document.querySelector('uplink-chat');
chat.addEventListener('uplink-ready', () => console.log('Connected'));
chat.addEventListener('uplink-message', (e) => console.log(e.detail.message.name, e.detail.message.text));
chat.addEventListener('uplink-error', (e) => console.warn(e.detail.error));

// Your own accounts: hand in the key the visitor should write as (a Keys or 64 hex digits) before or after `space`.
chat.keys = UplinkChat.Keys.fromHex(keyFromYourServer);

await chat.send('hello');   // writes as the visitor
chat.chat;                  // the library's SpaceChat, for everything else it can do
chat.reconnect();
```

For a bundler, build from source and import `dist/uplink-chat.mjs` from that build. It defines the element and exports `UplinkChat` and `Keys`. The widget has no public npm release.

## Cards

Messages can carry cards (a title, facts, buttons, a colour, a link and your app's own data; see the libraries'
`Embed`). The chat draws them, and a click on a card or one of its buttons fires `uplink-embed`. Where the page lets it
be, the card's or button's `https://` link opens in a new tab; `preventDefault()` keeps it shut, so an app that has the
chat inside it opens the thing itself:

```js
chat.addEventListener('uplink-embed', (e) => {
  const { embed, action, link, message, index } = e.detail;   // action: the button, or null for the card itself
  if (embed.kind === 'trade') {
    e.preventDefault();
    openTrade(embed.data.trade, action?.id);                  // your screen, in place
  }
});

// Write one (as the visitor, or a bot with the library):
await chat.send('New position', {
  embeds: [{ kind: 'trade', title: 'Long BTC-PERP', fields: [{ name: 'Entry', value: '64,200' }],
             actions: [{ label: 'Open trade', id: 'open' }], data: { trade: 42 } }],
});

// Draw your own: a Node in the card's place, or null to leave it to the chat. Clicks in it are yours.
chat.renderEmbed = (embed, message, index) => (embed.kind === 'trade' ? myTradeCard(embed.data) : null);
```

A card's link shows its host, and so does a button that opens one: the words are whoever wrote the card's, the host is
where the click goes.

Cards take the element's colours, with the card's own colour down its edge where it gives one.

## Look

Uplink's own look, light or dark. Every colour, the corners and the font can be set on the element:

```css
uplink-chat {
  --uplink-bg: #fff; --uplink-panel: #f5f5f2; --uplink-panel-2: #ecece8; --uplink-mist: rgba(5,5,7,.05);
  --uplink-ink: #050507; --uplink-ink-2: rgba(5,5,7,.74); --uplink-ink-3: rgba(5,5,7,.52);
  --uplink-line: rgba(5,5,7,.13); --uplink-line-2: rgba(5,5,7,.24);
  --uplink-accent: #050507; --uplink-on-accent: #fff; --uplink-danger: #c8372c;
  --uplink-radius: 10px; --uplink-radius-sm: 6px; --uplink-font: system-ui, sans-serif;
}
```

Role colours set in the space show on names, and owners, admins and moderators carry a tag. On a message its writer
didn't sign, as the app's aren't yet, the tag reads "Owner · unverified": who wrote it is then the relay's word.

## The dashboard

`dist/admin/` is a static page: host it anywhere, or use [Uplink Admin](https://satellite.im/app/admin/).
It makes a space (and the key that owns it), gives the two lines for a site, and with the owner's or an admin's key:

- who may write: everyone; leaders post and everyone comments (newcomers write only in a post's comments); or only
  people given a role (newcomers read along);
- people here, with a role, or who wrote lately: give roles, remove, ban, and mute in calls for a space with calls;
- the banned, to unban;
- writing as the team;
- the newest messages, to delete for everyone;
- the automod: its level, whether unfit names are hidden, and the space's own blocked and held words;
- what the automod held for review, with why: let it through for everyone, or remove it.

Its page has a `Content-Security-Policy` of its own: only its own script and style run, and it connects to relays alone.
Where you host it, send `Content-Security-Policy: frame-ancestors 'none'` as a header too (a page can't say that one for
itself), so no other site can lay it under its own buttons.

The key is held in the tab's memory while it is open and is never sent anywhere: the page has no server. Keep the
owner's key somewhere safe. Nobody can get it back, and whoever has it owns the space.

## Building and testing

```sh
npm install
npm run build        # dist/uplink-chat-<version>-<hash>.js (script tag, pinned), dist/uplink-chat.js, dist/uplink-chat.mjs (bundlers),
                     # dist/integrity.json (the pinned file's name and hash), dist/admin/
npm run check        # types
npm test             # the parts without a browser
UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub npm run test:browser
```

Hosting `dist/` for other sites: send `Access-Control-Allow-Origin: *` for the scripts (a browser checks the hash of
another site's script only where it may read it, and refuses to run it otherwise), and keep the older
`uplink-chat-<version>-<hash>.js` files when you put up a new build, since pages go on naming them.

The browser test serves this folder, drives the dashboard, two visitors, a card's clicks and a feed's comments in Chrome (set `CHROME` where it isn't in
the usual place) against a relay of your own, and skips without one. `demo/index.html?space=<link>&hub=<hub>` shows two
chats side by side for trying things by hand (`&mode=feed` lays the first out as a feed).
