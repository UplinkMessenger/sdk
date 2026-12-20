import { test } from 'node:test';
import assert from 'node:assert/strict';

test('Close clears both the creation panel and its reopen capability', async (t) => {
  const buttons = new Map<string, () => void>();
  const fields = new Map<string, ReturnType<typeof field>>();
  function field(id: string) {
    return {
      value: '', textContent: '', hidden: false, onclick: null as (() => void) | null,
      addEventListener(event: string, handler: () => void) {
        if (event === 'click') buttons.set(id, handler);
      },
    };
  }
  function get(id: string) {
    if (!fields.has(id)) fields.set(id, field(id));
    return fields.get(id)!;
  }
  const original = Object.getOwnPropertyDescriptor(globalThis, 'document');
  t.after(() => {
    if (original) Object.defineProperty(globalThis, 'document', original);
    else Reflect.deleteProperty(globalThis, 'document');
  });
  Object.defineProperty(globalThis, 'document', { configurable: true, value: {
    getElementById: get, querySelectorAll: () => [],
  } });
  await import('../src/admin.ts');
  buttons.get('make')!();
  assert.equal(get('made-key').textContent, '');
  assert.equal(get('made-copy').hidden, true);
  get('made-reveal').onclick!();
  assert.equal(get('made-key').textContent.length, 64);
  buttons.get('made-discard')!();
  assert.equal(get('made-key').textContent, '');
  assert.equal(get('made-reveal').onclick, null);
  buttons.get('make')!();
  get('made-reveal').onclick!();
  assert.ok(get('made-open').onclick);
  get('key').value = get('made-key').textContent;
  buttons.get('s-close')!();
  assert.equal(get('key').value, '');
  assert.equal(get('made-key').textContent, '');
  assert.equal(get('made-link').textContent, '');
  assert.equal(get('made-open').onclick, null);
  assert.equal(get('made-reveal').onclick, null);
  assert.equal(get('made').hidden, true);
});
