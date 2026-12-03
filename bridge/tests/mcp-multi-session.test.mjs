import './test-home.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';

test('real MCP transports submit, read and cancel across Claude-equivalent sessions', async t => {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-mcp-')));
  const home = path.join(base, 'workflow');
  const project = path.join(base, 'project'), state = path.join(home, 'state', 'bridge');
  fs.mkdirSync(project); fs.mkdirSync(state, { recursive: true });
  const entry = fileURLToPath(new URL('./fake-codex.mjs', import.meta.url));
  fs.mkdirSync(path.join(state, 'sessions'));
  fs.writeFileSync(path.join(state, 'sessions', 'session-mcp-1.json'), JSON.stringify({ gpt: 1, mode: 2 }));
  fs.writeFileSync(path.join(home, 'config.toml'), [
    '[bridge]', 'default_profile = "high-xhigh"',
    'codex_entry = ' + JSON.stringify(entry), '[bridge.projects]', 'named = "../project"',
    '[bridge.profiles.high-xhigh]', 'model = "gpt-1-high"', 'effort = "xhigh"'
  ].join('\n'));
  const clients = [];
  for (let i = 0; i < 4; i++) {
    const client = new Client({ name: `claude-test-${i}`, version: '1' });
    await client.connect(new StdioClientTransport({ command: process.execPath,
      args: ['--import', new URL('./test-registry.mjs', import.meta.url).href,
        fileURLToPath(new URL('../src/server.mjs', import.meta.url))],
      env: { ...process.env, WF_HOME: home, T3CODE_THREAD_ID: i === 3 ? 'thread-mcp' : '' }, stderr: 'pipe' }));
    clients.push(client); t.after(() => client.close());
  }
  const call = async (i, name, args = {}) => {
    const response = await clients[i].callTool({ name, arguments: args });
    return { error: response.isError, value: JSON.parse(response.content[0].text) };
  };
  const { tools } = await clients[0].listTools();
  assert.equal(tools.find(tool => tool.name === 'worker_settings').annotations.readOnlyHint, true);
  assert.ok(!tools.find(tool => tool.name === 'worker_submit').inputSchema.required.includes('session'));
  const before = fs.readdirSync(state, { recursive: true });
  const settings = await call(0, 'worker_settings');
  assert.equal(settings.value.source, 'built-in');
  assert.deepEqual(fs.readdirSync(state, { recursive: true }), before);
  const metadata = await call(0, 'pipeline_info');
  assert.deepEqual(metadata.value.pools.levels[0], { high: 2, xhigh: 1 });
  assert.equal(Object.keys(metadata.value.pools.modes).length, 3);
  assert.equal(fs.existsSync(path.join(state, 'manager.lock')), false);
  const invalid = await call(0, 'worker_submit', { project: 'missing', session: 'default', task_id: 'bad', goal: 'test', acceptance_criteria: ['test'] });
  assert.equal(invalid.error, true);
  fs.writeFileSync(path.join(state, 'sessions', 'default.json'), JSON.stringify({ gpt_slots: [] }));
  const paused = await call(0, 'worker_submit', { project: 'named', session: 'default', task_id: 'default-paused', goal: 'test', acceptance_criteria: ['test'] });
  assert.equal(paused.value.session, 'default');
  assert.equal(paused.value.status, 'queued');
  assert.match(paused.value.warning, /0 GPT slots/);
  const legacy = await call(0, 'worker_submit', { project: 'named', task_id: 'legacy-no-session', goal: 'test', acceptance_criteria: ['test'] });
  assert.ok(!legacy.error);
  assert.match(legacy.value.warning, /session missing/);
  assert.equal((await call(0, 'worker_status', { job_id: legacy.value.job_id, wait_seconds: 10 })).value.status, 'completed');
  await call(1, 'worker_cancel', { job_id: paused.value.job_id });
  assert.equal((await call(1, 'worker_status', { job_id: paused.value.job_id, wait_seconds: 10 })).value.status, 'cancelled');
  const thread = 't3-thread-mcp';
  const inherited = await call(3, 'worker_settings');
  assert.equal(inherited.value.session, thread);
  assert.equal(inherited.value.source, 'default');
  assert.deepEqual((await call(3, 'pipeline_info')).value.session.slots, []);
  fs.writeFileSync(path.join(state, 'sessions', thread + '.json'), JSON.stringify({ gpt_slots: [], mode: 'study', study: { workflow: 'quiz' } }));
  for (const [args, expected] of [[{}, thread], [{ session: 'default' }, 'default']]) {
    const settings = await call(3, 'worker_settings', args);
    assert.equal(settings.value.session, expected);
    assert.equal(settings.value.mode, 'general');
    assert.equal((await call(3, 'pipeline_info', args)).value.session.session, expected);
    const queued = await call(3, 'worker_submit', { ...args, project: 'named', task_id: 't3-' + expected,
      goal: 'test', acceptance_criteria: ['test'] });
    assert.equal(queued.value.session, expected);
    assert.equal(queued.value.status, 'queued');
    await call(3, 'worker_cancel', { job_id: queued.value.job_id });
  }
  const views = await Promise.all(Array.from({ length: 6 }, (_, i) => call(i % 3, 'worker_submit',
    { project: 'named', session: `session-mcp-${i % 3}`, task_id: `real-mcp-${i}`, goal: 'test', acceptance_criteria: ['test'] })));
  assert.ok(views.every(v => !v.error), JSON.stringify(views));
  const id = views[0].value.job_id;
  const cancel = await call(2, 'worker_cancel', { job_id: id });
  assert.ok(!cancel.error);
  const states = await Promise.all(views.map((v, i) => call((i + 1) % 3, 'worker_status', { job_id: v.value.job_id, wait_seconds: 10 })));
  assert.equal(states[0].value.status, 'cancelled');
  assert.ok(states.slice(1).every(v => v.value.status === 'completed'), JSON.stringify(states));
  for (const [i, response] of states.entries()) assert.equal(response.value.session, `session-mcp-${i % 3}`);
  for (const i of [1, 4]) {
    const job = states[i].value;
    assert.deepEqual(job.effective, { effort: 'xhigh', service_tier: 'fast', slot_class: 'xhigh', model: 'gpt-1-high' });
    const args = JSON.parse(fs.readFileSync(path.join(state, job.job_id, 'invocation.json'), 'utf8'));
    assert.ok(args.includes('service_tier="fast"'));
    assert.ok(args.includes('model_reasoning_effort="xhigh"'));
  }
  const result = await call(2, 'worker_result', { job_id: views[1].value.job_id });
  assert.equal(result.value.report.reported_status, 'completed');
});
