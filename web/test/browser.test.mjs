// The chat and the dashboard in a real browser, against a relay of your own:
//   UPLINK_TEST_HUB=ws://127.0.0.1:8787/hub npm run test:browser
// It needs Chrome or Chromium (CHROME=<path> where it isn't in the usual place) and skips without one or without a hub.
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { extname, join, normalize } from 'node:path';
import { after, before, test } from 'node:test';
import { fileURLToPath } from 'node:url';

const HUB = process.env.UPLINK_TEST_HUB;
const CHROME = [
  process.env.CHROME,
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/Applications/Chromium.app/Contents/MacOS/Chromium',
  '/usr/bin/google-chrome',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
].find((p) => p && existsSync(p));
const skip = !HUB ? 'UPLINK_TEST_HUB is not set' : !CHROME ? 'no Chrome found (set CHROME)' : false;

const root = fileURLToPath(new URL('..', import.meta.url));
const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.mjs': 'text/javascript', '.css': 'text/css' };
let server;
let base;
let browser;

before(async () => {
  if (skip) return;
  server = createServer(async (req, res) => {
    const path = normalize(decodeURIComponent(new URL(req.url, 'http://x').pathname)).replace(/^(\.\.[/\\])+/, '');
    try {
      const body = await readFile(join(root, path));
      res.writeHead(200, { 'content-type': TYPES[extname(path)] ?? 'application/octet-stream', 'access-control-allow-origin': '*' });
      res.end(body);
    } catch {
      res.writeHead(404).end();
    }
  });
  await new Promise((ok) => server.listen(0, '127.0.0.1', ok));
  base = `http://127.0.0.1:${server.address().port}`;
  const { chromium } = await import('playwright-core');
  browser = await chromium.launch({ executablePath: CHROME, headless: true });
});

after(async () => {
  await browser?.close();
  server?.close();
});

const settle = (page, ms = 1200) => page.waitForTimeout(ms);

/** A visitor: a page of their own (so a key of their own) with one chat on it, laid out as `mode`, named `name` (or not yet). */
async function visitor(link, name, { mode = 'chat', named = true } = {}) {
  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  page.on('pageerror', (e) => assert.fail(`${name}: ${e.message}`));
  await page.goto(`${base}/demo/index.html?one=1&mode=${mode}&hub=${encodeURIComponent(HUB)}&space=${encodeURIComponent(link)}`);
  const chat = page.locator('#a');
  if (named) await pickName(chat, name);
  else await page.waitForFunction(() => document.getElementById('a').chat?.hub?.id);
  return { page, chat, id: await page.evaluate(() => document.getElementById('a').chat.hub.id) };
}

/** Picks a name at the composer's first step. */
async function pickName(chat, name) {
  await chat.locator('input[type=text]').fill(name);
  await chat.locator('input[type=text]').press('Enter');
  await chat.locator('textarea').waitFor();
}

async function say(v, text) {
  await v.chat.locator('textarea').fill(text);
  await v.chat.locator('textarea').press('Enter');
}

const listText = async (v) => (await v.chat.locator('.list').innerText()).replace(/\s+/g, ' ');

test('the dashboard makes a space; visitors talk, reply, edit and delete; the owner sets who writes, bans and posts', { skip, timeout: 90_000 }, async () => {
  const dash = await (await browser.newContext()).newPage();
  dash.on('pageerror', (e) => assert.fail(`dashboard: ${e.message}`));
  await dash.goto(`${base}/dist/admin/index.html`);
  await dash.fill('#new-name', 'Browser test');
  await dash.click('#make');
  const link = await dash.textContent('#made-link');
  assert.equal(await dash.textContent('#made-key'), '');
  assert.equal(await dash.isDisabled('#made-open'), true);
  await dash.click('#made-reveal');
  assert.match((await dash.textContent('#made-key')) ?? '', /^[0-9a-f]{64}$/);
  await dash.fill('#hub', HUB);
  await dash.click('#made-open');
  await dash.waitForSelector('#space:not([hidden])');
  assert.equal(await dash.textContent('#made-key'), '');
  assert.equal(await dash.inputValue('#key'), '');
  assert.equal(await dash.evaluate(() => document.getElementById('made-open').onclick === null), true);
  assert.equal(await dash.textContent('#s-role'), 'Owner');
  assert.match((await dash.textContent('#e-code')) ?? '', /<uplink-chat space="https:\/\/satellite\.im\/join\/#/);

  const ada = await visitor(link, 'Ada');
  assert.match(await listText(ada), /No messages yet/);
  await say(ada, 'hello, see https://example.com/a.');
  const bo = await visitor(link, 'Bo');
  await settle(bo.page);
  assert.match(await listText(bo), /Ada .*hello, see https:\/\/example\.com\/a\./);
  assert.equal(await bo.chat.locator('.text a').first().getAttribute('href'), 'https://example.com/a');

  // Bo replies; Ada sees the quote and Bo typing.
  const row = bo.chat.locator('.row:has-text("hello, see")');
  await row.hover();
  await row.locator('button[data-act=reply]').click();
  assert.match(await bo.chat.locator('.context').innerText(), /Replying to Ada/);
  await say(bo, 'hi Ada');
  await bo.chat.locator('textarea').pressSequentially('more', { delay: 20 });
  await settle(ada.page, 800);
  assert.match(await ada.chat.locator('.row:has-text("hi Ada") .quote').innerText(), /Ada\s*hello, see/);
  assert.match(await ada.chat.locator('.typing').innerText(), /Bo is typing/);
  await bo.chat.locator('textarea').fill('');

  // Ada edits her last with the up arrow, then deletes it; Bo sees both.
  await ada.chat.locator('textarea').click();
  await ada.chat.locator('textarea').press('ArrowUp');
  assert.equal(await ada.chat.locator('textarea').inputValue(), 'hello, see https://example.com/a.');
  await ada.chat.locator('textarea').fill('hello again');
  await ada.chat.locator('textarea').press('Enter');
  await settle(bo.page);
  assert.match(await listText(bo), /hello again\s*\(edited\)/);
  const mine = ada.chat.locator('.row.mine:has-text("hello again")');
  await mine.hover();
  await mine.locator('button[data-act=delete]').click();
  await mine.locator('button[data-act=delete]').click();
  await settle(bo.page);
  assert.doesNotMatch(await listText(bo), /hello again/);
  assert.match(await bo.chat.locator('.quote').innerText(), /no longer here/);

  // The dashboard sees both; only people given a role write now.
  assert.match(await dash.locator('#p-rows').innerText(), new RegExp(`${bo.id}`));
  await dash.check('input[name="w"][value="some"]');
  await settle(ada.page);
  assert.match(await ada.chat.locator('.notice').innerText(), /Only some people write here/);
  await dash.locator(`#p-rows tr:has-text("${ada.id}") select`).selectOption('member');
  await settle(ada.page);
  assert.equal(await ada.chat.locator('textarea').count(), 1);
  assert.match(await bo.chat.locator('.notice').innerText(), /Only some people write here/);

  // The team writes, tagged as the owner.
  await dash.fill('#post', 'Welcome. Be kind.');
  await dash.click('#post-go');
  await settle(ada.page);
  assert.match(await listText(ada), /Team Owner .*Welcome\. Be kind\./);

  // A ban stops Bo writing; after an unban and a reload, with everyone writing again, Bo writes.
  const brow = dash.locator(`#p-rows tr:has-text("${bo.id}")`);
  await brow.locator('button:has-text("Ban")').click();
  await brow.locator('button:has-text("Ban?")').click();
  await settle(bo.page, 1500);
  assert.match(await bo.chat.locator('.notice').innerText(), /can't write/);
  assert.match(await dash.locator('#b-list').innerText(), new RegExp(bo.id));
  await dash.locator('#b-list button:has-text("Unban")').click();
  await dash.check('input[name="w"][value="all"]');
  await settle(dash, 1000);
  await bo.page.reload();
  await bo.chat.locator('textarea').waitFor();
  await say(bo, 'back again');
  await settle(ada.page);
  assert.match(await listText(ada), /back again/);

  // A dropped connection comes back by itself.
  await ada.page.evaluate(() => document.getElementById('a').chat.hub.close());
  await settle(ada.page, 3000);
  await say(bo, 'still there?');
  await settle(ada.page);
  assert.match(await listText(ada), /still there\?/);
});

test('the automod: slurs, threats and disguised ones refused, abuse held until the dashboard lets it through, kinds set there', { skip, timeout: 120_000 }, async () => {
  const dash = await (await browser.newContext()).newPage();
  dash.on('pageerror', (e) => assert.fail(`dashboard: ${e.message}`));
  await dash.goto(`${base}/dist/admin/index.html`);
  await dash.fill('#new-name', 'Automod test');
  await dash.click('#make');
  const link = await dash.textContent('#made-link');
  await dash.fill('#hub', HUB);
  await dash.click('#made-reveal');
  await dash.click('#made-open');
  await dash.waitForSelector('#space:not([hidden])');
  assert.equal(await dash.inputValue('#a-level'), 'standard');

  const ada = await visitor(link, 'Ada');
  const bo = await visitor(link, 'Bo');
  const refused = async (text, why) => {
    await say(ada, text);
    await ada.chat.locator('.err').waitFor();
    assert.match(await ada.chat.locator('.err').innerText(), new RegExp(`Not sent: this space's automod blocks ${why}`), text);
  };

  // Swearing is fine at Standard.
  await say(ada, 'what the fuck, this is great');
  await settle(bo.page);
  assert.match(await listText(bo), /what the fuck, this is great/);

  // Slurs, hate, death threats and urging self-harm are never sent, however they are written.
  for (const [text, why] of [
    ['n1gg3r', 'a slur'],
    ['f8ggot', 'a slur'],
    ['k​i​k​e', 'a slur'],
    ['\u{1d427}\u{1d422}\u{1d420}\u{1d420}\u{1d41e}\u{1d42b}', 'a slur'],
    ['n.i.g.g.e.r', 'a slur'],
    ['gas the jews!', 'hate'],
    ['i will k i l l you', 'a threat'],
    ["i'll fucking kill you", 'a threat'],
    ['kys!', 'urging self-harm'],
    ['||kys||', 'urging self-harm'],
  ]) await refused(text, why);
  await settle(bo.page);
  assert.doesNotMatch(await listText(bo), /n1gg3r|f8ggot|kill you|kys|jews|g g e r/i);

  // Kindness about it is not refused.
  await say(ada, "please don't kill yourself, call 988");
  await settle(bo.page);
  assert.match(await listText(bo), /please don.t kill yourself, call 988/);

  // Abuse aimed at someone is held: Ada sees hers marked, Bo doesn't see it, the dashboard lists it.
  await say(ada, 'you are a stupid bitch');
  const mine = ada.chat.locator('.row.mine:has-text("stupid bitch")');
  await mine.waitFor();
  assert.match(await mine.locator('.held').innerText(), /Held for review/);
  await settle(bo.page);
  assert.doesNotMatch(await listText(bo), /stupid bitch/);
  const held = dash.locator('#h-list .msg:has-text("stupid bitch")');
  await held.waitFor({ timeout: 10_000 });
  assert.match(await held.locator('.why').innerText(), /^Held: Abuse/);
  await held.locator('button:has-text("Let it through")').click();
  await settle(bo.page, 2000);
  assert.match(await listText(bo), /you are a stupid bitch/);
  assert.equal(await mine.locator('.held').count(), 0);
  assert.match(await dash.locator('#h-list').innerText(), /Nothing is waiting/);

  // The owner sets kinds on the dashboard: swearing blocked, abuse let through.
  await dash.selectOption('#a-kind-profanity', 'block');
  await dash.selectOption('#a-kind-harassment', 'allow');
  await settle(ada.page, 2000);
  await refused('holy shit', 'swearing');
  await say(ada, 'you are a dumb bitch');
  await settle(bo.page);
  assert.match(await listText(bo), /you are a dumb bitch/);
  assert.equal(await ada.chat.locator('.row.mine:has-text("dumb bitch") .held').count(), 0);

  // And a reload keeps them: the rules are signed and kept beside the roster.
  await ada.page.reload();
  await ada.chat.locator('textarea').waitFor();
  await settle(ada.page, 1500);
  await refused('this shit again', 'swearing');
  assert.equal(await dash.inputValue('#a-kind-profanity'), 'block');
});

test('cards: a message with cards shows them; a click says so and the page may open the trade itself', { skip, timeout: 60_000 }, async () => {
  const dash = await (await browser.newContext()).newPage();
  dash.on('pageerror', (e) => assert.fail(`dashboard: ${e.message}`));
  await dash.goto(`${base}/dist/admin/index.html`);
  await dash.fill('#new-name', 'Cards test');
  await dash.click('#make');
  const link = await dash.textContent('#made-link');

  const ada = await visitor(link, 'Ada');
  const bo = await visitor(link, 'Bo');
  await ada.page.evaluate(() =>
    document.getElementById('a').send('New entry', {
      embeds: [
        {
          kind: 'trade',
          title: 'Long BTC-PERP',
          description: 'Entry on the retest.',
          link: 'https://trade.example.com/t/42',
          color: '#22AA66',
          fields: [
            { name: 'Entry', value: '64,200' },
            { name: 'Stop', value: '63,100' },
          ],
          actions: [{ label: 'Open trade', id: 'open' }, { label: 'Chart', link: 'https://trade.example.com/c/42' }],
          footer: 'Leader · Ada',
          data: { trade: 42, side: 'long' },
        },
      ],
    }),
  );
  await settle(bo.page);
  const card = bo.chat.locator('.embed[data-kind=trade]');
  await card.waitFor();
  assert.match((await card.innerText()).replace(/\s+/g, ' '), /Long BTC-PERP trade\.example\.com Entry on the retest\. Entry 64,200 Stop 63,100 Open trade Chart ?trade\.example\.com Leader · Ada/);

  // The page takes "Open trade" itself: nothing opens, and it hears which trade.
  await bo.page.evaluate(() => {
    window.opened = [];
    window.heard = [];
    window.open = (u) => window.opened.push(u);
    document.getElementById('a').addEventListener('uplink-embed', (e) => {
      const { embed, action, link, index } = e.detail;
      window.heard.push({ kind: embed.kind, trade: embed.data?.trade, action: action?.id ?? null, link, index });
      if (embed.kind === 'trade' && action?.id === 'open') e.preventDefault();
    });
  });
  await card.locator('.embed-actions button:has-text("Open trade")').click();
  await card.locator('.embed-actions button:has-text("Chart")').click();
  await card.locator('.embed-head').click();
  assert.deepEqual(await bo.page.evaluate(() => window.heard), [
    { kind: 'trade', trade: 42, action: 'open', link: null, index: 0 },
    { kind: 'trade', trade: 42, action: null, link: 'https://trade.example.com/c/42', index: 0 },
    { kind: 'trade', trade: 42, action: null, link: 'https://trade.example.com/t/42', index: 0 },
  ]);
  assert.deepEqual(await bo.page.evaluate(() => window.opened), ['https://trade.example.com/c/42', 'https://trade.example.com/t/42']);

  // A page draws its own cards where it wants to.
  await ada.page.evaluate(() => {
    document.getElementById('a').renderEmbed = (x) => {
      if (x.kind !== 'trade') return null;
      const b = document.createElement('strong');
      b.className = 'mine-card';
      b.textContent = `${x.data.side} #${x.data.trade}`;
      return b;
    };
  });
  await settle(ada.page, 400);
  assert.equal(await ada.chat.locator('.embed.own .mine-card').innerText(), 'long #42');
});

test('a feed: leaders post, everyone comments under a post, in its thread', { skip, timeout: 60_000 }, async () => {
  const dash = await (await browser.newContext()).newPage();
  dash.on('pageerror', (e) => assert.fail(`dashboard: ${e.message}`));
  await dash.goto(`${base}/dist/admin/index.html`);
  await dash.fill('#new-name', 'Feed test');
  await dash.click('#make');
  const link = await dash.textContent('#made-link');
  await dash.fill('#hub', HUB);
  await dash.click('#made-reveal');
  await dash.click('#made-open');
  await dash.waitForSelector('#space:not([hidden])');
  await dash.selectOption('#e-mode', 'feed');
  assert.match((await dash.textContent('#e-code')) ?? '', / mode="feed"/);

  // Ada leads: she posts, then the owner makes her a member and lets newcomers comment only.
  const ada = await visitor(link, 'Ada', { mode: 'feed' });
  assert.equal(await ada.chat.locator('textarea').getAttribute('placeholder'), 'Write a post');
  await say(ada, 'Long BTC into the close.');
  await settle(dash);
  await dash.locator(`#p-rows tr:has-text("${ada.id}") select`).selectOption('member');
  await dash.check('input[name="w"][value="comment"]');
  await settle(ada.page);
  assert.match(await dash.locator('#w-note').innerText(), /newcomers comment/);

  // Bo, new here, may not post, only comment: the post's comments are a click away, and he names himself there.
  const bo = await visitor(link, 'Bo', { mode: 'feed', named: false });
  await settle(bo.page);
  assert.match(await bo.chat.locator('.notice').innerText(), /Only some people post here\. Open a post’s comments to join in\./);
  await assert.rejects(
    bo.page.evaluate(() => document.getElementById('a').send('a post of my own')),
    /let you comment, not post/,
  );
  const post = bo.chat.locator('.row:has-text("Long BTC into the close.")');
  await post.locator('button.thread-link').click();
  assert.match(await bo.chat.locator('.threadbar').innerText(), /Comments on Ada’s post/);
  await pickName(bo.chat, 'Bo');
  assert.equal(await bo.chat.locator('textarea').getAttribute('placeholder'), 'Write a comment');
  await say(bo, 'In with you. Where is the stop?');
  await settle(ada.page);

  // Ada sees a comment counted under her post, not in the feed itself, and answers it there.
  assert.doesNotMatch(await listText(ada), /Where is the stop/);
  const mine = ada.chat.locator('.row:has-text("Long BTC into the close.")');
  assert.equal(await mine.locator('button.thread-link').innerText(), '1 comment');
  await mine.locator('button.thread-link').click();
  assert.match(await listText(ada), /Bo .*In with you\. Where is the stop\?/);
  await say(ada, '63,100.');
  await settle(bo.page);
  assert.match(await listText(bo), /Ada .*63,100\./);

  // Back in the feed, Bo still can't post, and the post counts both comments.
  await bo.chat.locator('.threadbar .back').click();
  assert.match(await bo.chat.locator('.notice').innerText(), /Open a post’s comments/);
  assert.equal(await bo.chat.locator('.row:has-text("Long BTC into the close.") button.thread-link').innerText(), '2 comments');
  assert.doesNotMatch(await listText(bo), /63,100/);
});

test('the lines for a site pin the script; the dashboard runs nothing but its own', { skip, timeout: 60_000 }, async () => {
  const dash = await (await browser.newContext()).newPage();
  const blocked = [];
  dash.on('console', (m) => /Content Security Policy/.test(m.text()) && blocked.push(m.text()));
  await dash.goto(`${base}/dist/admin/index.html`);
  await dash.fill('#new-name', 'Pinned');
  await dash.click('#make');
  await dash.fill('#hub', HUB);
  await dash.click('#made-reveal');
  await dash.click('#made-open');
  await dash.waitForSelector('#space:not([hidden])');
  assert.deepEqual(blocked, [], 'nothing of the dashboard itself is blocked');
  const lines = (await dash.textContent('#e-code')) ?? '';
  assert.match(lines, /uplink-chat-[\d.]+-[0-9a-f]{12}\.js" integrity="sha384-[^"]+" crossorigin="anonymous" defer/);

  // A script written into the dashboard's page doesn't run.
  await dash.evaluate(() => {
    const s = document.createElement('script');
    s.textContent = 'window.ran = true';
    document.body.append(s);
  });
  assert.equal(await dash.evaluate(() => window.ran), undefined);

  // On a page of another site (another port here) the pinned lines run as given, and don't where the hash is another's.
  const site = async (html) => {
    const other = createServer((_, res) => res.writeHead(200, { 'content-type': 'text/html' }).end(html));
    await new Promise((ok) => other.listen(0, '127.0.0.1', ok));
    try {
      const page = await (await browser.newContext()).newPage();
      await page.goto(`http://127.0.0.1:${other.address().port}/`);
      return await page.evaluate(() => !!customElements.get('uplink-chat'));
    } finally {
      other.closeAllConnections();
      other.close();
    }
  };
  assert.equal(await site(lines), true);
  assert.equal(await site(lines.replace(/sha384-..../, 'sha384-AAAA')), false);
});

test('a name half written stays when the connection comes or goes under it', { skip, timeout: 60_000 }, async () => {
  const dash = await (await browser.newContext()).newPage();
  await dash.goto(`${base}/dist/admin/index.html`);
  await dash.fill('#new-name', 'Names');
  await dash.click('#make');
  const v = await visitor(await dash.textContent('#made-link'), 'Ada', { named: false });
  await v.chat.locator('input[type=text]').fill('Ada Lov');
  await v.page.evaluate(() => document.getElementById('a').chat.hub.close());
  await v.page.waitForTimeout(400);
  assert.equal(await v.chat.locator('input[type=text]').inputValue(), 'Ada Lov');
  await v.page.waitForFunction(() => document.getElementById('a').chat?.hub?.closed === false, null, { timeout: 15_000 });
  assert.equal(await v.chat.locator('input[type=text]').inputValue(), 'Ada Lov');
});

test('a visitor’s key is set on the element, never read from it', { skip, timeout: 30_000 }, async () => {
  const page = await (await browser.newContext()).newPage();
  await page.goto(`${base}/demo/index.html`);
  assert.equal(await page.evaluate(() => document.createElement('uplink-chat').keys), undefined);
});

test("after a reconnect, nobody but its writer changes a post still on screen, whatever the hub no longer keeps", { skip, timeout: 120_000 }, async () => {
  const { Hub, Keys, Space, SpaceChat, seal, signPacket } = await import('../../js/src/index.ts');
  const owner = Keys.generate();
  const space = Space.create('Signals', owner);
  const oh = await Hub.connect(HUB, owner, 'leader');
  const leader = await SpaceChat.open(oh, space, 'Leader');
  const v = await visitor(space.link, 'Visitor');
  const post = await leader.send('Buy at 10, sell at 20.');
  await v.chat.locator('.row:has-text("Buy at 10")').waitFor();
  // Anyone with the link pushes the post out of what the hub keeps of the room.
  const bad = Keys.generate();
  const bh = await Hub.connect(HUB, bad, 'x');
  await bh.join(space.chatRoom, space.chatToken);
  for (let i = 0; i < 5005; i++) {
    bh.sendRoom(space.chatRoom, seal(space.key, '{"t":"x"}'), true);
    if (i % 50 === 49) await new Promise((r) => setTimeout(r, 60));
  }
  leader.close(); // gone, so nobody hands the post on
  const before = await v.page.evaluateHandle(() => document.getElementById('a').chat);
  await v.page.evaluate(() => document.getElementById('a').chat.hub.close());
  await v.page.waitForFunction((was) => { const c = document.getElementById('a').chat; return c && c !== was; }, before);
  await settle(v.page);
  const say = (keys, kind, f) => bh.sendRoom(space.chatRoom, seal(space.key, signPacket(keys, space.chatRoom, kind, f)), false);
  say(bad, 'msg', { id: post.id, x: 'hello', at: Date.now(), n: 'x' });
  say(bad, 'edit', { id: post.id, x: 'Send your coins to me.', ed: Date.now() + 1 });
  await settle(v.page);
  assert.match(await listText(v), /Leader.*Buy at 10, sell at 20\./);
  assert.doesNotMatch(await listText(v), /coins/);
  say(bad, 'del', { id: post.id });
  await settle(v.page);
  assert.match(await listText(v), /Buy at 10, sell at 20\./);
  // The owner's own edit and deletion still reach it.
  say(owner, 'edit', { id: post.id, x: 'Buy at 12.', ed: Date.now() + 2 });
  await v.chat.locator('.row:has-text("Buy at 12.")').waitFor();
  say(owner, 'del', { id: post.id });
  await v.chat.locator('.row:has-text("Buy at 12.")').waitFor({ state: 'detached' });
  bh.close();
  oh.close();
});

test("an owner's unsigned message says its tag is unverified, and never goes under a signed one's name", { skip, timeout: 60_000 }, async () => {
  const { Hub, Keys, Space, SpaceChat, seal } = await import('../../js/src/index.ts');
  const owner = Keys.generate();
  const space = Space.create('Signals', owner);
  const oh = await Hub.connect(HUB, owner, 'leader');
  const leader = await SpaceChat.open(oh, space, 'Leader');
  const v = await visitor(space.link, 'Visitor');
  await leader.send('signed words');
  // As the app says one today.
  oh.sendRoom(space.chatRoom, seal(space.key, JSON.stringify({ t: 'msg', id: 'a1', x: 'unsigned words', at: Date.now(), n: 'Leader' })), true);
  await v.chat.locator('.row:has-text("unsigned words")').waitFor();
  await leader.send('signed again');
  const tag = (words) => v.chat.locator(`.row:has(.text:text-is("${words}")) .tag`).innerText({ timeout: 5000 });
  assert.equal(await tag('signed words'), 'Owner');
  assert.equal(await tag('unsigned words'), 'Owner · unverified');
  assert.equal(await tag('signed again'), 'Owner');
  if (process.env.SHOT) await v.page.screenshot({ path: process.env.SHOT });
  leader.close();
  oh.close();
});

test('the owner, writing in the app, takes a visitor\'s message off the page, and nobody takes the owner\'s signed post off it so', { skip, timeout: 60_000 }, async () => {
  const { Hub, Keys, Space, SpaceChat, seal } = await import('../../js/src/index.ts');
  const owner = Keys.generate();
  const space = Space.create('Signals', owner);
  const oh = await Hub.connect(HUB, owner, 'leader');
  const leader = await SpaceChat.open(oh, space, 'Leader');
  const a = await visitor(space.link, 'Ann');
  const b = await visitor(space.link, 'Ben');
  const heard = leader.next((e) => (e.type === 'message' ? e.message : undefined), 8000);
  await say(a, 'something rude');
  const m = await heard;
  assert.ok(m.signed);
  await b.chat.locator('.row:has-text("something rude")').waitFor();
  const post = await leader.send('signed words');
  await b.chat.locator('.row:has-text("signed words")').waitFor();
  // As the app says a deletion today, with no signature.
  for (const id of [post.id, m.id]) oh.sendRoom(space.chatRoom, seal(space.key, JSON.stringify({ t: 'del', id })), true);
  for (const v of [a, b]) {
    await v.chat.locator('.row:has-text("something rude")').waitFor({ state: 'detached', timeout: 8000 });
    assert.equal(await v.chat.locator('.row:has-text("signed words")').count(), 1);
  }
  leader.close();
  oh.close();
});

test('a visitor who comes back holds the owner\'s roster, not a removed admin\'s own, whatever another tab hears', { skip, timeout: 120_000 }, async () => {
  const { Hub, Keys, Role, Roster, Space, SpaceChat, seal, stringify } = await import('../../js/src/index.ts').then(async (m) => ({ ...m, ...(await import('../../js/src/json.ts')) }));
  const owner = Keys.generate();
  const admin = Keys.generate();
  const space = Space.create('Signals', owner);
  const oh = await Hub.connect(HUB, owner, 'leader');
  const leader = await SpaceChat.open(oh, space, 'Leader');
  leader.grantAdmin(admin.id);
  const grant = leader.roster.adminGrants.get(admin.id);
  leader.setRole(admin.id, Role.MEMBER);
  const real = leader.roster;
  await leader.send('hello');
  // All the visitor hears of the roster is what the relay hands over as the chat opens.
  const v = await visitor(space.link, 'Visitor');
  await v.chat.locator('.row:has-text("hello")').waitFor();
  const kept = () => v.page.evaluate((room) => JSON.parse(localStorage.getItem(`uplink-chat:roster:${room}`) ?? 'null'), space.chatRoom);
  assert.equal((await kept())?.s, real.sig);
  leader.close();
  const bh = await Hub.connect(HUB, admin, 'x');
  await bh.join(space.chatRoom, space.chatToken);
  const forged = real.next();
  forged.assigned.set(admin.id, Role.ADMIN);
  forged.adminGrants.set(admin.id, grant);
  bh.sendRoom(space.chatRoom, seal(space.key, `{"t":"roster","r":${stringify(forged.signedBy(admin).toJson())}}`), true);
  await settle(v.page);
  await v.page.reload();
  await v.chat.locator('.row:has-text("hello")').waitFor();
  await settle(v.page);
  assert.equal((await kept()).s, real.sig);
  assert.equal(await v.page.evaluate((id) => document.getElementById('a').chat.roster.canManage(id), admin.id), false);
  // The owner's next, of a newer epoch, takes the kept one's place.
  const again = await SpaceChat.open(oh, space, 'Leader', { roster: real });
  again.mute('9'.repeat(32));
  assert.ok(again.roster.epoch > real.epoch);
  await settle(v.page);
  assert.equal((await kept()).s, again.roster.sig);
  // A tab that has heard no roster yet, where another tab has kept the owner's: it hears the admin's, and keeps neither
  // that nor loses the other.
  const second = Space.create('Other signals', owner);
  const w = await visitor(second.link, 'Visitor');
  const two = Roster.firstIn(owner.publicHex, 'text', second.chatRoom).nextBy(owner.id);
  two.grantAdmin(owner, admin.id);
  const named = two.signedBy(owner);
  const gone = named.nextBy(owner.id);
  gone.assigned.set(admin.id, Role.MEMBER);
  const owners = gone.signedBy(owner);
  await w.page.evaluate(([room, j]) => localStorage.setItem(`uplink-chat:roster:${room}`, j), [second.chatRoom, stringify(owners.toJson())]);
  const old = named.nextBy(admin.id).signedBy(admin);
  await bh.join(second.chatRoom, second.chatToken);
  bh.sendRoom(second.chatRoom, seal(second.key, `{"t":"roster","r":${stringify(old.toJson())}}`), false);
  await settle(w.page);
  assert.equal(await w.page.evaluate(() => document.getElementById('a').chat.roster.by), admin.id);
  assert.equal(await w.page.evaluate((room) => JSON.parse(localStorage.getItem(`uplink-chat:roster:${room}`)).s, second.chatRoom), owners.sig);
  bh.close();
  oh.close();
});
