import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { sessionId, threadSession } from '../src/session-file.mjs';

test('T3 thread keys match the shared Rust vectors and session validator', () => {
  const file = new URL('./fixtures/t3-sessions.json', import.meta.url);
  for (const [raw, expected] of JSON.parse(readFileSync(file, 'utf8'))) {
    const id = threadSession(raw);
    assert.equal(id, expected ?? undefined);
    if (id) assert.ok(sessionId.test(id));
  }
});
