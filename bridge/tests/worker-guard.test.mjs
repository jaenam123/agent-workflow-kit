import './test-home.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import { isWorker } from '../src/server.mjs';

test('either worker flag prevents bridge startup', () => {
  assert.equal(isWorker({}), false);
  for (const flag of ['WF_WORKER', 'CODEX_PIPELINE_WORKER']) {
    for (const value of ['', '0', 'FaLsE', 'NO'])
      assert.equal(isWorker({ [flag]: value }), false);
    for (const value of ['1', 'true', 'yes', 'worker'])
      assert.equal(isWorker({ WF_WORKER: '0', CODEX_PIPELINE_WORKER: 'no', [flag]: value }), true);
  }
});
