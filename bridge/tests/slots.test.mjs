import './test-home.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { Jobs, Task, SubmitInput, atomicJson, commandFor, info, limits, modelCatalog } from '../src/jobs.mjs';

const models = { high: 'gpt-1-high', mid: 'gpt-1-mid', custom: 'gpt-1-custom', low: 'gpt-1-low' };
const session = 'session-slots';
const slot = (model, effort = 'high', fast = false, trait) => ({ model, effort, fast, ...(trait === undefined ? {} : { trait }) });
const request = (id, extra = {}) => ({ project: 'named', session, task_id: id, goal: 'test', acceptance_criteria: ['test'], ...extra });
const tick = () => new Promise(resolve => setImmediate(resolve));
// These slot tests simulate worker processes in this one test process.
const identity = { processStart: pid => pid === process.pid ? '1' : null };
function setup() {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-slots-')));
  const project = path.join(base, 'project'), stateDir = path.join(base, 'state');
  fs.mkdirSync(project); fs.mkdirSync(stateDir);
  const config = { nodeExecutable: process.execPath, codexEntry: 'codex.js', stateDir, projects: { named: project }, models: { ...models },
    profiles: { 'high-high': { model: models.high, effort: 'high' }, 'high-xhigh': { model: models.high, effort: 'xhigh' },
      'high-max': { model: models.high, effort: 'max', serviceTier: 'fast' }, 'mid-high': { model: models.mid, effort: 'high' },
      'custom-high': { model: models.custom, effort: 'high' }, 'custom-xhigh': { model: models.custom, effort: 'xhigh' } }, defaultProfile: 'high-xhigh' };
  return config;
}
function panel(config, slots, id = session, extra = {}) {
  fs.mkdirSync(path.join(config.stateDir, 'sessions'), { recursive: true });
  const file = path.join(config.stateDir, 'sessions', `${id}.json`);
  atomicJson(file, { c: 2, gpt: 0, mode: 1, set_at: 'unchanged', claude: { model: 'panel-owned' }, ...extra, ...(slots === undefined ? {} : { gpt_slots: slots }) });
  return file;
}
function probe(t, config) {
  const jobs = new Jobs(config, identity), releases = new Map(), commands = new Map();
  jobs.run = async job => {
    commands.set(job.id, commandFor(config, { ...job.task, profile: job.profile_name }, jobs.directory(job), job.session_id, job.effective));
    job.status = 'running'; job.started_at = new Date().toISOString(); job.session_id ??= crypto.randomUUID(); jobs.save(job);
    await new Promise(resolve => releases.set(job.id, resolve));
    releases.delete(job.id);
    job.status = job.stop_status ?? 'completed'; job.finished_at = new Date().toISOString(); jobs.save(job);
  };
  jobs.finish = async view => { releases.get(view.job_id)(); await tick(); };
  jobs.commands = commands;
  t.after(async () => {
    const closing = jobs.close();
    for (const resolve of releases.values()) resolve();
    await closing;
  });
  return jobs;
}
const saved = (jobs, view) => jobs.get(view.job_id);

test('explicit default shares the live template slots and uses the built-in slot when the template is absent', async t => {
  const config = setup(), jobs = probe(t, config);
  const submit = id => jobs.submit(SubmitInput.parse(request(id, { session: 'default', role: 'auto' })));
  const file = panel(config, [slot('custom', 'high', true, 'auto')], 'default');
  const first = submit('default-first'), second = submit('default-second');
  await tick();
  assert.equal(first.session, 'default');
  assert.equal(first.warning, undefined);
  assert.equal(saved(jobs, first).effective.model, models.custom);
  assert.equal(saved(jobs, second).status, 'queued');
  assert.equal(jobs.info('default').session.slots[0].model, 'custom');
  fs.unlinkSync(file);
  await jobs.finish(first);
  assert.equal(saved(jobs, second).session, 'default');
  assert.equal(saved(jobs, second).effective.model, models.mid);
  assert.equal(fs.existsSync(file), false);
});

test('omitting session through the MCP submit schema keeps unlimited legacy scheduling and its warning after reload', async t => {
  const config = setup();
  panel(config, [], 'default');
  const input = request('missing-id');
  delete input.session;
  const previous = new Jobs(config, identity);
  previous.drain = () => {};
  const view = previous.submit(SubmitInput.parse(input));
  const job = previous.get(view.job_id);
  assert.match(view.warning, /session missing/);
  assert.equal(Object.hasOwn(job.task, 'session'), false);
  job.bridge_version = '0.5.0';
  previous.save(job);
  previous.restarting = true;
  await previous.close();
  const jobs = probe(t, config);
  await tick();
  const restored = jobs.get(view.job_id);
  assert.equal(restored.status, 'running');
  assert.equal(restored.effective.model, models.high);
  assert.match(jobs.view(restored).warning, /session missing/);
});

test('v042 fix 1: unreadable sessions hold or reuse cached settings and invalid slots keep the last good slots', async t => {
  const read = fs.readFileSync, failures = new Map();
  t.mock.method(fs, 'readFileSync', function (file, ...args) {
    const code = failures.get(String(file));
    if (code) throw Object.assign(new Error('panel unavailable'), { code });
    return read.call(this, file, ...args);
  });
  for (const failure of ['JSON', 'EBUSY', 'EACCES', 'EPERM']) {
    const config = setup(), jobs = probe(t, config);
    const configured = [slot('custom', 'max', true, 'review-main')];
    const file = fs.realpathSync.native(panel(config, configured));
    const breakFile = () => failure === 'JSON' ? fs.writeFileSync(file, '{half-written') : failures.set(file, failure);
    const restore = () => { failures.delete(file); panel(config, configured); };
    breakFile();
    const first = jobs.submit(request(`uncached-${failure}`));
    const waiting = jobs.submit(request(`uncached-explicit-${failure}`, { model: 'custom', role: 'review-sub' }));
    await tick();
    for (const view of [first, waiting]) {
      assert.equal(saved(jobs, view).status, 'queued');
      assert.equal(saved(jobs, view).effective, undefined);
      assert.equal(jobs.commands.has(view.job_id), false);
      assert.match(jobs.view(saved(jobs, view)).slots_warning, /jobs stay queued/);
    }
    assert.equal(jobs.info(session).session.mode, 'hold');
    // One unreadable session must not hold other sessions or pollute their cache.
    const independent = jobs.submit(request(`independent-${failure}`, { session: 'session-independent' }));
    await tick();
    assert.equal(saved(jobs, independent).status, 'running');
    restore(); jobs.drain();
    assert.equal(saved(jobs, first).effective.model, models.custom);
    breakFile(); await jobs.finish(first);
    assert.equal(saved(jobs, waiting).status, 'running');
    assert.equal(saved(jobs, waiting).effective.model, models.custom);
    assert.equal(saved(jobs, waiting).effective.service_tier, 'fast');
    assert.match(jobs.view(saved(jobs, waiting)).slots_warning, /last good session settings/);
    restore();
    panel(config, [slot('high', 'invalid-effort')]);
    const invalid = jobs.submit(request(`invalid-cached-${failure}`, { model: 'custom' }));
    assert.match(invalid.slots_warning, /Invalid gpt_slots.*last good slot configuration/);
    assert.deepEqual(jobs.info(session).session.slots, configured);
    await jobs.finish(waiting);
    assert.equal(saved(jobs, invalid).effective.model, models.custom);
    assert.equal(saved(jobs, invalid).effective.trait, 'review-main');
    // A readable, intentional legacy edit and then ENOENT still permit legacy mode.
    panel(config, undefined, session, { gpt: 2, mode: 2 });
    assert.equal(jobs.info(session).session.mode, 2);
    breakFile();
    assert.equal(jobs.info(session).session.gpt, 2);
    failures.delete(file); fs.unlinkSync(file);
    assert.equal(jobs.info(session).session.mode, 1);
    assert.equal(jobs.sessionCache.has(session), false);
    panel(config, []);
    assert.equal(jobs.info(session).session.slots.length, 0);
    panel(config, [slot('high', 'invalid-effort')]);
    assert.equal(jobs.info(session).session.slots.length, 0);
    breakFile();
    const paused = jobs.submit(request(`cached-pause-${failure}`, { model: 'custom' }));
    await tick();
    assert.equal(saved(jobs, paused).status, 'queued');
    assert.equal(saved(jobs, paused).effective, undefined);
    failures.delete(file);
  }
});

test('v042 fix 2: active slot jobs count against the combined legacy capacity', async t => {
  const config = setup(), jobs = probe(t, config);
  config.pools = { levels: Array.from({ length: 4 }, () => ({ high: 1, xhigh: 1 })) };
  panel(config, [slot('custom'), slot('custom'), slot('custom')]);
  const holders = [0, 1, 2].map(i => jobs.submit(request(`transition-holder-${i}`)));
  await tick();
  holders.forEach((view, i) => { saved(jobs, view).status = ['running', 'cancelling', 'timing_out'][i]; });
  panel(config, undefined);
  const high = jobs.submit(request('transition-high', { profile: 'high-high' }));
  const xhigh = jobs.submit(request('transition-xhigh', { profile: 'high-xhigh' }));
  await tick();
  assert.ok([high, xhigh].every(view => saved(jobs, view).status === 'queued'));
  await jobs.finish(holders[0]);
  assert.ok([high, xhigh].every(view => saved(jobs, view).status === 'queued'));
  await jobs.finish(holders[1]);
  assert.equal(saved(jobs, high).status, 'running');
  assert.equal(saved(jobs, xhigh).status, 'queued');
  await jobs.finish(high);
  assert.equal(saved(jobs, xhigh).status, 'running');
});

test('legacy-only sessions keep independent high and xhigh pools when levels shrink', async t => {
  const config = setup(), jobs = probe(t, config);
  config.pools = { levels: Array.from({ length: 4 }, () => ({ high: 4, xhigh: 1 })) };
  panel(config, undefined);
  const highs = [0, 1, 2, 3].map(i => jobs.submit(request(`legacy-high-${i}`, { profile: 'high-high' })));
  await tick();
  assert.ok(highs.every(view => saved(jobs, view).status === 'running'));
  config.pools = { levels: Array.from({ length: 4 }, () => ({ high: 2, xhigh: 1 })) };
  const xhigh = jobs.submit(request('legacy-xhigh-after-shrink', { profile: 'high-xhigh' }));
  await tick();
  assert.equal(saved(jobs, xhigh).status, 'running');
});

test('v042 fix 3: slot identities survive reorder and deletion and consume duplicates with multiplicity', async t => {
  const config = setup(), jobs = probe(t, config);
  const high = slot('high', 'high', false, 'review-main'), custom = slot('custom', 'max', true, 'impl-main'), low = slot('low');
  panel(config, [high, custom, low]);
  const holder = jobs.submit(request('identity-holder', { model: 'custom' }));
  const waiting = jobs.submit(request('identity-waiting', { model: 'custom' }));
  await tick();
  assert.deepEqual(saved(jobs, holder).effective.slot_identity, custom);
  panel(config, [custom, high, low]);
  const other = jobs.submit(request('identity-other', { model: 'high' }));
  await tick();
  assert.equal(saved(jobs, waiting).status, 'queued');
  assert.equal(saved(jobs, other).effective.slot_index, 1);
  panel(config, [custom, low]);
  const afterDelete = jobs.submit(request('identity-deleted-capacity', { model: 'low' }));
  await tick();
  assert.equal(saved(jobs, afterDelete).status, 'queued');
  await jobs.finish(other);
  assert.equal(saved(jobs, afterDelete).status, 'running');
  assert.equal(saved(jobs, waiting).status, 'queued');
  await jobs.finish(holder);
  assert.equal(saved(jobs, waiting).effective.slot_index, 0);

  const duplicateSession = 'session-duplicates';
  panel(config, [custom, custom, low], duplicateSession);
  const duplicates = [0, 1, 2].map(i => jobs.submit(request(`duplicate-${i}`, { session: duplicateSession, model: 'custom' })));
  await tick();
  assert.deepEqual(duplicates.map(view => saved(jobs, view).status), ['running', 'running', 'queued']);
  panel(config, [low, custom, custom], duplicateSession);
  jobs.drain();
  assert.equal(saved(jobs, duplicates[2]).status, 'queued');
  await jobs.finish(duplicates[0]);
  assert.equal(saved(jobs, duplicates[2]).status, 'running');

  for (const [i, changed] of [{ ...custom, effort: 'low' }, { ...custom, fast: false }, { ...custom, trait: 'review-main' }].entries()) {
    const id = `session-identity-field-${i}`;
    panel(config, [custom, low], id);
    const old = jobs.submit(request(`identity-field-old-${i}`, { session: id, model: 'custom' }));
    await tick();
    panel(config, [changed, low], id);
    const fresh = jobs.submit(request(`identity-field-new-${i}`, { session: id, model: 'custom' }));
    await tick();
    assert.equal(saved(jobs, fresh).status, 'running');
    assert.deepEqual(saved(jobs, old).effective.slot_identity, custom);
    assert.deepEqual(saved(jobs, fresh).effective.slot_identity, changed);
  }
});

test('v042 fix 4: zero slots pause model, profile, role and resume requests at submit and drain', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom', 'high', false, 'review-main')]);
  const parent = jobs.submit(request('pause-parent', { model: 'custom' }));
  await tick(); await jobs.finish(parent);
  const holder = jobs.submit(request('pause-holder', { model: 'custom' }));
  const existing = jobs.submit(request('pause-existing', { model: 'custom', role: 'review-main' }));
  await tick();
  panel(config, []);
  const requests = [{}, { model: 'custom' }, { profile: 'custom-high' }, { role: 'review-main' },
    { role: 'auto' }, { model: 'custom', role: 'review-sub' }, { resume_job_id: parent.job_id }];
  const queued = requests.map((extra, i) => jobs.submit(request(`paused-request-${i}`, extra)));
  for (const view of queued) assert.match(view.warning, /0 GPT slots.*queued/);
  config.profiles.alternative = { model: 'example-model', effort: 'high' };
  assert.match(jobs.submit(request('paused-uncatalogued-profile', { profile: 'alternative' })).warning, /0 GPT slots/);
  assert.throws(() => jobs.submit(request('paused-unknown-model', { model: 'unknown' })), /Unknown worker model/);
  await jobs.finish(holder);
  for (const view of [existing, ...queued]) {
    assert.equal(saved(jobs, view).status, 'queued');
    assert.equal(saved(jobs, view).error, undefined);
    assert.equal(saved(jobs, view).effective, undefined);
  }
  panel(config, [slot('custom', 'high', false, 'review-main')]);
  jobs.drain();
  assert.equal(saved(jobs, existing).status, 'running');
  assert.equal(saved(jobs, queued[4]).status, 'failed'); // Availability checks resume once unpaused.
});

test('v042 fix 5: resumes pin exact model IDs across catalog edits or fail without profile substitution', async t => {
  for (const mode of ['slots', 'legacy']) {
    const config = setup(), jobs = probe(t, config);
    panel(config, [slot('custom')]);
    const parent = jobs.submit(request(`pin-parent-${mode}`));
    await tick(); await jobs.finish(parent);
    const child = jobs.submit(request(`pin-child-${mode}`, { resume_job_id: parent.job_id }));
    assert.equal(saved(jobs, child).resume_model_id, models.custom);
    config.models.custom = models.high;
    if (mode === 'legacy') panel(config, undefined);
    await tick();
    if (mode === 'slots') {
      assert.equal(saved(jobs, child).status, 'failed');
      assert.match(saved(jobs, child).error, /no slot for parent model ID gpt-1-custom/);
      assert.equal(jobs.commands.has(child.job_id), false);
    } else {
      assert.equal(saved(jobs, child).effective.model, models.custom);
      assert.ok(jobs.commands.get(child.job_id).args.includes('model="gpt-1-custom"'));
    }
  }
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom')]);
  const parent = jobs.submit(request('pin-alias-parent'));
  await tick(); await jobs.finish(parent);
  config.models.custom = models.high;
  assert.throws(() => jobs.submit(request('pin-remapped-submit', { resume_job_id: parent.job_id })), /parent model ID gpt-1-custom/);
  assert.throws(() => jobs.submit(request('pin-wrong-model', { resume_job_id: parent.job_id, model: 'custom' })), /must keep the parent model/);
  config.models.original = models.custom;
  config.models.alias = models.custom;
  panel(config, [slot('original', 'low', false, 'impl-main'), slot('alias', 'max', true, 'review-main')]);
  const child = jobs.submit(request('pin-alias-child', { resume_job_id: parent.job_id, model: 'alias', role: 'review-sub' }));
  await tick();
  assert.equal(saved(jobs, child).effective.model, models.custom);
  assert.equal(saved(jobs, child).effective.model_key, 'alias');
  await jobs.finish(child);
  const unknown = jobs.submit(request('pin-unknown-parent'));
  await tick(); await jobs.finish(unknown);
  delete saved(jobs, unknown).effective.model;
  assert.throws(() => jobs.submit(request('pin-unknown-child', { resume_job_id: unknown.job_id })), /Cannot determine the parent model ID/);
  for (const model of [undefined, null, '']) {
    assert.throws(() => commandFor(config, Task.parse(request('pin-command')), 'X', undefined, { mode: 'slots', model }), /Missing effective model ID/);
    assert.throws(() => commandFor(config, Task.parse(request('pin-resume-command', { resume_job_id: parent.job_id })), 'X', 'thread', { model }), /Missing effective model ID/);
  }
  assert.throws(() => commandFor(config, Task.parse(request('pin-no-effective', { resume_job_id: parent.job_id })), 'X', 'thread'), /Missing effective model ID/);
  const removedProfileConfig = setup(), removedProfileJobs = probe(t, removedProfileConfig);
  panel(removedProfileConfig, [slot('custom')]);
  const old = removedProfileJobs.submit(request('pin-removed-profile-parent'));
  await tick(); await removedProfileJobs.finish(old);
  const followup = removedProfileJobs.submit(request('pin-removed-profile-child', { resume_job_id: old.job_id }));
  delete removedProfileConfig.profiles[removedProfileConfig.defaultProfile];
  assert.doesNotThrow(() => removedProfileJobs.drain());
  assert.equal(saved(removedProfileJobs, followup).status, 'failed');
  assert.match(saved(removedProfileJobs, followup).error, /Unknown worker profile/);
  assert.equal(removedProfileJobs.commands.has(followup.job_id), false);
});

test('v042 fix 6: legacy dotted or unsanitizable profile IDs do not prevent startup', async t => {
  const config = setup(); delete config.models;
  config.profiles = { dotted: { model: 'gpt-5.4', effort: 'high' }, alternative: { model: 'Example_Model.1', effort: 'high' },
    long: { model: `gpt-${'a'.repeat(30)}`, effort: 'high' } };
  config.defaultProfile = 'dotted';
  assert.deepEqual(modelCatalog(config), { 'gpt-5-4': 'gpt-5.4', 'example-model-1': 'Example_Model.1' });
  const jobs = probe(t, config);
  const dotted = jobs.submit(request('derived-dotted')), long = jobs.submit(request('derived-long', { profile: 'long' }));
  await tick();
  assert.ok(jobs.commands.get(dotted.job_id).args.includes('model="gpt-5.4"'));
  assert.equal(saved(jobs, long).effective.model, config.profiles.long.model);
  assert.throws(() => modelCatalog({ ...config, models: { 'gpt-5.4': 'gpt-5.4' } }), /Invalid models configuration/);
});

test('v042 fix 7: historical status and result tolerate deleted profiles without inventing a model', async t => {
  const config = setup(), jobs = probe(t, config);
  const parent = jobs.submit(request('historical-profile', { profile: 'mid-high' }));
  await tick(); await jobs.finish(parent);
  const job = saved(jobs, parent);
  delete job.effective.model;
  delete config.profiles['mid-high'];
  for (const view of [jobs.view(job), await jobs.status(job.id), jobs.result(job.id),
    Jobs.prototype.view.call({ config, state: config.stateDir }, job)]) {
    assert.equal(view.effective.model, null);
    assert.equal(view.status, 'completed');
  }
  assert.equal(job.effective.model, undefined);
  assert.throws(() => jobs.submit(request('historical-resume', { resume_job_id: job.id })), /Cannot determine the parent model ID/);
});

test('v042 fix 8: a null slot trait behaves like an omitted trait', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom', 'max', true, null), slot('high')]);
  assert.deepEqual(limits(config, config.stateDir, session).slots, [slot('custom', 'max', true), slot('high')]);
  const view = jobs.submit(request('null-trait', { model: 'custom' }));
  assert.equal(view.slots_warning, undefined);
  await tick();
  assert.equal(saved(jobs, view).effective.model, models.custom);
  assert.equal(saved(jobs, view).effective.trait, undefined);
  assert.equal(saved(jobs, view).effective.slot_identity.trait, null);
  assert.ok(!jobs.prompt(saved(jobs, view)).includes('Worker slot trait:'));
});

test('model catalog validates object, keys and IDs before acquiring the lock', () => {
  const config = setup();
  for (const invalid of [null, [], true, 'high', { 'two words': models.high }, { '': models.high }, { 'a/b': models.high },
    { high: '' }, { high: 123 }, { high: null }, { high: '\0' }, { high: ' ' }]) {
    assert.throws(() => new Jobs({ ...config, models: invalid }), /Invalid models configuration/);
    assert.equal(fs.existsSync(path.join(config.stateDir, 'manager.lock')), false);
  }
  assert.deepEqual(modelCatalog(config), models);
  assert.deepEqual(modelCatalog({ models: {} }), {});
  assert.deepEqual(modelCatalog({ models: { 'model-1': 'ID_2.3-name' } }), { 'model-1': 'ID_2.3-name' });
});

test('missing model catalog derives versionless keys from profiles', () => {
  const config = setup(); delete config.models;
  assert.deepEqual(modelCatalog(config), { high: models.high, mid: models.mid, custom: models.custom });
  assert.deepEqual(modelCatalog({}), {});
  assert.deepEqual(modelCatalog({ profiles: { alternative: { model: 'example-model', effort: 'high' } } }), { 'example-model': 'example-model' });
  panel(config, [slot('custom')]);
  assert.equal(limits(config, config.stateDir, session).mode, 'slots');
});

test('task schema validates optional model and effort fields', () => {
  assert.equal(Task.parse(request('schema', { model: 'custom', effort: 'max' })).model, 'custom');
  for (const model of ['', null, 1]) assert.throws(() => Task.parse(request('invalid-model', { model })));
  for (const effort of ['', 'ultra', 3, null]) assert.throws(() => Task.parse(request('invalid-effort', { effort })));
});

test('submit rejects unknown models and profiles without launching or silently substituting', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high')]);
  assert.throws(() => jobs.submit(request('unknown', { model: 'custom2' })), { message: 'Unknown worker model: custom2. Available: high, mid, custom, low' });
  assert.throws(() => jobs.submit(request('inherited', { model: 'constructor' })), /Unknown worker model/);
  assert.throws(() => jobs.submit(request('bad-profile', { model: 'high', profile: 'missing' })), /Unknown worker profile/);
  assert.equal(jobs.jobs.size, 0);
  panel(config, undefined);
  assert.throws(() => jobs.submit(request('legacy-unknown', { model: 'custom2' })), /Available: high, mid, custom, low/);
});

test('submit lists configured slots when an explicit model or profile has no slot', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high'), slot('high', 'xhigh'), slot('custom', 'max', true)]);
  const message = `Session ${session} has no mid slot. Configured slots: high/high, high/xhigh, custom/max+fast. Add one in the worker panel or omit model.`;
  assert.throws(() => jobs.submit(request('missing', { model: 'mid' })), { message });
  assert.throws(() => jobs.submit(request('missing-profile', { profile: 'mid-high' })), { message });
  config.profiles.alternative = { model: 'example-model', effort: 'high' };
  assert.throws(() => jobs.submit(request('uncatalogued', { profile: 'alternative' })), /uncatalogued model example-model.*Available:/);
  assert.equal(jobs.jobs.size, 0);
});

test('slot selection honors model and effort preference, then lowest free index', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'max'), slot('custom', 'high'), slot('custom', 'xhigh'), slot('custom', 'low')]);
  const first = jobs.submit(request('preferred', { model: 'custom', effort: 'xhigh' }));
  const second = jobs.submit(request('fallback', { model: 'custom', effort: 'medium' }));
  const third = jobs.submit(request('remaining', { model: 'custom', effort: 'xhigh' }));
  await tick();
  assert.deepEqual([first, second, third].map(v => saved(jobs, v).effective.slot_index), [2, 1, 3]);
  assert.deepEqual([first, second, third].map(v => saved(jobs, v).effective.effort), ['xhigh', 'high', 'low']);
  assert.ok([first, second, third].every(v => saved(jobs, v).effective.model === models.custom));
});

test('model overrides explicit profile model and effort overrides profile preference', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high'), slot('custom', 'high'), slot('custom', 'xhigh'), slot('custom', 'max')]);
  const a = jobs.submit(request('profile', { profile: 'custom-xhigh' }));
  const b = jobs.submit(request('override', { model: 'custom', profile: 'high-high', effort: 'max' }));
  await tick();
  assert.equal(saved(jobs, a).effective.slot_index, 2);
  assert.equal(saved(jobs, b).effective.slot_index, 3);
  assert.equal(saved(jobs, b).effective.model, models.custom);
});

test('omitted profile permits any model and does not inherit default profile effort', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom', 'low'), slot('custom', 'xhigh'), slot('low', 'max')]);
  const first = jobs.submit(request('any'));
  const second = jobs.submit(request('any-effort', { effort: 'max' }));
  await tick();
  assert.equal(saved(jobs, first).effective.slot_index, 0);
  assert.equal(saved(jobs, second).effective.slot_index, 2);
});

test('slot request identity distinguishes explicit default profile from any-model requests', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom'), slot('high', 'xhigh')]);
  const input = request('identity'), first = jobs.submit(input);
  assert.equal(jobs.submit({ ...input, session: 'session-other' }).job_id, first.job_id);
  assert.throws(() => jobs.submit({ ...input, profile: config.defaultProfile }), /different input/);
  const explicit = jobs.submit(request('explicit-identity', { profile: config.defaultProfile }));
  assert.throws(() => jobs.submit(request('explicit-identity')), /different input/);
  await tick();
  assert.equal(saved(jobs, first).effective.model_key, 'custom');
  assert.equal(saved(jobs, explicit).effective.model_key, 'high');
});

test('per-model capacity FIFO does not block another model in the same session', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high'), slot('custom')]);
  const first = jobs.submit(request('first', { model: 'high' }));
  const older = jobs.submit(request('older', { model: 'high', effort: 'max' }));
  const younger = jobs.submit(request('younger', { model: 'high', effort: 'high' }));
  const other = jobs.submit(request('other', { model: 'custom' }));
  await tick();
  assert.deepEqual([first, older, younger, other].map(v => saved(jobs, v).status), ['running', 'queued', 'queued', 'running']);
  await jobs.finish(first);
  assert.equal(saved(jobs, older).status, 'running');
  assert.equal(saved(jobs, younger).status, 'queued');
  await jobs.finish(older);
  assert.equal(saved(jobs, younger).status, 'running');
});

test('any-model requests share their own FIFO and sessions have independent slots', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom')]); panel(config, [slot('custom')], 'session-other');
  const first = jobs.submit(request('any-first')), second = jobs.submit(request('any-second')), third = jobs.submit(request('any-third'));
  const other = jobs.submit(request('independent', { session: 'session-other' }));
  await tick();
  assert.equal(saved(jobs, other).status, 'running');
  await jobs.finish(first);
  assert.equal(saved(jobs, second).status, 'running');
  assert.equal(saved(jobs, third).status, 'queued');
});

test('slot commands and views expose actual model, effort and fast tier over the profile', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom', 'max', true), slot('high', 'low', false)]);
  const fast = jobs.submit(request('fast', { model: 'custom' }));
  const normal = jobs.submit(request('normal', { profile: 'high-max' }));
  await tick();
  assert.deepEqual(saved(jobs, fast).effective, { mode: 'slots', slot_index: 0, model_key: 'custom', model: models.custom,
    slot_identity: { model: 'custom', effort: 'max', fast: true, trait: null }, effort: 'max', service_tier: 'fast' });
  const args = jobs.commands.get(fast.job_id).args;
  for (const value of ['model="gpt-1-custom"', 'model_reasoning_effort="max"', 'service_tier="fast"']) assert.ok(args.includes(value));
  assert.ok(!args.includes('model="gpt-1-high"'));
  assert.ok(!jobs.commands.get(normal.job_id).args.some(a => a.startsWith('service_tier=')));
  assert.equal(saved(jobs, normal).effective.effort, 'low');
  assert.deepEqual(jobs.view(saved(jobs, fast)).effective, saved(jobs, fast).effective);
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(jobs.directory(saved(jobs, fast)), 'job.json'), 'utf8')).effective, saved(jobs, fast).effective);
});

test('commandFor uses effective model even when no profile is configured', () => {
  const config = setup(), task = Task.parse(request('command'));
  const args = commandFor(config, task, 'X', undefined, { model: models.low, effort: 'medium', service_tier: null }).args;
  assert.ok(args.includes('model="gpt-1-low"'));
  assert.ok(!args.includes('model="gpt-1-high"'));
  delete config.profiles; delete config.defaultProfile;
  assert.ok(commandFor(config, task, 'X', undefined, { model: models.custom, effort: 'max', service_tier: 'fast' }).args.includes('model="gpt-1-custom"'));
});

test('invalid slot arrays fall back as a whole and surface warnings in limits, info and job views', async t => {
  const config = setup(), jobs = probe(t, config);
  for (const bad of [[slot('high', 'ultra')], [slot('high', 'high', 'true')],
    [{ model: 'high', effort: 'high' }], [null], ['high'], Array.from({ length: 9 }, () => slot('high')), 'bad', null]) {
    panel(config, Array.isArray(bad) && bad.length < 9 ? [slot('custom'), ...bad] : bad, session, { gpt: 1, mode: 2 });
    const value = limits(config, config.stateDir, session);
    assert.deepEqual([value.gpt, value.mode, value.high, value.xhigh], [1, 2, 3, 2]);
    assert.match(value.slots_warning, /Invalid gpt_slots ignored/);
    assert.equal(info(config, config.stateDir, session).session.slots_warning, value.slots_warning);
  }
  const view = jobs.submit(request('invalid-slots'));
  assert.match(view.slots_warning, /legacy/);
  assert.doesNotThrow(() => jobs.drain());
  assert.equal(saved(jobs, view).status, 'running');
  assert.equal(saved(jobs, view).effective.model, models.high);
  assert.match(Jobs.prototype.view.call(null, saved(jobs, view)).slots_warning, /legacy/);
  panel(config, [slot('high')]);
  assert.equal(jobs.view(saved(jobs, view)).slots_warning, undefined);
});

test('empty slots queue jobs with a warning even with requested models', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, []);
  const view = jobs.submit(request('paused'));
  assert.equal(view.status, 'queued');
  assert.match(view.warning, /0 GPT slots.*queued/);
  assert.deepEqual(limits(config, config.stateDir, session), { session, mode: 'slots', slots: [] });
  const explicit = jobs.submit(request('paused-explicit', { model: 'custom' }));
  assert.match(explicit.warning, /0 GPT slots.*queued/);
  await tick();
  assert.equal(saved(jobs, view).status, 'queued');
  assert.equal(saved(jobs, explicit).status, 'queued');
  panel(config, [slot('low', 'medium')]);
  jobs.drain();
  assert.equal(saved(jobs, view).status, 'running');
  assert.equal(jobs.view(saved(jobs, view)).warning, undefined);
});

test('a removed model fails queued jobs at drain with the submit-time message', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom')]);
  const busy = jobs.submit(request('busy', { model: 'custom' }));
  const waiting = jobs.submit(request('waiting', { model: 'custom' }));
  const waitingProfile = jobs.submit(request('waiting-profile', { profile: 'custom-high' }));
  await tick();
  panel(config, [slot('high', 'max', true)]);
  jobs.drain();
  assert.equal(saved(jobs, busy).status, 'running');
  for (const view of [waiting, waitingProfile]) {
    assert.equal(saved(jobs, view).status, 'failed');
    assert.ok(saved(jobs, view).finished_at);
    assert.equal(saved(jobs, view).started_at, undefined);
    assert.throws(() => jobs.submit(request('submit-after-remove', { model: 'custom' })), { message: saved(jobs, view).error });
  }
});

test('legacy active jobs count against total capacity after panel switches to slots', async t => {
  const config = setup(), jobs = probe(t, config);
  const old = ['running', 'cancelling', 'timing_out'].map((status, i) => jobs.submit(request(`old-${i}`, { profile: i === 2 ? 'high-xhigh' : 'high-high' })));
  await tick();
  old.forEach((v, i) => { saved(jobs, v).status = ['running', 'cancelling', 'timing_out'][i]; });
  panel(config, [slot('custom'), slot('custom'), slot('custom')]);
  const waiting = jobs.submit(request('new', { model: 'custom' }));
  await tick();
  assert.equal(saved(jobs, waiting).status, 'queued');
  await jobs.finish(old[0]);
  assert.equal(saved(jobs, waiting).status, 'running');
  assert.equal(saved(jobs, waiting).effective.slot_index, 0);
  assert.equal(saved(jobs, old[1]).effective.model, models.high);
});

test('running, cancelling and timing_out slot jobs hold identical slots with multiplicity', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high'), slot('high'), slot('high'), slot('custom')]);
  const holders = [0, 1, 2].map(i => jobs.submit(request(`holder-${i}`, { model: 'high' })));
  await tick();
  holders.forEach((v, i) => { saved(jobs, v).status = ['running', 'cancelling', 'timing_out'][i]; });
  const waiting = jobs.submit(request('busy-indices', { model: 'high' }));
  await tick();
  assert.equal(saved(jobs, waiting).status, 'queued');
  await jobs.finish(holders[1]);
  assert.equal(saved(jobs, waiting).effective.slot_index, 2);
});

test('shrinking the slot list counts active jobs whose indices are now out of range', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high'), slot('custom', 'max')]);
  const parent = jobs.submit(request('index-one', { model: 'custom' }));
  await tick();
  panel(config, [slot('custom')]);
  const waiting = jobs.submit(request('shrunken', { model: 'custom' }));
  await tick();
  assert.equal(saved(jobs, waiting).status, 'queued');
  await jobs.finish(parent);
  assert.equal(saved(jobs, waiting).effective.slot_index, 0);
});

test('resume pins the actual parent slot model even when its profile was the default High', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom', 'max'), slot('high')]);
  const parent = jobs.submit(request('parent'));
  await tick(); await jobs.finish(parent);
  assert.equal(saved(jobs, parent).effective.model_key, 'custom');
  assert.throws(() => jobs.submit(request('wrong-model', { resume_job_id: parent.job_id, model: 'high' })), /parent model \(custom\)/);
  assert.throws(() => jobs.submit(request('wrong-profile', { resume_job_id: parent.job_id, profile: 'high-high' })), /parent model \(custom\)/);
  panel(config, [slot('high')]);
  assert.throws(() => jobs.submit(request('missing-resume', { resume_job_id: parent.job_id })), /no custom slot/);
  panel(config, [slot('high'), slot('custom', 'low', true)]);
  const child = jobs.submit(request('child', { resume_job_id: parent.job_id, profile: 'custom-high' }));
  await tick();
  assert.equal(saved(jobs, child).effective.model_key, 'custom');
  assert.equal(saved(jobs, child).effective.effort, 'low');
  assert.ok(jobs.commands.get(child.job_id).args.includes('resume'));
  assert.ok(jobs.commands.get(child.job_id).args.includes(saved(jobs, parent).session_id));
});

test('legacy resume derives parent model and a waiting resume fails if its model is removed', async t => {
  const config = setup(), jobs = probe(t, config);
  const parent = jobs.submit(request('legacy-parent', { profile: 'mid-high' }));
  await tick(); await jobs.finish(parent);
  delete saved(jobs, parent).effective; // Also supports jobs persisted by v0.3 before effective.model existed.
  panel(config, [slot('mid')]);
  const busy = jobs.submit(request('mid-busy', { model: 'mid' }));
  const child = jobs.submit(request('legacy-resume', { resume_job_id: parent.job_id }));
  await tick();
  assert.equal(saved(jobs, busy).effective.model_key, 'mid');
  assert.equal(saved(jobs, child).status, 'queued');
  panel(config, [slot('custom')]);
  jobs.drain();
  assert.equal(saved(jobs, child).status, 'failed');
  assert.match(saved(jobs, child).error, /no mid slot/);
});

test('queued slot resumes retain parent model if the panel returns to legacy mode', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom')]);
  const parent = jobs.submit(request('slot-parent'));
  await tick(); await jobs.finish(parent);
  jobs.submit(request('hold-custom'));
  const child = jobs.submit(request('resume-switch', { resume_job_id: parent.job_id }));
  await tick();
  panel(config, undefined);
  jobs.drain();
  assert.equal(saved(jobs, child).effective.model, models.custom);
  assert.ok(jobs.commands.get(child.job_id).args.includes('model="gpt-1-custom"'));
});

test('slot write conflicts still reserve overlapping writes globally and skip only that job', async t => {
  const config = setup(), jobs = probe(t, config);
  for (const id of [session, 'session-owner', 'session-later']) panel(config, [slot('high'), slot('custom')], id);
  const write = (id, files, extra = {}) => jobs.submit(request(id, { mode: 'workspace-write', allowed_files: files, ...extra }));
  const owner = write('owner', ['a'], { session: 'session-owner', model: 'high' });
  const blocked = write('blocked', ['a', 'b'], { model: 'custom' });
  const disjoint = write('disjoint', ['c'], { model: 'custom' });
  const later = write('later', ['b'], { session: 'session-later', model: 'high' });
  await tick();
  assert.equal(saved(jobs, disjoint).status, 'running');
  for (const v of [blocked, later]) assert.equal(saved(jobs, v).status, 'queued');
  await jobs.finish(disjoint); await jobs.finish(owner);
  assert.equal(saved(jobs, blocked).status, 'running');
  assert.equal(saved(jobs, later).status, 'queued');
  await jobs.finish(blocked);
  assert.equal(saved(jobs, later).status, 'running');
});

test('slot capacity-only waiting writes do not reserve files for another model', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high'), slot('custom')]);
  const busy = jobs.submit(request('high-busy', { model: 'high' }));
  const waiting = jobs.submit(request('capacity-write', { model: 'high', mode: 'workspace-write', allowed_files: ['a'] }));
  const other = jobs.submit(request('custom-write', { model: 'custom', mode: 'workspace-write', allowed_files: ['a'] }));
  await tick();
  assert.equal(saved(jobs, waiting).status, 'queued');
  assert.equal(saved(jobs, other).status, 'running');
  await jobs.finish(busy);
  assert.equal(saved(jobs, waiting).status, 'queued');
  await jobs.finish(other);
  assert.equal(saved(jobs, waiting).status, 'running');
});

test('slot panel edits are polled without changing running jobs or panel-owned fields', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high')]);
  const busy = jobs.submit(request('poll-busy', { model: 'high' }));
  const waiting = jobs.submit(request('poll-wait', { model: 'high' }));
  await tick();
  const before = { ...saved(jobs, busy).effective };
  const file = panel(config, [slot('high', 'max', true), slot('high', 'medium', true)]);
  const bytes = fs.readFileSync(file);
  t.mock.timers.tick(5000);
  assert.equal(saved(jobs, waiting).status, 'running');
  assert.equal(saved(jobs, waiting).effective.slot_index, 0);
  assert.equal(saved(jobs, waiting).effective.effort, 'max');
  assert.deepEqual(saved(jobs, busy).effective, before);
  assert.deepEqual(fs.readFileSync(file), bytes);
});

test('slot mode accepts eight slots and info exposes version, models and session warnings', () => {
  const config = setup(), slots = Array.from({ length: 8 }, (_, i) => slot(i % 2 ? 'custom' : 'high'));
  panel(config, slots);
  const value = info(config, config.stateDir, session);
  assert.equal(value.version, '0.6.0');
  assert.deepEqual(value.models, models);
  assert.deepEqual(value.session, { session, mode: 'slots', slots });
  assert.match(value.pools.slots, /gpt_slots/);
  assert.match(value.concurrency_scope, /session\/model/);
});

test('legacy settings and commands retain defaults while exposing effective.model', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, undefined, session, { mode: 2 });
  const view = jobs.submit(request('legacy'));
  await tick();
  assert.deepEqual(saved(jobs, view).effective, { model: models.high, effort: 'xhigh', service_tier: 'fast', slot_class: 'xhigh' });
  assert.deepEqual(limits(config, config.stateDir, session), { session, gpt: 0, mode: 2, high: 2, xhigh: 1 });
  assert.equal(view.slots_warning, undefined);
  panel(config, [], 'default');
  assert.deepEqual(limits(config, config.stateDir), { session: 'default', gpt: null, mode: 1, high: null, xhigh: null });
});

test('slot queues preserve explicit-profile identity across scheduler restarts', async t => {
  const config = setup(); panel(config, [slot('high'), slot('custom')]);
  const previous = new Jobs(config, identity);
  const input = request('restored-slots', { profile: config.defaultProfile });
  const view = previous.submit(input), hash = saved(previous, view).request_hash;
  previous.closed = true; previous.unlock();
  const jobs = probe(t, config);
  assert.equal(saved(jobs, view).request_hash, hash);
  assert.throws(() => jobs.submit(request('restored-slots')), /different input/);
  assert.equal(jobs.submit(input).job_id, view.job_id);
  await tick();
  assert.equal(saved(jobs, view).effective.model_key, 'high');
});

test('restored v0.3 resume queues pin the parent model when the panel switches to slots', async t => {
  const config = setup(), previous = new Jobs(config, identity);
  const parent = previous.submit(request('v03-parent', { profile: 'mid-high' }));
  Object.assign(saved(previous, parent), { status: 'completed', session_id: crypto.randomUUID(), effective: { effort: 'high', service_tier: null, slot_class: 'high' } });
  previous.save(saved(previous, parent));
  const child = previous.submit(request('v03-child', { resume_job_id: parent.job_id }));
  delete saved(previous, child).resume_model;
  delete saved(previous, child).resume_model_id;
  previous.save(saved(previous, child));
  previous.closed = true; previous.unlock();
  panel(config, [slot('high'), slot('mid', 'max')]);
  const jobs = probe(t, config);
  assert.equal(jobs.view(saved(jobs, parent)).effective.model, models.mid);
  await tick();
  assert.equal(saved(jobs, child).effective.model_key, 'mid');
  assert.equal(saved(jobs, child).effective.slot_index, 1);
});

test('explicit catalog model in legacy mode never silently launches the default model', async t => {
  const config = setup(), jobs = probe(t, config);
  const view = jobs.submit(request('legacy-model', { model: 'custom' }));
  await tick();
  assert.equal(saved(jobs, view).effective.model, models.custom);
  assert.ok(jobs.commands.get(view.job_id).args.includes('model="gpt-1-custom"'));
});

const traits = ['debate-attack', 'debate-defense', 'impl-main', 'impl-sub', 'review-main', 'review-sub', 'research-main', 'research-sub'];

test('traits are optional, all eight are accepted, and unknown slot keys are ignored', async t => {
  const config = setup(), jobs = probe(t, config);
  const slots = traits.map(trait => slot('high', 'high', false, trait));
  const file = panel(config, slots.map(s => ({ ...s, label: 'panel only', extra: { enabled: true }, role: 'not-a-trait' })));
  const bytes = fs.readFileSync(file);
  assert.deepEqual(limits(config, config.stateDir, session), { session, mode: 'slots', slots });
  assert.deepEqual(info(config, config.stateDir, session).session.slots, slots);
  const views = traits.map((role, i) => jobs.submit(request(`valid-trait-${i}`, { role })));
  await tick();
  assert.deepEqual(views.map(v => saved(jobs, v).effective.trait), traits);
  assert.ok(views.every(v => v.slots_warning === undefined));
  assert.deepEqual(fs.readFileSync(file), bytes);
  panel(config, [{ ...slot('custom'), unknown: 'ignored' }], 'session-no-trait');
  assert.deepEqual(limits(config, config.stateDir, 'session-no-trait').slots, [slot('custom')]);
});

test('invalid trait values invalidate the whole array with legacy warnings', async t => {
  const config = setup(), jobs = probe(t, config);
  for (const trait of ['', 'review', 'review-other', 'Review-main', 'constructor', 'toString', true, 1, {}, ['review-main']]) {
    panel(config, [slot('custom', 'high', false, 'impl-main'), slot('high', 'high', false, trait)]);
    const value = limits(config, config.stateDir, session);
    assert.equal(value.mode, 1);
    assert.equal(value.slots, undefined);
    assert.match(value.slots_warning, /Invalid gpt_slots.*trait/);
    assert.equal(info(config, config.stateDir, session).session.slots_warning, value.slots_warning);
  }
  const view = jobs.submit(request('bad-trait'));
  assert.match(view.slots_warning, /trait/);
  assert.doesNotThrow(() => jobs.drain());
  assert.equal(saved(jobs, view).effective.model, models.high);
  assert.equal(saved(jobs, view).effective.trait, undefined);
  assert.match(jobs.view(saved(jobs, view)).slots_warning, /trait/);
});

test('task role accepts all nine traits and remains optional', () => {
  for (const role of [...traits, 'auto']) assert.equal(Task.parse(request('role-schema', { role })).role, role);
  assert.equal(Task.parse(request('optional-role')).role, undefined);
  for (const role of ['', 'review', 'review-other', 'REVIEW-MAIN', 'constructor', null, false, 1, ['review-main']]) {
    assert.throws(() => Task.parse(request('bad-role', { role })));
  }
});

test('exact trait wins over its family, then effort preference and lowest index apply', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'review-sub'), slot('high', 'low', false, 'review-main'),
    slot('high', 'xhigh', false, 'review-main'), slot('high', 'high', false, 'review-main')]);
  const preferred = jobs.submit(request('exact-effort', { role: 'review-main', effort: 'high' }));
  const lowest = jobs.submit(request('exact-lowest', { role: 'review-main', effort: 'high' }));
  const profile = jobs.submit(request('exact-profile', { role: 'review-main', profile: 'high-xhigh' }));
  await tick();
  assert.deepEqual([preferred, lowest, profile].map(v => saved(jobs, v).effective.slot_index), [3, 1, 2]);
  assert.ok([preferred, lowest, profile].every(v => saved(jobs, v).effective.trait === 'review-main'));
});

test('family fallback works both ways for implementation, review, research and debate', async t => {
  const config = setup(), jobs = probe(t, config);
  for (let i = 0; i < traits.length; i++) {
    const role = traits[i], sibling = traits[i ^ 1];
    panel(config, [slot('high', 'low', false, sibling), slot('high', 'max', false, sibling)]);
    const view = jobs.submit(request(`family-${i}`, { role, effort: 'max' }));
    await tick();
    assert.equal(saved(jobs, view).effective.slot_index, 1);
    assert.equal(saved(jobs, view).effective.trait, sibling);
    await jobs.finish(view);
  }
});

test('unavailable role families fail clearly without using unrelated or untagged slots', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'impl-main'), slot('custom', 'max', true, 'research-sub'), slot('low')]);
  const message = `Session ${session} has no slot for role review-sub (or its family). Configured slots: #1 high/high impl-main, #2 custom/max+fast research-sub, #3 low/high (no trait).`;
  assert.throws(() => jobs.submit(request('missing-role', { role: 'review-sub' })), { message });
  assert.equal(jobs.jobs.size, 0);
  panel(config, []);
  assert.match(jobs.submit(request('empty-role', { role: 'review-main' })).warning, /0 GPT slots.*queued/);
});

test('role matching stays within the requested model or explicit profile model', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'review-main'), slot('custom', 'high', false, 'review-sub'),
    slot('custom', 'max', false, 'impl-main'), slot('low', 'high', false, 'research-main')]);
  const fallback = jobs.submit(request('model-role-family', { model: 'custom', role: 'review-main' }));
  const exact = jobs.submit(request('profile-role', { profile: 'high-high', role: 'review-main' }));
  const override = jobs.submit(request('override-role', { profile: 'high-high', model: 'custom', role: 'impl-main' }));
  assert.throws(() => jobs.submit(request('wrong-model-family', { model: 'low', role: 'review-main' })), /no slot for role review-main.*on model low.*#1 high\/high review-main/);
  assert.throws(() => jobs.submit(request('no-model', { model: 'mid', role: 'review-main' })), /no mid slot/);
  await tick();
  assert.deepEqual([fallback, exact, override].map(v => saved(jobs, v).effective.slot_index), [1, 0, 2]);
  assert.equal(saved(jobs, fallback).effective.model_key, 'custom');
});

test('busy exact traits wait instead of spilling to family, and FIFO is per model and role', async t => {
  const config = setup(), jobs = probe(t, config);
  for (const model of [undefined, 'high']) {
    const id = model ? 'session-model-role' : 'session-any-role';
    panel(config, [slot('high', 'high', false, 'review-main'), slot('high', 'high', false, 'review-sub'),
      slot('high', 'high', false, 'impl-main'), slot('high')], id);
    const submit = (name, role) => jobs.submit(request(`${id}-${name}`, { session: id, model, role }));
    const first = submit('first', 'review-main'), older = submit('older', 'review-main'), younger = submit('younger', 'review-main');
    const sibling = submit('sibling', 'review-sub'), other = submit('other', 'impl-main'), any = submit('any');
    await tick();
    assert.deepEqual([first, older, younger, sibling, other, any].map(v => saved(jobs, v).status), ['running', 'queued', 'queued', 'running', 'running', 'running']);
    assert.deepEqual([sibling, other, any].map(v => saved(jobs, v).effective.slot_index), [1, 2, 3]);
    await jobs.finish(first);
    assert.equal(saved(jobs, older).status, 'running');
    assert.equal(saved(jobs, younger).status, 'queued');
    await jobs.finish(older);
    assert.equal(saved(jobs, younger).status, 'running');
  }
});

test('removing a role family fails waiting jobs with the same error as a new submission', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'review-main')]);
  const busy = jobs.submit(request('role-removal-busy', { role: 'review-main' }));
  const waiting = jobs.submit(request('role-removal-wait', { role: 'review-main' }));
  await tick();
  panel(config, [slot('high', 'high', false, 'impl-main')]);
  assert.doesNotThrow(() => jobs.drain());
  assert.equal(saved(jobs, busy).status, 'running');
  assert.equal(saved(jobs, busy).effective.trait, 'review-main');
  assert.equal(saved(jobs, waiting).status, 'failed');
  assert.ok(saved(jobs, waiting).finished_at);
  assert.equal(saved(jobs, waiting).started_at, undefined);
  assert.throws(() => jobs.submit(request('removed-role', { role: 'review-main' })), { message: saved(jobs, waiting).error });
});

test('queued jobs re-evaluate exact and family priorities after panel edits', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'review-main'), slot('high', 'high', false, 'impl-main')]);
  const busy = jobs.submit(request('edit-role-busy', { role: 'review-main' }));
  const waiting = jobs.submit(request('edit-role-wait', { role: 'review-main' }));
  await tick();
  panel(config, [slot('high', 'high', false, 'impl-main'), slot('high', 'max', true, 'review-sub')]);
  jobs.drain();
  assert.equal(saved(jobs, waiting).status, 'running');
  assert.equal(saved(jobs, waiting).effective.trait, 'review-sub');
  assert.equal(saved(jobs, waiting).effective.slot_index, 1);
  assert.equal(saved(jobs, busy).effective.trait, 'review-main');
});

test('both worker families are asked to report in English', t => {
  const jobs = probe(t, setup());
  for (const family of ['gpt', 'claude']) {
    const task = Task.parse(request('report-language', { family }));
    const prompt = jobs.prompt({ task, project_root: jobs.config.projects.named });
    assert.match(prompt, /Write your report to the orchestrator in English\./);
  }
});

test('effective traits persist in views and prompts describe the actual slot including family fallback', async t => {
  const config = setup(), jobs = probe(t, config);
  const meanings = ['main attacker', 'main defender', 'implementation lead', 'implementation support',
    'lead reviewer', 'second reviewer', 'lead researcher', 'supporting researcher'];
  panel(config, traits.map(trait => slot('high', 'high', false, trait)));
  const views = traits.map((role, i) => jobs.submit(request(`prompt-trait-${i}`, { role })));
  await tick();
  for (let i = 0; i < views.length; i++) {
    const job = saved(jobs, views[i]), prompt = jobs.prompt(job);
    assert.ok(prompt.includes(`Worker slot trait: ${traits[i]} (${meanings[i]}`) || prompt.includes(`Worker slot trait: ${traits[i]} (debate, ${meanings[i]}`));
    assert.equal(prompt.match(/Worker slot trait:/g).length, 1);
    assert.equal(jobs.view(job).effective.trait, traits[i]);
    assert.equal(JSON.parse(fs.readFileSync(path.join(jobs.directory(job), 'job.json'), 'utf8')).effective.trait, traits[i]);
  }
  await jobs.finish(views[4]);
  await jobs.finish(views[5]);
  panel(config, [slot('high', 'high', false, 'review-sub')], 'session-prompt-fallback');
  const fallback = jobs.submit(request('prompt-fallback', { session: 'session-prompt-fallback', role: 'review-main' }));
  await tick();
  assert.ok(jobs.prompt(saved(jobs, fallback)).includes('Worker slot trait: review-sub (second reviewer: independent cross-check, focused on what a lead reviewer may miss; review aggressively without relying on the lead review (topic drift, unsupported claims, missed acceptance criteria)).'));
});

test('omitted role keeps v0.4 selection and untagged or legacy slots add no trait prompt line', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom'), slot('high', 'high', false, 'review-main')]);
  const plain = jobs.submit(request('plain-slot')), tagged = jobs.submit(request('tagged-slot'));
  const legacy = jobs.submit(request('legacy-role', { session: 'session-legacy-role', role: 'impl-main' }));
  await tick();
  assert.equal(saved(jobs, plain).effective.slot_index, 0);
  assert.equal(saved(jobs, tagged).effective.slot_index, 1);
  assert.equal(saved(jobs, plain).effective.trait, undefined);
  assert.ok(!jobs.prompt(saved(jobs, plain)).includes('Worker slot trait:'));
  assert.ok(!jobs.prompt(saved(jobs, legacy)).includes('Worker slot trait:'));
  assert.ok(jobs.prompt(saved(jobs, tagged)).includes('Worker slot trait: review-main'));
});

test('role is part of task identity and survives a scheduler restart', async t => {
  const config = setup(); panel(config, [slot('high', 'high', false, 'review-main'), slot('high', 'high', false, 'review-sub')]);
  const previous = new Jobs(config, identity), input = request('role-identity', { role: 'review-sub' });
  const view = previous.submit(input), hash = saved(previous, view).request_hash;
  previous.closed = true; previous.unlock();
  const jobs = probe(t, config);
  assert.equal(saved(jobs, view).request_hash, hash);
  assert.equal(jobs.submit(input).job_id, view.job_id);
  assert.throws(() => jobs.submit({ ...input, role: 'review-main' }), /different input/);
  assert.throws(() => jobs.submit({ ...input, role: undefined }), /different input/);
  await tick();
  assert.equal(saved(jobs, view).effective.trait, 'review-sub');
  assert.equal(saved(jobs, view).effective.slot_index, 1);
});

test('resume combines the parent model with the new requested role', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('custom', 'high', false, 'impl-main'), slot('high', 'high', false, 'review-main')]);
  const parent = jobs.submit(request('trait-parent', { role: 'impl-main' }));
  await tick(); await jobs.finish(parent);
  assert.throws(() => jobs.submit(request('trait-resume-unavailable', { resume_job_id: parent.job_id, role: 'review-main' })), /no slot for role review-main.*on model custom/);
  panel(config, [slot('custom', 'high', false, 'review-sub'), slot('high', 'high', false, 'review-main')]);
  const child = jobs.submit(request('trait-child', { resume_job_id: parent.job_id, role: 'review-main' }));
  await tick();
  assert.equal(saved(jobs, child).effective.model_key, 'custom');
  assert.equal(saved(jobs, child).effective.trait, 'review-sub');
});

test('auto traits are accepted and role auto selects only auto slots by effort then index', async t => {
  const config = setup(), jobs = probe(t, config);
  const slots = [slot('high', 'high', false, 'review-main'), slot('high'), slot('high', 'low', false, 'auto'),
    slot('high', 'max', true, 'auto'), slot('high', 'high', false, 'auto')];
  const file = panel(config, slots.map(s => ({ ...s, label: 'panel only' }))), bytes = fs.readFileSync(file);
  assert.deepEqual(limits(config, config.stateDir, session), { session, mode: 'slots', slots });
  assert.deepEqual(info(config, config.stateDir, session).session.slots, slots);
  assert.equal(info(config, config.stateDir).traits.auto, 'no fixed role; do the task as assigned');
  const preferred = jobs.submit(request('auto-effort', { role: 'auto', effort: 'max' }));
  const lowest = jobs.submit(request('auto-lowest', { role: 'auto', effort: 'max' }));
  const remaining = jobs.submit(request('auto-remaining', { role: 'auto' }));
  await tick();
  assert.deepEqual([preferred, lowest, remaining].map(v => saved(jobs, v).effective.slot_index), [3, 2, 4]);
  assert.ok([preferred, lowest, remaining].every(v => jobs.view(saved(jobs, v)).effective.trait === 'auto'));
  assert.deepEqual(fs.readFileSync(file), bytes);
});

test('role auto errors without an auto slot and queues when all slots are paused', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'review-main'), slot('custom', 'max', true)]);
  assert.throws(() => jobs.submit(request('missing-auto', { role: 'auto' })), {
    message: `Session ${session} has no slot for role auto (or its family). Configured slots: #1 high/high review-main, #2 custom/max+fast (no trait).`,
  });
  panel(config, []);
  assert.match(jobs.submit(request('empty-auto', { role: 'auto' })).warning, /0 GPT slots.*queued/);
  assert.equal(jobs.jobs.size, 1);
});

test('exact then family then auto priority applies before effort and availability', async t => {
  const config = setup(), jobs = probe(t, config);
  const automatic = slot('high', 'max', false, 'auto'), sibling = slot('high', 'low', false, 'review-main');
  for (const [i, slots] of [[automatic, sibling, slot('high', 'low', false, 'review-sub')],
    [automatic, sibling], [automatic]].entries()) {
    panel(config, slots);
    const first = jobs.submit(request(`auto-priority-${i}`, { role: 'review-sub', effort: 'max' }));
    const waiting = jobs.submit(request(`auto-priority-wait-${i}`, { role: 'review-sub', effort: 'max' }));
    await tick();
    assert.equal(saved(jobs, first).effective.slot_index, slots.length - 1);
    assert.equal(saved(jobs, first).effective.trait, ['review-sub', 'review-main', 'auto'][i]);
    assert.equal(saved(jobs, waiting).status, 'queued');
    await jobs.finish(first);
    assert.equal(saved(jobs, waiting).status, 'running');
    assert.equal(saved(jobs, waiting).effective.slot_index, slots.length - 1);
    await jobs.finish(waiting);
  }
});

test('all fixed roles can fall back to auto and prompts name the assigned role', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'auto')]);
  for (const [i, role] of traits.entries()) {
    const view = jobs.submit(request(`auto-assigned-${i}`, { role }));
    await tick();
    const job = saved(jobs, view), prompt = jobs.prompt(job);
    assert.equal(job.effective.trait, 'auto');
    assert.ok(prompt.includes(`Worker slot trait: auto, assigned as ${role} (${info(config, config.stateDir).traits[role]}).`));
    assert.equal(prompt.match(/Worker slot trait:/g).length, 1);
    await jobs.finish(view);
  }
});

test('auto fallback stays within the requested model and explicit profile model', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'review-sub'), slot('custom', 'max', true, 'auto'),
    slot('custom', 'low', false, 'auto'), slot('low', 'high', false, 'impl-main')]);
  const model = jobs.submit(request('auto-model', { model: 'custom', role: 'review-sub', effort: 'max' }));
  const profile = jobs.submit(request('auto-profile', { profile: 'custom-high', role: 'review-sub' }));
  for (const role of ['review-sub', 'auto']) {
    assert.throws(() => jobs.submit(request(`auto-wrong-model-${role}`, { model: 'low', role })),
      /no slot for role.*on model low.*Configured slots:.*#2 custom\/max\+fast auto/);
  }
  await tick();
  assert.deepEqual([model, profile].map(v => saved(jobs, v).effective.slot_index), [1, 2]);
  assert.ok([model, profile].every(v => saved(jobs, v).effective.model_key === 'custom'));
});

test('omitted role still permits any slot and unassigned auto prompts use the fixed line', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'impl-main'), slot('high', 'high', false, 'auto'),
    slot('high', 'high', false, 'auto')]);
  const fixed = jobs.submit(request('auto-no-role-fixed')), automatic = jobs.submit(request('auto-no-role'));
  const explicit = jobs.submit(request('auto-explicit-prompt', { role: 'auto' }));
  await tick();
  assert.deepEqual([fixed, automatic, explicit].map(v => saved(jobs, v).effective.slot_index), [0, 1, 2]);
  for (const view of [automatic, explicit]) {
    const prompt = jobs.prompt(saved(jobs, view));
    assert.ok(prompt.includes('Worker slot trait: auto (no fixed role; do the task as assigned).'));
    assert.ok(!prompt.includes('assigned as'));
    assert.equal(prompt.match(/Worker slot trait:/g).length, 1);
  }
});

test('panel edits allow queued family roles to use auto and fail roles after auto removal', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'review-main'), slot('high', 'high', false, 'impl-main')]);
  const busy = jobs.submit(request('auto-edit-busy', { role: 'review-sub' }));
  const waiting = jobs.submit(request('auto-edit-waiting', { role: 'review-sub' }));
  await tick();
  panel(config, [slot('high', 'high', false, 'impl-main'), slot('high', 'high', false, 'auto')]);
  jobs.drain();
  assert.equal(saved(jobs, waiting).status, 'running');
  assert.equal(saved(jobs, waiting).effective.trait, 'auto');
  assert.equal(saved(jobs, waiting).effective.slot_index, 1);
  assert.equal(saved(jobs, busy).effective.trait, 'review-main');
  const queued = ['review-sub', 'auto'].map(role => jobs.submit(request(`auto-removed-${role}`, { role })));
  await tick();
  assert.ok(queued.every(v => saved(jobs, v).status === 'queued'));
  panel(config, [slot('high', 'high', false, 'impl-main'), slot('high')]);
  assert.doesNotThrow(() => jobs.drain());
  for (const view of queued) {
    const job = saved(jobs, view);
    assert.equal(job.status, 'failed');
    assert.ok(job.finished_at);
    assert.equal(job.started_at, undefined);
    assert.throws(() => jobs.submit(request(`auto-removed-new-${job.task.role}`, { role: job.task.role })), { message: job.error });
  }
});

test('panel sessions with traited slots require a role; auto-only or hand-written sessions do not', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'review-main'), slot('custom', 'max', false, 'auto')], session, { panel: true });
  assert.throws(() => jobs.submit(request('panel-no-role')), /assigns work by trait; pass role \(one of: review-main, auto\)/);
  assert.throws(() => jobs.submit(request('panel-no-role-profile', { profile: 'high-high' })), /pass role/);
  const ok = jobs.submit(request('panel-with-role', { role: 'review-main' }));
  assert.equal(saved(jobs, ok).status === 'queued' || saved(jobs, ok).status === 'running', true);
  panel(config, [slot('high', 'high', false, 'auto')], session, { panel: true });
  assert.doesNotThrow(() => jobs.submit(request('panel-auto-only-no-role')));
  panel(config, [slot('high', 'high', false, 'review-main')]);
  assert.doesNotThrow(() => jobs.submit(request('hand-written-no-role')));
});

test('panel sessions: a queued role-less job takes only an auto slot once traits appear', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'auto')], session, { panel: true });
  const holder = jobs.submit(request('auto-holder', { role: 'auto' }));
  const roleless = jobs.submit(request('roleless-queued'));
  await tick();
  assert.equal(saved(jobs, roleless).status, 'queued');
  panel(config, [slot('high', 'high', false, 'review-main'), slot('high', 'high', false, 'auto')], session, { panel: true });
  await jobs.finish(holder);
  assert.equal(saved(jobs, roleless).status, 'running');
  assert.equal(saved(jobs, roleless).effective.trait, 'auto');
});

test('panel sessions: a queued role-less job fails clearly when no auto slot remains', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'auto')], session, { panel: true });
  const holder = jobs.submit(request('auto-holder', { role: 'auto' }));
  const roleless = jobs.submit(request('roleless-queued'));
  await tick();
  panel(config, [slot('high', 'high', false, 'review-main')], session, { panel: true });
  await jobs.finish(holder);
  assert.equal(saved(jobs, roleless).status, 'failed');
  assert.match(saved(jobs, roleless).error, /no role and no auto slot/);
});

test('panel sessions: a resume inherits the parent role and stays on its trait', async t => {
  const config = setup(), jobs = probe(t, config);
  panel(config, [slot('high', 'high', false, 'impl-main'), slot('high', 'high', false, 'review-main')], session, { panel: true });
  const parent = jobs.submit(request('impl-parent', { role: 'impl-main' }));
  await tick();
  await jobs.finish(parent);
  const child = jobs.submit(request('impl-child', { resume_job_id: parent.job_id }));
  await tick();
  assert.equal(saved(jobs, child).task.role, 'impl-main');
  assert.equal(saved(jobs, child).effective.trait, 'impl-main');
});

test('panel-default is a live panel alias of the default template and an omitted session keeps legacy pools', async t => {
  const config = setup(), jobs = probe(t, config), alias = 'panel-default';
  const dir = path.join(config.stateDir, 'sessions');
  // A missing template resolves to the built-in template shared with wf-harness and worker-panel-web.
  const builtin = [{ model: 'mid', effort: 'high', fast: false, trait: 'auto' }];
  assert.deepEqual(limits(config, config.stateDir, alias), { session: alias, mode: 'slots', panel: true, slots: builtin });
  assert.deepEqual(jobs.info(alias).session.slots, builtin);
  assert.equal(fs.existsSync(dir), false);
  const first = [slot('custom', 'max', true, 'review-main')];
  const template = panel(config, first, 'default');
  fs.writeFileSync(template, '﻿' + fs.readFileSync(template, 'utf8'));
  assert.deepEqual(limits(config, config.stateDir, alias).slots, first);
  assert.equal(jobs.info(alias).session.panel, true);
  const view = jobs.submit(request('alias-job', { session: alias, role: 'review-main' }));
  await tick();
  assert.equal(saved(jobs, view).status, 'running');
  assert.equal(saved(jobs, view).effective.mode, 'slots');
  assert.equal(saved(jobs, view).effective.trait, 'review-main');
  assert.equal(saved(jobs, view).effective.effort, 'max');
  assert.equal(jobs.view(saved(jobs, view)).warning, undefined);
  // Edits to the template apply on the next read; nothing is copied.
  const second = [slot('low', 'medium', false, 'impl-main'), slot('high')];
  panel(config, second, 'default');
  assert.deepEqual(jobs.info(alias).session.slots, second);
  const next = jobs.submit(request('alias-after-edit', { session: alias, role: 'impl-main' }));
  await tick();
  assert.equal(saved(jobs, next).status, 'running');
  assert.equal(saved(jobs, next).effective.trait, 'impl-main');
  assert.deepEqual(fs.readdirSync(dir), ['default.json']);
  // Explicit default reads the same template; an omitted session keeps unlimited legacy pools with a warning.
  assert.deepEqual(limits(config, config.stateDir, 'default').slots, second);
  assert.deepEqual(limits(config, config.stateDir), { session: 'default', gpt: null, mode: 1, high: null, xhigh: null });
  const legacy = jobs.submit(request('legacy-default', { session: undefined }));
  assert.match(legacy.warning, /session missing/);
  // Removing the template returns the alias to the built-in template.
  fs.rmSync(template);
  assert.deepEqual(jobs.info(alias).session.slots, builtin);
});

test('panel-default requires a role once template slots carry traits, even without the panel marker', async t => {
  const config = setup(), jobs = probe(t, config), alias = 'panel-default';
  const traited = [slot('high', 'high', false, 'impl-main'), slot('high', 'high', false, 'review-main')];
  const template = panel(config, traited, 'default');
  assert.equal(JSON.parse(fs.readFileSync(template, 'utf8')).panel, undefined);
  assert.throws(() => jobs.submit(request('alias-roleless', { session: alias })), /assigns work by trait; pass role/);
  // The same file under an ordinary session id is not a panel session.
  panel(config, traited, 'plain-session');
  const plain = jobs.submit(request('plain-roleless', { session: 'plain-session' }));
  assert.equal(plain.status, 'queued');
  const roled = jobs.submit(request('alias-roled', { session: alias, role: 'review-main' }));
  await tick();
  assert.equal(saved(jobs, roled).status, 'running');
  assert.equal(saved(jobs, roled).effective.trait, 'review-main');
});

test('panel-default alias matches case-insensitively and shares one canonical session key', async t => {
  const config = setup(), jobs = probe(t, config);
  const configured = [slot('high', 'high', false, 'impl-main')];
  panel(config, configured, 'default');
  for (const id of ['Panel-Default', 'PANEL-DEFAULT']) {
    assert.deepEqual(limits(config, config.stateDir, id), { session: 'panel-default', mode: 'slots', panel: true, slots: configured });
    assert.equal(jobs.info(id).session.session, 'panel-default');
  }
  // Both spellings compete for the same single slot in one FIFO.
  const first = jobs.submit(request('mixed-case-1', { session: 'Panel-Default', role: 'impl-main' }));
  const second = jobs.submit(request('mixed-case-2', { session: 'panel-default', role: 'impl-main' }));
  await tick();
  assert.equal(saved(jobs, first).status, 'running');
  assert.equal(saved(jobs, second).status, 'queued');
  assert.equal(saved(jobs, first).task.session, 'panel-default');
  assert.equal(jobs.view(saved(jobs, first)).session, 'panel-default');
  assert.throws(() => jobs.submit(request('mixed-roleless', { session: 'PANEL-default' })), /pass role/);
  assert.deepEqual(fs.readdirSync(path.join(config.stateDir, 'sessions')), ['default.json']);
});

test('panel-default built-in fallback is never cached as last good settings', async t => {
  const read = fs.readFileSync, failing = new Set();
  t.mock.method(fs, 'readFileSync', function (file, ...args) {
    if (failing.has(String(file))) throw Object.assign(new Error('busy'), { code: 'EBUSY' });
    return read.call(this, file, ...args);
  });
  const config = setup(), jobs = probe(t, config), alias = 'panel-default';
  const template = path.join(jobs.state, 'sessions', 'default.json');
  const builtin = [{ model: 'mid', effort: 'high', fast: false, trait: 'auto' }];
  // Fallback first, then a transient read error: hold instead of reusing the fallback.
  assert.deepEqual(jobs.info(alias).session.slots, builtin);
  failing.add(template);
  assert.equal(jobs.info(alias).session.mode, 'hold');
  assert.match(jobs.info(alias).session.slots_warning, /jobs stay queued/);
  failing.delete(template);
  // Real settings are cached; a later fallback does not replace them as last good.
  const real = [slot('custom', 'high', false, 'review-main')];
  panel(config, real, 'default');
  assert.deepEqual(jobs.info(alias).session.slots, real);
  fs.rmSync(template);
  assert.deepEqual(jobs.info(alias).session.slots, builtin);
  failing.add(template);
  const reused = jobs.info(alias).session;
  assert.deepEqual(reused.slots, real);
  assert.equal(reused.panel, true);
  assert.match(reused.slots_warning, /using last good session settings/);
});
