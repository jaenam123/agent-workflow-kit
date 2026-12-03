import './test-home.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { defaultRegistry, normalizeModel, parseModelRegistry, registryReader } from '../src/model-registry.mjs';

test('built-in fallback matches the shipped preset', () => {
  const shipped = fs.readFileSync(new URL('../../core/presets/models.toml', import.meta.url), 'utf8');
  assert.deepEqual(parseModelRegistry(shipped), defaultRegistry);
});

test('flat registry parser handles comments, BOM, CRLF and user keys', () => {
  const text = '\uFEFF[claude]\r\n Mixed_case-2 = "opus[1m]" # extended context\r\n[gpt]\r\n__proto__ = "custom"\r\n';
  const { gpt, claude } = parseModelRegistry(text);
  assert.deepEqual(claude, { 'Mixed_case-2': 'opus[1m]' });
  assert.equal(gpt.__proto__, 'custom');
  for (const bad of ['[other]', '[claude] # header comment', 'a = "orphan"', '[claude]', '[gpt]\n[gpt]', '[claude]\n[gpt]\na = 1',
    '[claude]\n[gpt]\na = ""', '[claude]\n[gpt]\na = "a"\na = "b"', '[claude]\n[gpt]\na = "x" junk',
    '[claude]\n[gpt]\na = "op\\u0075s"', '[claude]\n[gpt]\na = "x"', '[claude]\n[gpt]\n\u000ba = "x"'])
    assert.throws(() => parseModelRegistry(bad), bad);
});

test('registry reader rejects invalid UTF-8 and falls back with a warning', t => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'wf-registry-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  fs.mkdirSync(path.join(home, 'presets'));
  const bytes = Buffer.concat([Buffer.from('# '), Buffer.from([0xff, 0xfe]), Buffer.from('\n[claude]\nopus = "x-opus"\n[gpt]\nhigh = "x-high"\n')]);
  fs.writeFileSync(path.join(home, 'presets', 'models.toml'), bytes);
  const warnings = [];
  const read = registryReader(home, message => warnings.push(message));
  assert.equal(read(), defaultRegistry);
  assert.equal(warnings.length, 1);
});

test('model IDs accept CLI identifiers and reject option-like or malformed values', () => {
  for (const family of ['gpt', 'claude']) {
    const other = family === 'gpt' ? 'claude' : 'gpt';
    const read = id => parseModelRegistry(`[${other}]\n[${family}]\ncustom = ${JSON.stringify(id)}`)[family].custom;
    for (const id of ['opus[1m]', '1.x-2_y:z']) assert.equal(read(id), id);
    for (const id of ['-p', '--settings', '.model', 'model/id', 'model#2', 'a b', 'id\n', '']) {
      assert.throws(() => read(id), /Invalid model ID/);
    }
  }
});

test('reader reloads changes and retries unreadable files with a warning', t => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-registry-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const warnings = [], read = registryReader(home, message => warnings.push(message));
  assert.equal(read(), defaultRegistry);
  assert.equal(read(), defaultRegistry);
  assert.deepEqual(warnings, []);
  const dir = path.join(home, 'presets'), file = path.join(dir, 'models.toml');
  fs.mkdirSync(dir);
  const set = id => fs.writeFileSync(file, `[gpt]\nmid = "${id}"\n[claude]\n`);
  set('one');
  const first = read();
  assert.equal(read(), first);
  set('two');
  fs.utimesSync(file, new Date(), new Date(Date.now() + 10000));
  assert.equal(read().gpt.mid, 'two');
  fs.unlinkSync(file);
  fs.mkdirSync(file);
  assert.equal(read(), defaultRegistry);
  assert.equal(warnings.length, 1);
  assert.match(warnings[0], /Cannot read.*built-in/);
});

test('legacy keys are family-specific and explicit keys win', () => {
  for (const [old, tier] of Object.entries({ astra: 'high', sol: 'mid', terra: 'mid', luna: 'low' }))
    assert.equal(normalizeModel(defaultRegistry.gpt, 'gpt', old), tier);
  assert.equal(normalizeModel(defaultRegistry.claude, 'claude', 'fable'), 'opus');
  assert.equal(normalizeModel({ fable: 'custom' }, 'claude', 'fable'), 'fable');
  assert.throws(() => normalizeModel(defaultRegistry.gpt, 'gpt', 'fable'), /Available: high, mid, low/);
});
