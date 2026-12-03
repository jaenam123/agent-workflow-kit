import { testDocuments } from './test-home.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { loadConfig } from '../src/config.mjs';
import { fileURLToPath } from 'node:url';
import { Jobs, Task, atomicJson, commandFor, resolveProfile, resolveProject, overlaps, limits, info, writeDenied, parseProgress } from '../src/jobs.mjs';

const fakeWorker = path.join(path.dirname(fileURLToPath(import.meta.url)), 'fake-worker.mjs');

function sandbox() {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-test-')));
  const root = path.join(base, 'root');
  const project = path.join(root, 'proj');
  fs.mkdirSync(project, { recursive: true });
  const config = {
    codexEntry: 'codex.js',
    stateDir: path.join(base, 'state'),
    projects: { named: project },
    allowedRoots: [root],
    profiles: {
      'mid-low': { model: 'gpt-1-mid', effort: 'low' },
      'mid-high': { model: 'gpt-1-mid', effort: 'high' },
      'high-xhigh': { model: 'gpt-1-high', effort: 'xhigh' },
      'high-max': { model: 'gpt-1-high', effort: 'max', serviceTier: 'flex' },
    },
    defaultProfile: 'high-xhigh',
  };
  fs.mkdirSync(config.stateDir, { recursive: true });
  return { base, root, project, config };
}

const task = extra => ({ mode: 'read-only', network: false, ...extra });
const valueAfter = (args, key) => args.filter((a, i) => args[i - 1] === '-c').find(a => a.startsWith(`${key}=`));

test('commandFor applies the profile model and effort', () => {
  const { config } = sandbox();
  const args = commandFor(config, task({ profile: 'mid-high' }), 'X', undefined).args;
  assert.equal(valueAfter(args, 'model'), 'model="gpt-1-mid"');
  assert.equal(valueAfter(args, 'model_reasoning_effort'), 'model_reasoning_effort="high"');
  const fallback = commandFor(config, task({}), 'X', undefined).args;
  assert.equal(valueAfter(fallback, 'model'), 'model="gpt-1-high"');
});

test('commandFor enables web search, and sandbox network only for writes', () => {
  const { config } = sandbox();
  const read = commandFor(config, task({ network: true }), 'X', undefined).args;
  assert.ok(read.includes('web_search="live"'));
  assert.ok(!read.includes('sandbox_workspace_write.network_access=true'));
  const write = commandFor(config, task({ network: true, mode: 'workspace-write' }), 'X', undefined).args;
  assert.ok(write.includes('sandbox_workspace_write.network_access=true'));
  const offline = commandFor(config, task({}), 'X', undefined).args;
  assert.ok(!offline.some(a => a.startsWith('web_search')));
});

test('unknown or malformed profiles are rejected', () => {
  const { config } = sandbox();
  assert.throws(() => resolveProfile(config, 'nope'), /Unknown worker profile/);
  config.profiles.bad = { model: 'x"; rm', effort: 'high' };
  assert.throws(() => resolveProfile(config, 'bad'), /Invalid profile/);
  assert.throws(() => resolveProfile(config, 'constructor'), /Unknown worker profile/);
  assert.equal(resolveProfile({ profiles: {} }, undefined), null);
});

test('resolveProject accepts names and paths strictly inside allowed roots', () => {
  const { config, root, project, base } = sandbox();
  const physical = fs.realpathSync.native(project);
  assert.equal(resolveProject(config, 'named'), physical);
  assert.equal(resolveProject(config, project), physical);
  if (process.platform === 'win32') assert.equal(resolveProject(config, project.toUpperCase()), physical);
  assert.throws(() => resolveProject(config, root), /outside allowedRoots/);
  assert.throws(() => resolveProject(config, base), /outside allowedRoots/);
  assert.throws(() => resolveProject(config, 'relative\\dir'), /registered name or an absolute path/);
  assert.throws(() => resolveProject(config, path.join(root, 'missing')));
});

test('overlaps detects same files, parents and aliased roots', () => {
  const r = path.resolve('example');
  assert.ok(overlaps(r, ['src/a.rs'], r, [path.join('src', 'a.rs')]));
  assert.ok(overlaps(r, ['src'], r, ['src/a.rs']));
  if (process.platform === 'win32') assert.ok(overlaps(r, ['SRC/A.rs'], r.toUpperCase(), ['src/a.rs']));
  assert.ok(overlaps(r, ['sub/x.rs'], path.join(r, 'sub'), ['x.rs']));
  assert.ok(!overlaps(r, ['src/a.rs'], r, ['src/ab.rs']));
  assert.ok(!overlaps(r, ['docs/x.md'], r, ['src/a.rs']));
});

test('write jobs are refused in shell-profile and credential folders', () => {
  const { config } = sandbox();
  assert.ok(writeDenied(config, path.resolve('docs', 'WindowsPowerShell')));
  assert.ok(writeDenied(config, path.resolve('example', '.git', 'hooks')));
  assert.ok(!writeDenied(config, path.resolve('example')));
});

function level(config, session = 'default', value = {}) {
  fs.mkdirSync(path.join(config.stateDir, 'sessions'), { recursive: true });
  atomicJson(path.join(config.stateDir, 'sessions', `${session}.json`), value);
}

test('session levels default, clamp, ignore c, and honor configured pools', () => {
  const { config } = sandbox();
  assert.deepEqual(limits(config, config.stateDir), { session: 'default', gpt: null, mode: 1, high: null, xhigh: null });
  const expected = { session: 'session-levels', gpt: 0, mode: 1, high: 2, xhigh: 1 };
  assert.deepEqual(limits(config, config.stateDir, 'session-levels'), expected);
  for (const [gpt, slots] of [[0, [2, 1]], [1, [3, 2]], [2, [3, 3]], [3, [4, 4]]]) {
    level(config, 'session-levels', { gpt, c: 2 });
    const result = limits(config, config.stateDir, 'session-levels');
    assert.deepEqual([result.high, result.xhigh, result.mode], [...slots, 1]);
  }
  level(config, 'session-levels', { gpt: 99, mode: 99 });
  assert.deepEqual(limits(config, config.stateDir, 'session-levels'), { session: 'session-levels', gpt: 3, mode: 3, high: 4, xhigh: 4 });
  for (const value of [{ gpt: -1, mode: -1 }, { c: 2 }, { gpt: '3', mode: '2' }, null]) {
    level(config, 'session-levels', value);
    assert.deepEqual(limits(config, config.stateDir, 'session-levels'), expected);
  }
  const file = path.join(config.stateDir, 'sessions', 'session-levels.json');
  fs.writeFileSync(file, '{broken');
  assert.deepEqual(limits(config, config.stateDir, 'session-levels'), expected);
  fs.unlinkSync(file); fs.mkdirSync(file);
  assert.deepEqual(limits(config, config.stateDir, 'session-levels'), expected);
  fs.rmdirSync(file);
  fs.writeFileSync(file, '\uFEFF{"gpt":1,"mode":2}');
  assert.deepEqual(limits(config, config.stateDir, 'session-levels'), { session: 'session-levels', gpt: 1, mode: 2, high: 3, xhigh: 2 });
  config.pools = { levels: Array.from({ length: 4 }, () => ({ high: 5, xhigh: 6 })) };
  assert.equal(limits(config, config.stateDir, 'session-levels').high, 5);
  assert.equal(limits(config, config.stateDir, 'session-levels').xhigh, 6);
  assert.deepEqual(info(config, config.stateDir).pools.levels, config.pools.levels);
  assert.throws(() => limits(config, config.stateDir, '../escape'), /Invalid session/);
});

function manager(config, ms, log) {
  return Jobs.open(config, { commandFor: (_c, _t, dir) => ({ command: process.execPath, args: [fakeWorker, dir, String(ms), log] }) });
}

async function settle(jobs) {
  const terminal = new Set(['completed', 'blocked', 'failed', 'cancelled', 'timed_out', 'interrupted']);
  for (let i = 0; i < 300 && [...jobs.jobs.values()].some(j => !terminal.has(j.status)); i++) {
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  await jobs.close();
}

function peak(log, ids) {
  const events = fs.readFileSync(log, 'utf8').trim().split('\n').map(line => line.split(' '))
    .filter(([, , id]) => !ids || ids.has(id))
    .map(([kind, at]) => ({ kind, at: Number(at) })).sort((a, b) => a.at - b.at || (a.kind === 'end' ? -1 : 1));
  let now = 0, max = 0;
  for (const e of events) { now += e.kind === 'start' ? 1 : -1; max = Math.max(max, now); }
  return max;
}

test('read-only high jobs run up to their session high pool limit', async () => {
  const { config, base } = sandbox();
  const log = path.join(base, 'run.log');
  const jobs = await manager(config, 600, log);
  for (let i = 0; i < 4; i++) jobs.submit({ project: 'named', session: 'session-reads', task_id: `r${i}`, profile: 'mid-high', goal: 'g', acceptance_criteria: ['a'] });
  await settle(jobs);
  assert.equal(peak(log), 2);
  assert.ok([...jobs.jobs.values()].every(j => j.status === 'completed'));
});

test('write jobs: gpt 1 allows two disjoint xhigh writers, overlapping writers serialize', async () => {
  const { config, base } = sandbox();
  level(config, 'session-writes', { gpt: 1 });
  const disjoint = path.join(base, 'disjoint.log');
  let jobs = await manager(config, 600, disjoint);
  jobs.submit({ project: 'named', session: 'session-writes', task_id: 'w1', mode: 'workspace-write', allowed_files: ['a.txt'], goal: 'g', acceptance_criteria: ['a'] });
  jobs.submit({ project: 'named', session: 'session-writes', task_id: 'w2', mode: 'workspace-write', allowed_files: ['b.txt'], goal: 'g', acceptance_criteria: ['a'] });
  await settle(jobs);
  assert.equal(peak(disjoint), 2);

  const clash = path.join(base, 'clash.log');
  jobs = await manager(config, 400, clash);
  jobs.submit({ project: 'named', session: 'session-writes', task_id: 'w3', mode: 'workspace-write', allowed_files: ['src'], goal: 'g', acceptance_criteria: ['a'] });
  jobs.submit({ project: 'named', session: 'session-writes', task_id: 'w4', mode: 'workspace-write', allowed_files: ['src/x.rs'], goal: 'g', acceptance_criteria: ['a'] });
  await settle(jobs);
  assert.equal(peak(clash), 1);
  assert.ok([...jobs.jobs.values()].filter(j => j.task.task_id >= 'w3').every(j => j.status === 'completed'));
});

test('an aliased project path cannot run an overlapping writer concurrently', async () => {
  const { config, base, project } = sandbox();
  level(config, 'default', { gpt: 2 });
  const log = path.join(base, 'alias.log');
  const jobs = await manager(config, 400, log);
  jobs.submit({ project, task_id: 'x1', mode: 'workspace-write', allowed_files: ['a.txt'], goal: 'g', acceptance_criteria: ['a'] });
  jobs.submit({ project: project.toUpperCase(), task_id: 'x2', mode: 'workspace-write', allowed_files: ['A.TXT'], goal: 'g', acceptance_criteria: ['a'] });
  assert.throws(() => jobs.submit({ project: project.toUpperCase(), task_id: 'x1', mode: 'workspace-write', allowed_files: ['b.txt'], goal: 'g', acceptance_criteria: ['a'] }), /already used/);
  await settle(jobs);
  assert.equal(peak(log), 1);
});

test('a later write job cannot jump ahead of an older overlapping queued one', async () => {
  const { config, base } = sandbox();
  level(config, 'default', { gpt: 2 });
  const log = path.join(base, 'fifo.log');
  const jobs = await manager(config, 400, log);
  const w = (id, files) => jobs.submit({ project: 'named', task_id: id, mode: 'workspace-write', allowed_files: files, goal: 'g', acceptance_criteria: ['a'] });
  const first = w('f1', ['a']);
  await new Promise(resolve => setTimeout(resolve, 100));
  const second = w('f2', ['a', 'b']);
  const third = w('f3', ['b']);
  await settle(jobs);
  const started = id => jobs.get(id).started_at;
  assert.ok(started(second.job_id) < started(third.job_id));
  assert.ok(started(first.job_id) < started(second.job_id));
});

test('resume keeps the parent profile and rejects a different one', async () => {
  const { config, base } = sandbox();
  const jobs = await manager(config, 50, path.join(base, 'resume.log'));
  const parent = jobs.submit({ project: 'named', task_id: 'p', profile: 'mid-high', goal: 'g', acceptance_criteria: ['a'] });
  for (let i = 0; i < 100 && jobs.get(parent.job_id).status !== 'completed'; i++) await new Promise(resolve => setTimeout(resolve, 50));
  assert.throws(() => jobs.submit({ project: 'named', task_id: 'c1', profile: 'high-xhigh', resume_job_id: parent.job_id, goal: 'g', acceptance_criteria: ['a'] }), /parent profile/);
  const child = jobs.submit({ project: 'named', task_id: 'c2', resume_job_id: parent.job_id, goal: 'g', acceptance_criteria: ['a'] });
  assert.equal(child.profile, 'mid-high (gpt-1-mid high)');
  await settle(jobs);
});

test('default fields do not change the idempotency hash', async () => {
  const { config, base } = sandbox();
  const jobs = await manager(config, 50, path.join(base, 'hash.log'));
  const one = jobs.submit({ project: 'named', task_id: 'h', goal: 'g', acceptance_criteria: ['a'] });
  const again = jobs.submit({ project: 'named', task_id: 'h', goal: 'g', acceptance_criteria: ['a'], network: false, profile: 'high-xhigh' });
  assert.equal(again.job_id, one.job_id);
  assert.equal(again.reused, true);
  await settle(jobs);
});

test('parseProgress reads the last PROGRESS line', () => {
  assert.deepEqual(parseProgress('PROGRESS 1/4: read code.\n'), { step: 1, total: 4, label: 'read code', percent: 0 });
  assert.deepEqual(parseProgress('x\nPROGRESS 2/4: a\nPROGRESS 3/4: b'), { step: 3, total: 4, label: 'b', percent: 50 });
  assert.equal(parseProgress('PROGRESS 4/4: done.').percent, 100);
  assert.equal(parseProgress('PROGRESS 9/3: over').step, 3);
  assert.equal(parseProgress('no progress here'), null);
});

test('running jobs expose progress, and completion sets 100%', async () => {
  const { config, base } = sandbox();
  const jobs = await manager(config, 600, path.join(base, 'prog.log'));
  const view = jobs.submit({ project: 'named', task_id: 'prog', goal: 'g', acceptance_criteria: ['a'] });
  let seen;
  for (let i = 0; i < 40 && !seen; i++) { await new Promise(r => setTimeout(r, 50)); seen = jobs.view(jobs.get(view.job_id)).progress; }
  assert.deepEqual([seen.step, seen.total, seen.percent], [2, 4, 25]);
  await settle(jobs);
  assert.equal(jobs.view(jobs.get(view.job_id)).progress.percent, 100);
});

test('submit accepts an absolute project path and records the profile', async () => {
  const { config, base, project } = sandbox();
  const jobs = await manager(config, 50, path.join(base, 'p.log'));
  const view = jobs.submit({ project, task_id: 'abs', profile: 'mid-high', goal: 'g', acceptance_criteria: ['a'] });
  assert.equal(view.profile, 'mid-high (gpt-1-mid high)');
  assert.throws(() => jobs.submit({ project: path.join(base), task_id: 'out', goal: 'g', acceptance_criteria: ['a'] }), /outside allowedRoots/);
  await settle(jobs);
});

test('profile serviceTier adds a service_tier override and is validated', () => {
  const config = { codexEntry: 'codex.js', nodeExecutable: 'node',
    profiles: { 'high-max': { model: 'gpt-1-high', effort: 'max', serviceTier: 'fast' }, plain: { model: 'm', effort: 'high' } } };
  const base = { project: 'p', task_id: 't', goal: 'g', acceptance_criteria: ['a'], mode: 'read-only', network: false };
  const args = commandFor(config, { ...base, profile: 'high-max' }, 'X', undefined).args;
  assert.ok(args.includes('model_reasoning_effort="max"'));
  assert.ok(args.includes('service_tier="fast"'));
  assert.ok(!commandFor(config, { ...base, profile: 'plain' }, 'X', undefined).args.some(a => a.startsWith('service_tier')));
  config.profiles.badTier = { model: 'm', effort: 'high', serviceTier: 'x"; rm' };
  assert.throws(() => resolveProfile(config, 'badTier'), /Invalid profile/);
});

const request = (task_id, extra = {}) => ({ project: 'named', task_id, goal: 'g', acceptance_criteria: ['a'], ...extra });
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
async function until(check, ms = 5000) {
  const deadline = Date.now() + ms;
  while (!check()) {
    if (Date.now() >= deadline) throw new Error('Test condition timed out');
    await pause(25);
  }
}
async function heldManager(t, config, log) {
  const commands = new Map();
  const jobs = await Jobs.open(config, { commandFor: (...args) => {
    commands.set(args[1].task_id, commandFor(...args));
    return { command: process.execPath, args: [fakeWorker, args[2], 'hold', log] };
  } });
  jobs.commands = commands;
  t.after(() => jobs.close());
  return jobs;
}
const running = jobs => [...jobs.jobs.values()].filter(j => j.status === 'running');
const release = (jobs, views = [...jobs.jobs.values()].map(j => ({ job_id: j.id }))) => {
  for (const v of views) fs.writeFileSync(path.join(jobs.directory(jobs.get(v.job_id)), 'release'), '');
};

test('gpt 0 session caps four high jobs at two and two xhigh jobs at one', async t => {
  const { config, base } = sandbox(), session = 'session-zero';
  level(config, session, { gpt: 0, mode: 1 });
  const log = path.join(base, 'classes.log'), jobs = await heldManager(t, config, log);
  const views = ['mid-high', 'high-xhigh', 'mid-low', 'mid-high', 'mid-high', 'high-max']
    .map((profile, i) => jobs.submit(request(`class-${i}`, { session, profile })));
  await until(() => running(jobs).length === 3);
  assert.deepEqual(running(jobs).map(j => j.effective.slot_class).sort(), ['high', 'high', 'xhigh']);
  assert.equal([...jobs.jobs.values()].filter(j => j.status === 'queued').length, 3);
  release(jobs); await settle(jobs);
  const high = new Set(views.filter((_, i) => [0, 2, 3, 4].includes(i)).map(v => v.job_id));
  const xhigh = new Set(views.filter((_, i) => [1, 5].includes(i)).map(v => v.job_id));
  assert.ok(peak(log, high) <= 2);
  assert.equal(peak(log, xhigh), 1);
  assert.ok([...jobs.jobs.values()].every(j => j.status === 'completed'));
});

test('two gpt 0 sessions run four high jobs despite a queued job in the first session', async t => {
  const { config, base } = sandbox();
  const jobs = await heldManager(t, config, path.join(base, 'sessions.log'));
  const a = Array.from({ length: 3 }, (_, i) => jobs.submit(request(`a-${i}`, { session: 'session-a', profile: 'mid-high' })));
  const b = Array.from({ length: 2 }, (_, i) => jobs.submit(request(`b-${i}`, { session: 'session-b', profile: 'mid-high' })));
  await until(() => running(jobs).length === 4);
  assert.equal(jobs.get(a[2].job_id).status, 'queued');
  assert.ok(b.every(v => jobs.get(v.job_id).status === 'running'));
  assert.equal(running(jobs).filter(j => j.session === 'session-a').length, 2);
  assert.equal(running(jobs).filter(j => j.session === 'session-b').length, 2);
  release(jobs); await settle(jobs);
  assert.ok([...jobs.jobs.values()].every(j => j.status === 'completed'));
});

test('queued jobs use changed session levels within six seconds without completion', async t => {
  const { config, base } = sandbox(), session = 'session-live';
  const jobs = await heldManager(t, config, path.join(base, 'levels.log'));
  const views = Array.from({ length: 4 }, (_, i) => jobs.submit(request(`live-${i}`, { session, profile: 'mid-high' })));
  await until(() => running(jobs).length === 2);
  const initial = running(jobs).map(j => ({ id: j.id, effective: { ...j.effective } }));
  const changed = Date.now();
  level(config, session, { gpt: 3, mode: 2 });
  await until(() => running(jobs).length === 4, 6500);
  assert.ok(Date.now() - changed < 6500);
  assert.ok(views.every(v => !jobs.get(v.job_id).finished_at));
  for (const before of initial) assert.deepEqual(jobs.get(before.id).effective, before.effective);
  for (const v of views.slice(2)) assert.equal(jobs.get(v.job_id).effective.service_tier, 'fast');
  // Lowering the level cannot mutate or terminate running jobs.
  level(config, session, { gpt: 0, mode: 1 });
  const queued = jobs.submit(request('after-lowering', { session, profile: 'mid-high' }));
  jobs.drain();
  assert.equal(jobs.get(queued.job_id).status, 'queued');
  assert.equal(running(jobs).length, 4);
  release(jobs); await settle(jobs);
  assert.equal(jobs.get(queued.job_id).effective.service_tier, null);
});

test('mode 2 stores fast service tier and passes it to the launch command', async t => {
  const { config, base } = sandbox(), session = 'session-fast';
  level(config, session, { gpt: 1, mode: 2 });
  const jobs = await heldManager(t, config, path.join(base, 'fast.log'));
  const views = ['mid-low', 'mid-high', 'high-xhigh', 'high-max'].map((profile, i) => jobs.submit(request(`fast-${i}`, { session, profile })));
  const normal = jobs.submit(request('normal-max', { session: 'session-normal', profile: 'high-max' }));
  await until(() => running(jobs).length === 5);
  for (const v of views) {
    const job = jobs.get(v.job_id), args = jobs.commands.get(job.task.task_id).args;
    assert.equal(job.effective.service_tier, 'fast');
    assert.ok(args.includes('service_tier="fast"'));
    assert.equal(args.filter(a => a.startsWith('service_tier=')).length, 1);
    assert.ok(args.includes(`model_reasoning_effort="${job.effective.effort}"`));
    assert.deepEqual(jobs.view(job).effective, job.effective);
    assert.deepEqual(JSON.parse(fs.readFileSync(path.join(jobs.directory(job), 'job.json'), 'utf8')).effective, job.effective);
  }
  assert.equal(jobs.get(normal.job_id).effective.service_tier, 'flex');
  assert.equal(jobs.get(normal.job_id).effective.effort, 'max');
  release(jobs); await settle(jobs);
});

test('mode 3 gpt 2 gives exactly two of three concurrent xhigh jobs max effort', async t => {
  const { config, base } = sandbox(), session = 'session-max';
  level(config, session, { gpt: 2, mode: 3 });
  const jobs = await heldManager(t, config, path.join(base, 'max.log'));
  const views = Array.from({ length: 4 }, (_, i) => jobs.submit(request(`max-${i}`, { session, profile: 'high-xhigh' })));
  await until(() => running(jobs).length === 3);
  assert.deepEqual(running(jobs).map(j => j.effective.effort), ['max', 'max', 'xhigh']);
  for (const job of running(jobs)) {
    assert.equal(job.effective.slot_class, 'xhigh');
    const args = jobs.commands.get(job.task.task_id).args;
    assert.ok(args.includes(`model_reasoning_effort="${job.effective.effort}"`));
    assert.equal(args.filter(a => a.startsWith('model_reasoning_effort=')).length, 1);
  }
  assert.equal(jobs.get(views[2].job_id).effective.service_tier, null);
  assert.equal(jobs.get(views[0].job_id).effective.service_tier, null);
  release(jobs, [views[0]]);
  await until(() => jobs.get(views[3].job_id).status === 'running');
  assert.equal(jobs.get(views[0].job_id).status, 'completed');
  assert.equal(jobs.get(views[3].job_id).effective.effort, 'max');
  assert.equal(running(jobs).filter(j => j.effective.effort === 'max').length, 2);
  release(jobs); await settle(jobs);
});

test('missing session is unlimited and resubmissions remain idempotent across sessions', async t => {
  const { config, base } = sandbox();
  const jobs = await heldManager(t, config, path.join(base, 'identity.log'));
  const bare = request('bare'), scoped = request('scoped', { session: 'session-identity' });
  const first = jobs.submit(bare), second = jobs.submit(request('bare-queued')), named = jobs.submit(scoped);
  assert.equal(first.session, 'default');
  assert.equal(first.warning, 'session missing: pass your orchestrator session id to get per-session pools');
  assert.equal(named.warning, undefined);
  assert.equal(first.effective, null);
  assert.equal(named.session, scoped.session);
  assert.equal(jobs.submit(bare).job_id, first.job_id);
  assert.equal(jobs.submit(scoped).job_id, named.job_id);
  assert.equal(jobs.submit(bare).reused, true);
  assert.equal(jobs.submit(scoped).reused, true);
  assert.equal(jobs.submit({ ...bare, session: 'session-identity' }).job_id, first.job_id);
  assert.equal(jobs.submit({ ...scoped, session: 'session-changed' }).job_id, named.job_id);
  assert.equal(jobs.submit({ ...scoped, session: undefined }).warning, first.warning);
  assert.throws(() => jobs.submit({ ...scoped, session: 'session-changed', goal: 'different' }), /different input/);
  const legacy = Task.parse(bare);
  delete legacy.network;
  delete legacy.family; // the default GPT family is left out of the hash so older jobs stay idempotent
  assert.equal(Object.hasOwn(legacy, 'session'), false);
  const expectedHash = crypto.createHash('sha256').update(JSON.stringify(legacy)).digest('hex');
  assert.equal(jobs.get(first.job_id).request_hash, expectedHash);
  for (const session of ['short', 'bad_session', '../escape', 'x'.repeat(65), '한글세션아이디']) {
    assert.throws(() => Task.parse({ ...bare, session }));
  }
  for (const session of ['A1234567', 'x'.repeat(64)]) assert.equal(Task.parse({ ...bare, session }).session, session);
  await until(() => running(jobs).length === 3);
  assert.equal(jobs.get(second.job_id).status, 'running');
  release(jobs); await settle(jobs);
  const reopened = await manager(config, 50, path.join(base, 'reopen.log'));
  t.after(() => reopened.close());
  assert.equal(reopened.submit(bare).job_id, first.job_id);
  assert.equal(reopened.submit(scoped).job_id, named.job_id);
});

test('global write overlap serializes conflicting writes across sessions', async t => {
  const { config, base } = sandbox();
  const jobs = await heldManager(t, config, path.join(base, 'global.log'));
  const write = (id, session, allowed_files) => jobs.submit(request(id, { session, allowed_files, mode: 'workspace-write', profile: 'mid-high' }));
  const a = write('global-a', 'session-a', ['src']);
  const b = write('global-b', 'session-b', ['src/file.rs']);
  const c = write('global-c', 'session-c', ['docs']);
  await until(() => running(jobs).length === 2);
  assert.equal(jobs.get(b.job_id).status, 'queued');
  assert.equal(jobs.get(c.job_id).status, 'running');
  release(jobs, [a]);
  await until(() => jobs.get(b.job_id).status === 'running');
  assert.ok(jobs.get(b.job_id).started_at >= jobs.get(a.job_id).finished_at);
  release(jobs); await settle(jobs);
});

test('FIFO stays within a class and capacity-only writes do not reserve files globally', async t => {
  const { config, base } = sandbox();
  const jobs = await heldManager(t, config, path.join(base, 'fifo-global.log'));
  const a = jobs.submit(request('busy', { session: 'session-a' }));
  const b = jobs.submit(request('older-write', { session: 'session-a', mode: 'workspace-write', allowed_files: ['src'] }));
  const c = jobs.submit(request('free-class', { session: 'session-a', profile: 'mid-high' }));
  const d = jobs.submit(request('later-write', { session: 'session-b', mode: 'workspace-write', allowed_files: ['src/x.rs'] }));
  const e = jobs.submit(request('independent', { session: 'session-c' }));
  await until(() => running(jobs).length === 4);
  assert.equal(jobs.get(e.job_id).status, 'running');
  assert.equal(jobs.get(b.job_id).status, 'queued');
  for (const v of [c, d]) assert.equal(jobs.get(v.job_id).status, 'running');
  release(jobs, [a]);
  await until(() => jobs.get(a.job_id).status === 'completed');
  assert.equal(jobs.get(c.job_id).status, 'running');
  assert.equal(jobs.get(b.job_id).status, 'queued');
  release(jobs, [d]);
  await until(() => jobs.get(b.job_id).status === 'running');
  assert.ok(jobs.get(b.job_id).started_at >= jobs.get(d.job_id).finished_at);
  release(jobs); await settle(jobs);
});

// Scheduler-only regressions use controlled completions, so they also run in
// sandboxes that deny child processes. The integration tests above still spawn.
const tick = () => new Promise(resolve => setImmediate(resolve));
const identity = { processStart: pid => pid === process.pid ? '1' : null };
function probeManager(t, config, options = {}) {
  const jobs = new Jobs(config, { ...identity, ...options }), releases = new Map();
  jobs.launches = new Map();
  jobs.run = async job => {
    jobs.launches.set(job.id, commandFor(config, { ...job.task, profile: job.profile_name }, jobs.directory(job), job.session_id, job.effective));
    job.status = 'running'; job.started_at = new Date().toISOString(); jobs.save(job);
    await new Promise(resolve => releases.set(job.id, resolve));
    releases.delete(job.id);
    job.status = job.stop_status ?? 'completed'; job.finished_at = new Date().toISOString(); jobs.save(job);
  };
  jobs.finish = async view => { releases.get(view.job_id)(); await tick(); };
  t.after(async () => {
    const closing = jobs.close();
    for (const resolve of releases.values()) resolve();
    await closing;
  });
  return jobs;
}

test('in-process: missing sessions are unlimited, warn, and still serialize overlapping writes', async t => {
  const { config } = sandbox();
  // Even a stale default level file must not limit or change unscoped jobs.
  level(config, 'default', { gpt: 0, mode: 2 });
  const jobs = probeManager(t, config);
  const views = Array.from({ length: 8 }, (_, i) => jobs.submit(request(`unscoped-${i}`, { profile: i < 4 ? 'mid-high' : 'high-xhigh' })));
  const write = id => jobs.submit(request(id, { mode: 'workspace-write', allowed_files: ['same.rs'] }));
  const first = write('unscoped-first'), second = write('unscoped-second');
  for (const v of [...views, first, second]) assert.equal(v.warning, 'session missing: pass your orchestrator session id to get per-session pools');
  await tick();
  assert.equal(running(jobs).length, 9);
  assert.ok(views.every(v => jobs.get(v.job_id).effective.service_tier === null));
  assert.equal(jobs.get(second.job_id).status, 'queued');
  await jobs.finish(first);
  assert.equal(jobs.get(second.job_id).status, 'running');
});

test('in-process: write submission rejects a registered project overlapping workflow home', t => {
  const { config, project } = sandbox();
  config.workflowHome = path.join(project, 'workflow');
  const jobs = probeManager(t, config);
  const submit = () => jobs.submit(request('write-home', { mode: 'workspace-write', allowed_files: ['out'] }));
  assert.throws(submit, /Editing is not allowed/);
  config.projects.named = path.join(config.workflowHome, 'internal');
  fs.mkdirSync(config.projects.named, { recursive: true });
  assert.throws(submit, /Editing is not allowed/);
  assert.equal(jobs.jobs.size, 0);
});

test('in-process: capacity FIFO is per session and class in both directions', async t => {
  const { config } = sandbox(), jobs = probeManager(t, config);
  const high = Array.from({ length: 4 }, (_, i) => jobs.submit(request(`high-${i}`, { session: 'session-high', profile: 'mid-high' })));
  const freeXhigh = jobs.submit(request('free-xhigh', { session: 'session-high' }));
  const xhigh = Array.from({ length: 3 }, (_, i) => jobs.submit(request(`xhigh-${i}`, { session: 'session-xhigh' })));
  const freeHigh = jobs.submit(request('free-high', { session: 'session-xhigh', profile: 'mid-high' }));
  await tick();
  for (const v of [freeXhigh, freeHigh]) assert.equal(jobs.get(v.job_id).status, 'running');
  for (const v of [...high.slice(2), ...xhigh.slice(1)]) assert.equal(jobs.get(v.job_id).status, 'queued');
  await jobs.finish(high[0]);
  assert.equal(jobs.get(high[2].job_id).status, 'running');
  assert.equal(jobs.get(high[3].job_id).status, 'queued');
  await jobs.finish(xhigh[0]);
  assert.equal(jobs.get(xhigh[1].job_id).status, 'running');
  assert.equal(jobs.get(xhigh[2].job_id).status, 'queued');
});

test('in-process: overlap conflicts skip only the writer and preserve overlap wait ordering', async t => {
  const { config } = sandbox(), jobs = probeManager(t, config);
  const write = (id, session, allowed_files) => jobs.submit(request(id, { session, allowed_files, mode: 'workspace-write', profile: 'mid-high' }));
  const first = write('owner', 'session-owner', ['a']);
  const blocked = write('blocked', 'session-waiter', ['a', 'b']);
  const read = jobs.submit(request('same-class-read', { session: 'session-waiter', profile: 'mid-high' }));
  const disjoint = write('same-class-disjoint', 'session-waiter', ['c']);
  const later = write('overlap-chain', 'session-later', ['b']);
  await tick();
  for (const v of [read, disjoint]) assert.equal(jobs.get(v.job_id).status, 'running');
  for (const v of [blocked, later]) assert.equal(jobs.get(v.job_id).status, 'queued');
  await jobs.finish(read); // Make room while the overlap still exists.
  assert.equal(jobs.get(blocked.job_id).status, 'queued');
  await jobs.finish(first);
  assert.equal(jobs.get(blocked.job_id).status, 'running');
  assert.equal(jobs.get(later.job_id).status, 'queued');
  await jobs.finish(blocked);
  assert.equal(jobs.get(later.job_id).status, 'running');
});

test('in-process: capacity-only waiting writes do not reserve files across sessions', async t => {
  const { config } = sandbox(), jobs = probeManager(t, config);
  const busy = jobs.submit(request('capacity-busy', { session: 'session-busy' }));
  const write = (id, session) => jobs.submit(request(id, { session, mode: 'workspace-write', allowed_files: ['src'] }));
  const waiting = write('capacity-wait', 'session-busy'), other = write('other-write', 'session-other');
  await tick();
  assert.equal(jobs.get(waiting.job_id).status, 'queued');
  assert.equal(jobs.get(other.job_id).status, 'running');
  await jobs.finish(busy);
  assert.equal(jobs.get(waiting.job_id).status, 'queued');
  await jobs.finish(other);
  assert.equal(jobs.get(waiting.job_id).status, 'running');
});

test('in-process: session never affects idempotency or reassigns an existing job', async t => {
  const { config } = sandbox(), jobs = probeManager(t, config);
  const original = request('identity-fixed', { session: 'session-original' });
  const first = jobs.submit(original), hash = jobs.get(first.job_id).request_hash;
  for (const session of [undefined, 'session-new']) {
    const reused = jobs.submit({ ...original, session });
    assert.equal(reused.job_id, first.job_id);
    assert.equal(reused.reused, true);
    assert.equal(reused.session, 'session-original');
    assert.equal(jobs.get(first.job_id).request_hash, hash);
    if (!session) assert.equal(reused.warning, 'session missing: pass your orchestrator session id to get per-session pools');
  }
  const canonical = Task.parse(original);
  delete canonical.network; delete canonical.session; delete canonical.family;
  assert.equal(hash, crypto.createHash('sha256').update(JSON.stringify(canonical)).digest('hex'));
  assert.throws(() => jobs.submit({ ...original, session: 'session-new', goal: 'changed' }), /different input/);
  await tick();
  assert.equal(running(jobs).length, 1);
});

test('in-process: restart resumes queued jobs, interrupts active jobs, and migrates session hashes', async t => {
  const { config } = sandbox(), previous = new Jobs(config, identity);
  t.after(() => { if (!previous.closed) return previous.close(); });
  const queuedTask = request('restored-queued', { session: 'session-restored' });
  const queued = previous.submit(queuedTask), cancelled = previous.submit(request('restored-cancel', { session: 'session-restored' }));
  fs.writeFileSync(path.join(previous.directory(previous.get(cancelled.job_id)), 'cancel.request.json'), '{}');
  const activeViews = ['running', 'cancelling', 'timing_out'].map(status => {
    const view = previous.submit(request(`restored-${status}`));
    const job = previous.get(view.job_id);
    job.status = status; job.pid = null; previous.save(job);
    return view;
  });
  const legacy = Task.parse(queuedTask); delete legacy.network;
  const saved = previous.get(queued.job_id);
  saved.request_hash = crypto.createHash('sha256').update(JSON.stringify(legacy)).digest('hex'); previous.save(saved);
  // Simulate a stopped manager without its graceful-close cancellation path.
  previous.closed = true; previous.unlock();
  const jobs = probeManager(t, config);
  assert.equal(jobs.get(queued.job_id).status, 'queued');
  for (const view of activeViews) assert.equal(jobs.get(view.job_id).status, 'interrupted');
  // No new submission is needed to start a restored queue.
  await tick();
  assert.equal(jobs.get(queued.job_id).status, 'running');
  assert.equal(jobs.get(cancelled.job_id).status, 'cancelled');
  assert.equal(jobs.launches.size, 1);
  assert.notEqual(jobs.get(queued.job_id).request_hash, saved.request_hash);
  const reused = jobs.submit({ ...queuedTask, session: 'session-new' });
  assert.equal(reused.job_id, queued.job_id);
  assert.equal(reused.reused, true);
});

test('in-process: a legacy PID without creation time is interrupted and does not block the queue', async t => {
  const { config } = sandbox(), previous = new Jobs(config, identity);
  t.after(() => { if (!previous.closed) return previous.close(); });
  const orphan = previous.submit(request('orphan')), queued = previous.submit(request('orphan-queue'));
  const old = previous.get(orphan.job_id); old.status = 'running'; old.pid = process.pid; previous.save(old);
  previous.closed = true; previous.unlock();
  const jobs = probeManager(t, config);
  await tick();
  assert.equal(jobs.get(orphan.job_id).status, 'interrupted');
  assert.equal(jobs.launches.size, 1);
  assert.equal(jobs.get(queued.job_id).status, 'running');
});

test('in-process: mode 3 preserves explicit max profiles even above the upgrade quota', async t => {
  const { config } = sandbox(), session = 'session-explicit-max';
  level(config, session, { gpt: 3, mode: 3 });
  const jobs = probeManager(t, config);
  const views = Array.from({ length: 3 }, (_, i) => jobs.submit(request(`explicit-${i}`, { session, profile: 'high-max' })));
  const xhigh = jobs.submit(request('plain-xhigh', { session }));
  await tick();
  assert.equal(running(jobs).length, 4);
  for (const v of views) {
    const job = jobs.get(v.job_id);
    assert.deepEqual(job.effective, { effort: 'max', service_tier: 'flex', slot_class: 'xhigh', model: 'gpt-1-high' });
    assert.ok(jobs.launches.get(job.id).args.includes('model_reasoning_effort="max"'));
  }
  assert.equal(jobs.get(xhigh.job_id).effective.effort, 'xhigh');
  await jobs.finish(views[0]); await jobs.finish(views[1]);
  const upgraded = jobs.submit(request('upgrade-after-release', { session }));
  await tick();
  assert.equal(jobs.get(upgraded.job_id).effective.effort, 'max');
});

test('in-process: invalid pool config fails in the constructor before acquiring a lock', async t => {
  const { config } = sandbox();
  for (const pools of [null, true, [], 'bad', { levels: null }, { levels: [] }, { levels: new Array(4) },
    { levels: Array.from({ length: 4 }, () => ({ high: -1, xhigh: 1 })) },
    { levels: Array.from({ length: 4 }, () => ({ high: 1.5, xhigh: 1 })) }]) {
    assert.throws(() => new Jobs({ ...config, pools }), /pools/);
    assert.equal(fs.existsSync(path.join(config.stateDir, 'manager.lock')), false);
  }
  const jobs = probeManager(t, config);
  assert.ok(jobs);
});

test('in-process: scheduled drain errors are logged and retried after config recovery', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const messages = [];
  t.mock.method(process.stderr, 'write', chunk => { messages.push(String(chunk)); return true; });
  const { config } = sandbox(), jobs = probeManager(t, config);
  config.pools = { levels: [] };
  const queued = jobs.submit(request('retry-error', { session: 'session-error' }));
  await tick(); // The submit-triggered setImmediate must catch the error.
  assert.equal(jobs.get(queued.job_id).status, 'queued');
  assert.equal(messages.filter(m => m.includes('Drain failed: pools.levels')).length, 1);
  t.mock.timers.tick(5000); // The retry timer must also catch the error.
  assert.equal(messages.filter(m => m.includes('Drain failed: pools.levels')).length, 2);
  delete config.pools;
  t.mock.timers.tick(5000);
  assert.equal(jobs.get(queued.job_id).status, 'running');
});

test('in-process: queued cancellation bypasses capacity and releases overlap reservations immediately', async t => {
  const { config } = sandbox(), jobs = probeManager(t, config);
  const write = (id, session, allowed_files) => jobs.submit(request(id, { session, allowed_files, mode: 'workspace-write' }));
  const owner = write('cancel-owner', 'session-owner', ['a']);
  const blocked = write('cancel-overlap', 'session-blocked', ['a', 'b']);
  const later = write('cancel-later', 'session-later', ['b']);
  const busy = jobs.submit(request('cancel-busy', { session: 'session-busy' }));
  const full = jobs.submit(request('cancel-full', { session: 'session-busy' }));
  await tick();
  for (const v of [blocked, later, full]) assert.equal(jobs.get(v.job_id).status, 'queued');
  for (const v of [blocked, full]) fs.writeFileSync(path.join(jobs.directory(jobs.get(v.job_id)), 'cancel.request.json'), '{}');
  jobs.drain();
  for (const v of [blocked, full]) {
    const job = jobs.get(v.job_id);
    assert.equal(job.status, 'cancelled');
    assert.ok(job.finished_at);
    assert.equal(job.started_at, undefined);
    assert.equal(jobs.launches.has(v.job_id), false);
  }
  for (const v of [owner, busy, later]) assert.equal(jobs.get(v.job_id).status, 'running');
});

test('atomicJson retries a rename that Windows refuses while the target is open', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-atomic-'));
  const file = path.join(dir, 'job.json');
  let calls = 0;
  const rename = (from, to) => {
    calls += 1;
    if (calls < 3) throw Object.assign(new Error('EPERM: operation not permitted, rename'), { code: 'EPERM' });
    fs.renameSync(from, to);
  };
  atomicJson(file, { ok: true }, { rename });
  assert.equal(calls, 3);
  assert.deepEqual(JSON.parse(fs.readFileSync(file, 'utf8')), { ok: true });
  assert.deepEqual(fs.readdirSync(dir), ['job.json']);
});

test('atomicJson gives up after its attempts and removes the temp file', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-atomic-'));
  const rename = () => { throw Object.assign(new Error('EBUSY'), { code: 'EBUSY' }); };
  assert.throws(() => atomicJson(path.join(dir, 'job.json'), {}, { rename, attempts: 3 }), { code: 'EBUSY' });
  assert.deepEqual(fs.readdirSync(dir), []);
  const other = () => { throw Object.assign(new Error('ENOENT'), { code: 'ENOENT' }); };
  let calls = 0;
  assert.throws(() => atomicJson(path.join(dir, 'job.json'), {}, { rename: (...a) => { calls += 1; other(...a); } }), { code: 'ENOENT' });
  assert.equal(calls, 1);
});

test('atomicJson succeeds while another process briefly holds job.json open', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-atomic-'));
  const file = path.join(dir, 'job.json');
  fs.writeFileSync(file, '{}');
  const { spawn } = await import('node:child_process');
  const holder = spawn(process.execPath, ['-e', `const fs=require('fs');const fd=fs.openSync(${JSON.stringify(file)},'r');console.log('open');setTimeout(()=>fs.closeSync(fd),300)`], { stdio: ['ignore', 'pipe', 'inherit'] });
  await new Promise(resolve => holder.stdout.once('data', resolve));
  atomicJson(file, { saved: 1 });
  assert.deepEqual(JSON.parse(fs.readFileSync(file, 'utf8')), { saved: 1 });
  await new Promise(resolve => holder.once('close', resolve));
});

test('workflow home supplies bridge defaults and TOML overrides', t => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-config-'));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const defaults = loadConfig(home, testDocuments);
  assert.deepEqual(defaults.allowedRoots, []);
  assert.deepEqual(defaults.projects, {});
  assert.deepEqual(Object.keys(defaults.models), ['high', 'mid', 'low']);
  const file = path.join(home, 'config.toml');
  fs.writeFileSync(file, '[bridge]\nallowed_roots = ["~/projects"]\n[bridge.projects]\nsample = "~/projects/sample"\n[bridge.models]\nsmall = "example-id"\n');
  const config = loadConfig(home, testDocuments);
  assert.equal(config.stateDir, path.join(home, 'state', 'bridge'));
  assert.deepEqual(config.allowedRoots, [path.join(fs.realpathSync.native(os.homedir()), 'projects')]);
  assert.deepEqual(config.projects, {sample:path.join(os.homedir(),'projects','sample')});
  assert.deepEqual(config.models, {small:'example-id'});
  fs.writeFileSync(file, '[bridge]\nallowed_roots = "bad"\n');
  assert.throws(() => loadConfig(home, testDocuments));
});

test('allowed roots reject protected locations, parents and junction aliases', () => {
  const home = os.homedir(), wf = path.join(home, 'tooling', 'workflow');
  fs.mkdirSync(wf, { recursive: true });
  const load = root => {
    fs.writeFileSync(path.join(wf, 'config.toml'), '[bridge]\nallowed_roots = [' + JSON.stringify(root) + ']\n');
    return loadConfig(wf, testDocuments);
  };
  const startup = path.join(process.env.APPDATA, 'Microsoft/Windows/Start Menu/Programs/Startup');
  const denied = [wf, path.join(wf, 'bin'), path.dirname(wf), home, path.parse(home).root, startup,
    process.env.APPDATA, process.env.LOCALAPPDATA, path.join(home, 'Documents'),
    ...['.wf', '.claude', '.codex', '.agents', 'Documents/WindowsPowerShell', 'Documents/PowerShell']
      .map(p => path.join(home, p, 'nested'))];
  const alias = path.join(home, 'alias');
  fs.symlinkSync(wf, alias, process.platform === 'win32' ? 'junction' : 'dir');
  denied.push(alias, path.join(alias, 'future'));
  if (process.platform === 'win32') denied.push(wf.toUpperCase());
  for (const root of denied) assert.throws(() => load(root), error => error.message.includes(root));
  const normal = path.join(home, 'projects');
  fs.mkdirSync(normal, { recursive: true });
  const config = load(normal);
  assert.deepEqual(config.allowedRoots, [fs.realpathSync.native(normal)]);
  for (const root of [wf, alias, path.dirname(wf), path.join(wf, 'bin')]) assert.ok(writeDenied(config, root));
  assert.equal(writeDenied(config, normal), false);
});
