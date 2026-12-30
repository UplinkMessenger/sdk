import { test } from 'node:test';
import assert from 'node:assert/strict';
import { UsernameRegistrations } from '../src/index.ts';

const token = 'a'.repeat(48);
const ticket = 'b'.repeat(48);

test('one loopback request per operation, exact wei, no automatic retries or chain options', async t => {
  const client = new UsernameRegistrations(token);
  const calls: string[] = [];
  t.mock.method(globalThis, 'fetch', async (url: string, options: RequestInit) => {
    const op = ['prepare', 'register', 'progress'][calls.length];
    assert.equal(url, 'http://127.0.0.1:8765/api/usernames.' + op);
    assert.equal(options.method, 'POST');
    assert.equal(new Headers(options.headers).get('authorization'), 'Bearer ' + token);
    assert.equal(options.redirect, 'error');
    assert.deepEqual(JSON.parse(String(options.body)), op === 'prepare' ? { names: ['@Maya', 'maya', 'luna'] } :
      op === 'register' ? { names: ['maya', 'luna'] } : { ticket });
    calls.push(op);
    const result = op === 'prepare' ? { names: ['maya', 'luna'], duplicates: 1, totalWei: '2000000000000000000' }
      : { ticket, closed: op === 'progress', states: op === 'progress' ? { maya: 'registered', luna: 'pending' } : { maya: 'queued', luna: 'queued' } };
    return Response.json({ ok: true, result });
  });
  const plan = await client.prepare(['@Maya', 'maya', 'luna']);
  assert.equal(plan.totalWei, 2000000000000000000n);
  assert.equal(plan.duplicates, 1);
  const opened = await client.register(plan.names);
  assert.equal(opened.states.maya, 'queued');
  const end = await client.progress(opened.ticket);
  assert.equal(end.closed, true);
  assert.equal(end.states.luna, 'pending');
  assert.equal(end.states.maya, 'registered');
  assert.deepEqual(calls, ['prepare', 'register', 'progress']);
  assert.equal(JSON.stringify(client), '{}');
});

test('reject malformed input before reaching the app', async t => {
  const mock = t.mock.method(globalThis, 'fetch', () => { throw new Error('unexpected call'); });
  assert.throws(() => new UsernameRegistrations(''));
  assert.throws(() => new UsernameRegistrations(token, 8765.5));
  const client = new UsernameRegistrations(token);
  for (const names of [[], [''], ['alice,bob'], ['alice bob'], ['a\nb'], Array(33).fill('alice')]) {
    await assert.rejects(client.register(names), TypeError);
  }
  await assert.rejects(client.progress('not a ticket'), TypeError);
  assert.equal(mock.mock.callCount(), 0);
});

test('a denial, stale ticket or unknown status never confirms a name', async t => {
  const client = new UsernameRegistrations(token);
  const replies = [
    { ok: false, error: { code: 'unauthorized' } },
    { ok: true, result: { ticket: 'c'.repeat(48), closed: true, states: { maya: 'registered' } } },
    { ok: true, result: { ticket, closed: true, states: { maya: 'unknown' } } },
  ];
  const mock = t.mock.method(globalThis, 'fetch', async () => Response.json(replies.shift()));
  await assert.rejects(client.register(['maya']), /unauthorized/);
  await assert.rejects(client.progress(ticket), /Invalid Uplink/);
  await assert.rejects(client.progress(ticket), /Invalid Uplink/);
  assert.equal(mock.mock.callCount(), 3);
});
