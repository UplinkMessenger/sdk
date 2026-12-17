import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Hub, Keys, Space, SpaceChat } from '@uplinkmessenger/uplink-sdk';
import { welcome } from './welcome.ts';

test('a new visitor receives a greeting and a rules card from the released SDK', async t => {
  const url = process.env.UPLINK_TEST_HUB ?? '';
  assert.match(url, /^ws:\/\/127\.0\.0\.1:\d+\/hub$/);
  const space = Space.create('Test lobby', Keys.generate());
  const stop = await welcome(space.link, url);
  t.after(stop);
  const hub = await Hub.connect(url, Keys.generate(), 'visitor');
  t.after(() => hub.close());
  const chat = await SpaceChat.open(hub, space, 'Visitor');
  t.after(() => chat.close());
  await chat.next(e => e.type === 'message' && e.message.text.startsWith('Welcome!') ? true : undefined, 7000);
  const reply = chat.next(e => e.type === 'message' && e.message.embeds[0]?.kind === 'rules' ? e.message : undefined, 7000);
  const question = await chat.send('!rules');
  const card = await reply;
  assert.equal(card.replyTo, question.id);
  assert.equal(card.embeds[0].actions[0].link, 'https://uplinkmessenger.com/docs/sdk/web/');
});
