import './test-home.mjs';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { defaultSession, readSession, workerSettings } from '../src/worker-settings.mjs';
import { limits } from '../src/jobs.mjs';

function fixture(t) {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'wf-worker-settings-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const state = path.join(home, 'state', 'bridge');
  function write(file, contents) {
    const dest = path.join(home, file);
    fs.mkdirSync(path.dirname(dest), { recursive: true });
    fs.writeFileSync(dest, typeof contents === 'string' ? contents : JSON.stringify(contents));
  }
  const session = (key, data) => write(`state/bridge/sessions/${key}.json`, data);
  return { home, session, write, read: id => workerSettings(home, state, id) };
}

test('the bridge mirrors DEFAULT_SESSION from the live Rust source', t => {
  let dir = import.meta.dirname;
  let file;
  while (true) {
    file = path.join(dir, 'crates/wf-harness/src/codex_settings.rs');
    if (fs.statSync(file, { throwIfNoEntry: false })?.isFile()) break;
    const parent = path.dirname(dir);
    if (parent === dir) return t.skip('wf-harness Rust source is absent from this bridge layout');
    dir = parent;
  }
  const rust = fs.readFileSync(file, 'utf8');
  const match = rust.match(/const DEFAULT_SESSION:\s*&str\s*=\s*r#"([\s\S]*?)"#;/);
  assert.ok(match, 'Rust DEFAULT_SESSION must be readable for parity');
  assert.deepEqual(defaultSession, JSON.parse(match[1]));
  for (const value of [defaultSession, defaultSession.main, defaultSession.claude_slots,
    defaultSession.gpt_slots, defaultSession.gpt_slots[0]]) assert.ok(Object.isFrozen(value));
});

test('built-in settings are returned without warnings or creating a workflow tree', t => {
  const { home, read } = fixture(t);
  const value = read('missing-session');
  assert.equal(value.session, 'default');
  assert.equal(value.source, 'built-in');
  assert.equal(value.active_preset, null);
  assert.deepEqual(value.registry_warnings, []);
  assert.deepEqual(value.warnings, []);
  assert.equal(value.workflow, 'revision');
  assert.equal(value.main.model, 'high');
  assert.deepEqual(value.gpt_slots, [{ ...defaultSession.gpt_slots[0], model_id: 'gpt-6.2-sol' }]);
  assert.equal(value.text, [
    'Worker settings (this session)', 'worker_submit session="default"', 'Mode: general',
    'Main: high (gpt-6.2-astra)', 'Codex subagents: architect, researcher, reviewer, critic',
    'GPT slots: mid (gpt-6.2-sol) / high / auto',
    'For configured slots, route by role: exact trait, then same family, then auto. Ask the user to add a slot when none fits. Use a different reviewer; no self-review.',
  ].join('\n'));
  assert.deepEqual(read(), value);
  assert.deepEqual(read('default'), value);
  assert.deepEqual(fs.readdirSync(home), []);
});

test('session overrides default, aliases and workflow resolve, and changes are visible on the next call', t => {
  const { read, session, write, home } = fixture(t);
  write('presets/models.toml', '[gpt]\nmid = "custom-mid"\n[claude]\nopus = "custom-opus"\n');
  write('panel/preset.json', { name: 'lite' });
  session('default', defaultSession);
  for (const id of [undefined, 'default', 'absent-session']) {
    const value = read(id);
    assert.equal(value.session, 'default');
    assert.equal(value.source, 'default');
  }
  assert.deepEqual(fs.readdirSync(path.join(home, 'state/bridge/sessions')), ['default.json']);
  session('my-session', { mode: 'research', research: { workflow: 'lit' },
    main: { model: 'fable', effort: 'max', fast: true },
    claude: [{ model: 'opus', effort: 'high' }],
    gpt_slots: [{ model: 'terra', effort: 'medium', fast: true, trait: 'impl-main' }] });
  const decoded = readSession(path.join(home, 'state/bridge'), 'my-session');
  assert.equal(decoded.mode, 'general');
  assert.equal(decoded.workflow, 'revision');
  assert.equal(Object.hasOwn(decoded, 'research'), false);
  const value = read('my-session');
  assert.equal(value.session, 'my-session');
  assert.equal(value.source, 'session');
  assert.equal(value.mode, 'general');
  assert.equal(value.workflow, 'revision');
  assert.equal(Object.hasOwn(value, 'research'), false);
  assert.equal(value.active_preset, 'lite');
  assert.deepEqual(value.registry_warnings, []);
  assert.deepEqual(value.main, { model: 'opus', model_id: 'custom-opus', effort: 'max', fast: true });
  assert.deepEqual(value.claude_slots, [{ model: 'opus', model_id: 'custom-opus', effort: 'high', fast: false, trait: 'auto' }]);
  assert.deepEqual(value.gpt_slots, [{ model: 'mid', model_id: 'custom-mid', effort: 'medium', fast: true, trait: 'impl-main' }]);
  assert.match(value.text, /^Mode: general$/m);
  assert.match(value.text, /Last applied preset: lite\nMain: opus \(custom-opus\)/);
  assert.match(value.text, /Claude workers \(read-only; require bridge claude_workers = true\): opus \(custom-opus\) \/ high \/ auto\nGPT slots: mid \(custom-mid\) \/ medium \/ impl-main/);
  write('presets/models.toml', '[invalid]');
  const invalid = read('my-session');
  assert.equal(invalid.main.model_id, 'opus');
  assert.match(invalid.registry_warnings[0], /Cannot parse/);
  assert.match(invalid.text, /Warning: models.toml \(invalid entry on line 1\)/);
});

test('invalid IDs and malformed sessions fail without falling through to default', t => {
  const { read, session } = fixture(t);
  for (const invalid of ['', 'short', '../escape', 'dir/child', 'x'.repeat(65)]) {
    assert.throws(() => read(invalid), /Invalid session ID/);
  }
  session('broken-session', '{');
  assert.throws(() => read('broken-session'), SyntaxError);
  session('older-session', { c: 2, gpt: 4, mode: 3 });
  assert.match(read('older-session').text, /Legacy Claude pool level: 2 .*\nLegacy GPT pools: level 3, mode 3/);
});

test('a missing session reads the current template and rejects malformed defaults', t => {
  const { read, session } = fixture(t);
  session('default', defaultSession);
  assert.equal(read('absent-session').gpt_slots[0].model, 'mid');
  session('default', { gpt_slots: [] });
  assert.deepEqual(read('absent-session').gpt_slots, []);
  for (const malformed of ['{', '[]', 'null']) {
    session('default', malformed);
    assert.throws(() => read('absent-session'), { message: /^(Invalid JSON|Expected an object) in state\/bridge\/sessions\/default\.json$/ });
  }
});

test('an unreadable preset only clears the last applied name', t => {
  const { read, write, home } = fixture(t);
  for (const invalid of ['{', '[]', { name: 1 }]) {
    write('panel/preset.json', invalid);
    const result = read();
    assert.equal(result.active_preset, null);
    assert.equal(result.gpt_slots[0].model, 'mid');
    assert.match(result.warnings[0], /panel\/preset\.json/);
    assert.ok(result.text.includes(result.warnings[0]));
    assert.ok(!result.text.includes(home));
  }
});

test('bridge model overrides and validated slot lists agree with scheduling', t => {
  const { read, write, session, home } = fixture(t);
  write('config.toml', '[bridge.models]\nmid = "my-mid"\nhigh = "my-high"');
  const value = read();
  assert.equal(value.main.model_id, 'my-high');
  assert.equal(value.gpt_slots[0].model_id, 'my-mid');
  const slot = defaultSession.gpt_slots[0];
  for (const invalid of [[{ ...slot, fast: 1 }], [{ ...slot, trait: 'invalid' }], Array(9).fill(slot)]) {
    session('default', { gpt_slots: invalid, claude_slots: [{ model: 'opus', effort: 'invalid' }] });
    const result = read();
    assert.deepEqual(result.gpt_slots, []);
    assert.deepEqual(result.claude_slots, []);
    assert.match(result.text, /Warning: Invalid gpt_slots/);
    assert.match(result.text, /Warning: CLAUDE slots unavailable/);
    assert.match(result.text, /last good slots if cached/);
  }
  session('default', { gpt_slots: [{ ...slot, model: home }] });
  const held = read();
  assert.match(held.text, /Warning: GPT slots unavailable/);
  assert.doesNotMatch(held.text, /Legacy GPT pools/);
  assert.ok(!held.text.includes(home));
});

test('an owning scheduler displays its last good slots after an invalid edit', t => {
  const { home, session } = fixture(t);
  const cache = new Map(), state = path.join(home, 'state/bridge');
  const config = { models: { mid: 'custom-mid' } };
  session('default', defaultSession);
  const expected = limits(config, state, 'default', cache).slots;
  session('default', { gpt_slots: [null] });
  const result = workerSettings(home, state, 'default', { modelOverrides: config.models }, cache);
  assert.deepEqual(result.gpt_slots, expected.map(slot => ({ ...slot, model_id: 'custom-mid' })));
  assert.match(result.text, /using last good slot configuration/);
});

test('panel-default reads the default template live and keeps its own session key', t => {
  const { session, read } = fixture(t);
  for (const id of ['panel-default', 'Panel-Default']) {
    const value = read(id);
    assert.equal(value.session, 'panel-default');
    assert.equal(value.source, 'built-in');
    assert.match(value.text, /worker_submit session="panel-default"/);
  }
  // A stray panel-default.json is ignored: the alias always reads default.json.
  session('panel-default', { gpt_slots: [] });
  session('default', { gpt_slots: [{ model: 'high', effort: 'max', fast: false, trait: 'review-main' }] });
  const value = read('PANEL-DEFAULT');
  assert.equal(value.session, 'panel-default');
  assert.equal(value.source, 'default');
  assert.equal(value.gpt_slots[0].trait, 'review-main');
});

test('host labels: T3 threads name the T3 main, panel-default is Antigravity, others Codex', t => {
  const { read, session } = fixture(t);
  session('default', { main: { model: 'high', effort: 'max' }, gpt_slots: [] });
  const subagents = ' subagents: architect, researcher, reviewer, critic';
  for (const id of ['t3-thread-123', 't3-0f3c9a2b']) {
    const value = read(id);
    assert.equal(value.session, id);
    assert.equal(value.main, null);
    assert.match(value.text, new RegExp('\\nMain: the model chosen for this thread in T3 Code\\nHost' + subagents));
    assert.equal(value.text.match(/\nMain: /g).length, 1);
  }
  for (const id of ['panel-default', 'Panel-Default']) {
    const value = read(id);
    assert.equal(value.session, 'panel-default');
    assert.match(value.text, new RegExp('\\nMain: high \\([^)]*\\)\\nAntigravity' + subagents));
  }
  const codex = read('codex-session');
  assert.match(codex.text, new RegExp('\\nMain: high \\([^)]*\\)\\nCodex' + subagents));
});