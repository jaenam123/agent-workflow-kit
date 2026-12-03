import './test-home.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fork } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { atomicJson, limits, info } from '../src/jobs.mjs';

const fixture = fileURLToPath(new URL('./shared-client.mjs', import.meta.url));
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
async function until(check) {
  for (let i = 0; i < 600; i++) { if (check()) return; await sleep(25); }
  throw new Error('Test condition timed out');
}
async function setup(t, extra = {}) {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-shared-')));
  const project = path.join(base, 'project'), stateDir = path.join(base, 'state');
  fs.mkdirSync(project); fs.mkdirSync(stateDir);
  const config = { stateDir, projects: { named: project }, allowedRoots: [base],
    profiles: { 'high-xhigh': { model: 'gpt-1-high', effort: 'xhigh' } }, defaultProfile: 'high-xhigh', ...extra };
  const configPath = path.join(base, 'config.json');
  fs.writeFileSync(configPath, JSON.stringify(config));
  const clients = [];
  t.after(() => {
    for (const name of fs.readdirSync(stateDir).filter(name => /^[0-9a-f-]{36}$/.test(name))) {
      fs.writeFileSync(path.join(stateDir, name, 'release'), '');
    }
  });
  for (let i = 0; i < 3; i++) {
    const proc = fork(fixture, [configPath], { windowsHide: true, stdio: ['ignore', 'ignore', 'pipe', 'ipc'] });
    const pending = new Map();
    let next = 0, stderr = '';
    proc.stderr.on('data', chunk => { stderr += chunk; });
    const ready = new Promise((resolve, reject) => {
      proc.once('message', resolve); proc.once('error', reject);
      proc.once('exit', () => reject(new Error(`Client exited before ready: ${stderr}`)));
    });
    proc.on('message', message => {
      const handlers = pending.get(message.id);
      if (!handlers) return;
      pending.delete(message.id);
      if (message.error) handlers.reject(new Error(message.error)); else handlers.resolve(message.result);
    });
    proc.on('exit', () => {
      for (const handlers of pending.values()) handlers.reject(new Error(`Client exited: ${stderr}`));
      pending.clear();
    });
    const client = { proc, submit: task => new Promise((resolve, reject) => {
      const id = ++next; pending.set(id, { resolve, reject }); proc.send({ id, task });
    }) };
    clients.push(client);
    t.after(() => { if (proc.exitCode === null) proc.kill(); });
    await ready;
  }
  const job = id => JSON.parse(fs.readFileSync(path.join(stateDir, id, 'job.json'), 'utf8'));
  const finish = async ids => until(() => ids.every(id => ['completed', 'cancelled', 'failed'].includes(job(id).status)));
  const owner = () => JSON.parse(fs.readFileSync(path.join(stateDir, 'manager.lock'), 'utf8')).pid;
  const close = async () => {
    for (const { proc } of clients) if (proc.exitCode === null) proc.send({ close: true });
    await until(() => clients.every(({ proc }) => proc.exitCode !== null));
  };
  return { config, stateDir, clients, job, finish, owner, close };
}
const task = (id, extra = {}) => ({ project: 'named', task_id: id, profile: 'high-xhigh', goal: 'test', acceptance_criteria: ['test'], ...extra });
function level(env, session, gpt) {
  fs.mkdirSync(path.join(env.stateDir, 'sessions'), { recursive: true });
  atomicJson(path.join(env.stateDir, 'sessions', `${session}.json`), { gpt, mode: 1 });
}
function release(env, views) {
  for (const v of views) fs.writeFileSync(path.join(env.stateDir, v.job_id, 'release'), '');
}
function events(env) {
  const log = path.join(env.stateDir, 'run.log');
  return fs.existsSync(log) ? fs.readFileSync(log, 'utf8').trim().split('\n').filter(Boolean).map(line => line.split(' ')) : [];
}
function peak(env) {
  let active = 0, max = 0;
  for (const [kind] of events(env)) { active += kind === 'start' ? 1 : -1; max = Math.max(max, active); }
  return max;
}

test('per-session pools ignore legacy concurrency configuration and files', () => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-legacy-'));
  fs.writeFileSync(path.join(base, 'concurrency.json'), JSON.stringify({ level: 3 }));
  const config = { concurrency: { unlimited: true, baseRead: 99, baseWrite: 99, maxLevel: 99 } };
  assert.deepEqual(limits(config, base), { session: 'default', gpt: null, mode: 1, high: null, xhigh: null });
  assert.deepEqual(limits(config, base, 'session-legacy'), { session: 'session-legacy', gpt: 0, mode: 1, high: 2, xhigh: 1 });
  assert.deepEqual(info(config, base).pools.levels, [{ high: 2, xhigh: 1 }, { high: 3, xhigh: 2 }, { high: 3, xhigh: 3 }, { high: 4, xhigh: 4 }]);
  assert.equal(Object.hasOwn(info(config, base), 'concurrency'), false);
});

test('three independent Claude connections reach twelve concurrent High reads in three gpt 3 sessions', async t => {
  const env = await setup(t, { testDuration: 'hold' });
  for (let i = 0; i < 3; i++) level(env, `session-${i}`, 3);
  const views = await Promise.all(Array.from({ length: 12 }, (_, i) => env.clients[i % 3].submit(task(`high-r${i}`, { session: `session-${i % 3}` }))));
  await until(() => events(env).filter(([kind]) => kind === 'start').length === 12);
  assert.equal(new Set(views.map(v => v.job_id)).size, 12);
  assert.ok(views.every(v => env.job(v.job_id).profile_name === 'high-xhigh'));
  release(env, views);
  await env.finish(views.map(v => v.job_id));
  assert.equal(peak(env), 12);
  assert.ok(views.every(v => env.job(v.job_id).status === 'completed'));
  await env.close();
});

test('cross-process submissions with same task id are idempotent and reject conflicts', async t => {
  const env = await setup(t);
  const views = await Promise.all(Array.from({ length: 12 }, (_, i) => env.clients[i % 3].submit(task('same', { session: `session-${i}` }))));
  assert.equal(new Set(views.map(v => v.job_id)).size, 1);
  await assert.rejects(env.clients[1].submit(task('same', { goal: 'different' })), /different input/);
  await env.finish([views[0].job_id]);
  await env.close();
});

test('disjoint High writes run across session pools; overlapping writes still wait globally', async t => {
  const env = await setup(t, { testDuration: 'hold' });
  const views = await Promise.all(Array.from({ length: 8 }, (_, i) => env.clients[i % 3].submit(task(`write-${i}`,
    { session: `session-write-${i}`, mode: 'workspace-write', allowed_files: [`file-${i}.rs`] }))));
  await until(() => events(env).filter(([kind]) => kind === 'start').length === 8);
  const blocked = await env.clients[1].submit(task('overlap', { session: 'session-overlap', mode: 'workspace-write', allowed_files: ['file-0.rs'] }));
  assert.equal(env.job(blocked.job_id).status, 'queued');
  release(env, [...views, blocked]);
  await env.finish([...views.map(v => v.job_id), blocked.job_id]);
  assert.equal(peak(env), 8);
  assert.ok(env.job(blocked.job_id).started_at >= env.job(views[0].job_id).finished_at);
  await env.close();
});

test('disconnecting scheduler connection drains other sessions workers and accepts a successor', async t => {
  const env = await setup(t, { testDuration: 800 });
  const first = await env.clients[0].submit(task('first', { session: 'session-first' }));
  await until(() => env.job(first.job_id).status === 'running');
  const second = await env.clients[1].submit(task('second', { session: 'session-second' }));
  const owner = env.clients.find(c => c.proc.pid === env.owner());
  owner.proc.send({ close: true });
  await env.finish([first.job_id, second.job_id]);
  await until(() => owner.proc.exitCode !== null);
  assert.equal(env.job(second.job_id).status, 'completed');
  const survivor = env.clients.find(c => c !== owner);
  const next = await survivor.submit(task('next'));
  await env.finish([next.job_id]);
  assert.equal(env.job(next.job_id).status, 'completed');
  await env.close();
});

test('cross-session cancel requests do not cancel other workers', async t => {
  const env = await setup(t, { testDuration: 1000 });
  const a = await env.clients[0].submit(task('cancel-a', { session: 'session-a' }));
  const b = await env.clients[1].submit(task('keep-b', { session: 'session-b' }));
  await until(() => env.job(a.job_id).status === 'running' && env.job(b.job_id).status === 'running');
  fs.writeFileSync(path.join(env.stateDir, a.job_id, 'cancel.request.json'), '{}');
  await env.finish([a.job_id, b.job_id]);
  assert.equal(env.job(a.job_id).status, 'cancelled');
  assert.equal(env.job(b.job_id).status, 'completed');
  await env.close();
});
