// Test the deployed, SRI-pinned widget in the three production builds. Only the relay is local.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { createInterface } from 'node:readline';
import { after, before, test } from 'node:test';

const { chromium } = createRequire(new URL('../../web/package.json', import.meta.url))('playwright-core');
const hub = process.env.UPLINK_TEST_HUB;
assert.match(hub ?? '', /^ws:\/\/127\.0\.0\.1:\d+\/hub$/, 'Start a local test relay and set UPLINK_TEST_HUB');
let server, base, browser;

before(async () => {
  const pin = readFileSync('public/html.html', 'utf8').match(/src="(https:\/\/satellite\.im\/sdk\/uplink-chat-[\w.-]+\.js)" integrity="sha384-[^"]+"/)[0];
  for (const path of ['public/react.html', 'app/page.jsx', '../../README.md', '../../web/README.md']) {
    assert.ok(readFileSync(path, 'utf8').includes(pin), 'Update the widget pin in ' + path);
  }
  server = spawn(process.execPath, ['node_modules/next/dist/bin/next', 'start', '-H', '127.0.0.1', '-p', '0'],
    { stdio: ['ignore', 'pipe', 'inherit'], env: { ...process.env, NEXT_TELEMETRY_DISABLED: '1' } });
  const lines = createInterface({ input: server.stdout });
  base = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(Error('Next.js startup timed out')), 30000);
    lines.on('line', line => {
      const address = line.match(/http:\/\/127\.0\.0\.1:\d+/);
      if (address) { clearTimeout(timer); resolve(address[0]); }
    });
    server.on('exit', () => { clearTimeout(timer); reject(Error('Next.js exited before startup')); });
  });
  browser = await chromium.launch(process.env.CHROME ? { executablePath: process.env.CHROME } : { channel: 'chrome' });
});

after(async () => {
  server?.kill();
  await browser?.close();
});

for (const [route, mode] of [['/html.html', 'chat'], ['/react.html', 'feed'], ['/', 'live']]) {
  test(route + ' delivers a ' + mode + ' message to a second visitor', async t => {
    const space = 'https://satellite.im/join/#' + randomBytes(32).toString('hex') + '.VGVzdA.text';
    const visitors = await Promise.all(['Ada', 'Bo'].map(async name => {
      const context = await browser.newContext();
      t.after(() => context.close());
      const page = await context.newPage();
      page.setDefaultTimeout(15000);
      // Set the test hub before any custom element connects. Fail closed on other WebSockets.
      await page.addInitScript(local => {
        const define = customElements.define.bind(customElements);
        customElements.define = (tag, element, options) => {
          if (tag === 'uplink-chat') {
            const connect = element.prototype.connectedCallback;
            element.prototype.connectedCallback = function () {
              this.setAttribute('hub', local);
              return connect.call(this);
            };
          }
          return define(tag, element, options);
        };
        window.WebSocket = class extends WebSocket {
          constructor(url, protocols) {
            if (String(url) !== local) throw Error('Unexpected relay');
            super(url, protocols);
          }
        };
      }, hub);
      await page.goto(base + route);
      await page.waitForFunction(() => !!customElements.get('uplink-chat'));
      await page.getByLabel('Public space link').fill(space);
      await page.getByRole('button', { name: 'Open chat', exact: true }).click();
      const chat = page.locator('uplink-chat');
      const field = chat.locator('input[type=text]');
      await field.fill(name);
      await field.press('Enter');
      await chat.locator('textarea').waitFor();
      await page.waitForFunction(() => !!document.querySelector('uplink-chat').chat?.hub?.id);
      assert.equal(await chat.getAttribute('mode'), mode);
      return chat;
    }));
    const message = 'Hello from ' + mode;
    await visitors[0].locator('textarea').fill(message);
    await visitors[0].locator('textarea').press('Enter');
    await visitors[1].locator('.list').getByText(message).first().waitFor();
  });
}
