import './test-home.mjs';
import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { Jobs, Task, classifyTransient } from '../src/jobs.mjs';
import { SharedJobs } from '../src/shared-jobs.mjs';
import { identityReader } from '../src/process-identity.mjs';
import { startScheduler } from '../src/scheduler.mjs';
import { snapshotSensitive } from '../src/sensitive-files.mjs';

function sandbox() {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'scheduler-')));
  const project = path.join(base, 'project'), stateDir = path.join(base, 'state');
  fs.mkdirSync(project);
  return { stateDir, projects: { example: project }, defaultProfile: 'core',
    profiles: { core: { model: 'gpt-1-high', effort: 'high' } } };
}
const task = (id = 'original') => ({ project: 'example', task_id: id, goal: 'Finish the original task',
  mode: 'workspace-write', allowed_files: ['src'], session: 'session-123', role: 'impl-main', acceptance_criteria: ['verified'] });
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
async function until(check, ms = 10000) {
  const end = Date.now() + ms;
  while (!await check()) { if (Date.now() >= end) throw new Error('Condition timed out'); await wait(20); }
}
function controlled(t, config = sandbox(), processStart = pid => pid === process.pid ? '101' : null) {
  const jobs = new Jobs(config, { processStart });
  jobs.run = async job => {
    if (job.task.mode === 'workspace-write') fs.writeFileSync(path.join(jobs.directory(job), 'sensitive-before.json'),
      JSON.stringify(snapshotSensitive(job.project_root)));
    job.status = 'running'; job.started_at = new Date().toISOString(); jobs.save(job);
  };
  t.after(() => jobs.closed || jobs.close());
  return jobs;
}
const saved = (jobs, job) => JSON.parse(fs.readFileSync(path.join(jobs.directory(job), 'job.json'), 'utf8'));
function running(jobs, input = task()) {
  const job = jobs.get(jobs.submit(input).job_id);
  jobs.drain(); return job;
}
function request(jobs, job, overrides = {}) {
  const dir = jobs.directory(job);
  const payload = { nonce: crypto.randomUUID(), requested_at: new Date().toISOString(), job_started_at: job.started_at,
    events_size: fs.statSync(path.join(dir, 'events.jsonl'), { throwIfNoEntry: false })?.size ?? 0,
    verdict: 'stalled', evidence: [], summary: 'Edited two files', snapshot: '', ...overrides };
  fs.writeFileSync(path.join(dir, 'supervise.request.json'), JSON.stringify(payload));
  return payload;
}
function crash(jobs) {
  jobs.closed = true; clearInterval(jobs.tickTimer); clearTimeout(jobs.redrain); jobs.unlock();
}
function fail(jobs, job, message) {
  fs.appendFileSync(path.join(jobs.directory(job), 'events.jsonl'), JSON.stringify({ type: 'error', message }) + '\n');
  jobs.readEvents(job, true); jobs.finish(job, 1);
}
function watch(jobs, job, verdict = 'stalled') {
  const req = request(jobs, job, { verdict });
  jobs.tick();
  assert.equal(job.stop_status, verdict);
  jobs.finish(job, null);
  assert.equal(saved(jobs, job).status, verdict);
  return req;
}

test('contract: supervise stops the job, records pending, resumes once and ignores a consumed request on restart', t => {
  const config = sandbox(), manager = controlled(t, config);
  const parent = running(manager, task('x'.repeat(80)));
  parent.session_id = crypto.randomUUID();
  const req = watch(manager, parent);
  assert.deepEqual(saved(manager, parent).recovery, { kind: 'watchdog', pending: true, verdict: 'stalled' });
  assert.ok(fs.existsSync(path.join(manager.directory(parent), 'supervise.request.' + req.nonce + '.done')));
  crash(manager);
  const jobs = controlled(t, config);
  jobs.tick();
  const restored = jobs.get(parent.id), child = jobs.get(restored.recovery.child_job_id);
  assert.equal(child.task.task_id, 'x'.repeat(76) + '-r1');
  assert.equal(child.recovery_of, parent.id);
  assert.equal(child.task.resume_job_id, parent.id);
  assert.equal(child.session_id, parent.session_id);
  assert.deepEqual(child.effective, parent.effective);
  for (const k of ['mode', 'allowed_files', 'session', 'role', 'acceptance_criteria', 'timeout_seconds'])
    assert.deepEqual(child.task[k], parent.task[k]);
  assert.equal(child.task.goal, 'Continue the same task. The supervisor stopped the previous attempt because: stalled. Progress so far: Edited two files. Files may be half-written: re-check them before continuing. Do not repeat the pattern above; if you cannot proceed, report blocked with the reason.\n\n' + parent.task.goal);
  assert.equal(restored.recovery.pending, false);
  assert.match(jobs.result(child.id).follow_up_note, /single follow-up/);
  assert.throws(() => jobs.submit({ ...task('manual'), resume_job_id: parent.id }), /one follow-up/);
  request(jobs, restored, req);
  jobs.tick();
  assert.equal(jobs.jobs.size, 2);
  assert.ok(!fs.existsSync(path.join(jobs.directory(restored), 'supervise.request.json')));
  watch(jobs, child, 'looping');
  assert.match(child.final_report, /watchdog recovery budget exhausted/);
});

test('contract: stale event size and stale started_at independently discard a request', t => {
  const jobs = controlled(t), job = running(jobs);
  request(jobs, job);
  fs.writeFileSync(path.join(jobs.directory(job), 'events.jsonl'), '{}\n');
  jobs.tick();
  request(jobs, job, { job_started_at: 'older' });
  jobs.tick();
  assert.equal(job.status, 'running');
  assert.ok(!fs.existsSync(path.join(jobs.directory(job), 'supervise.request.json')));
  const log = fs.readFileSync(path.join(jobs.state, 'scheduler.log'), 'utf8');
  assert.equal(log.match(/stale request/g).length, 2);
});

test('a late sensitive receipt cancels pending recovery before enqueue', t => {
  const jobs = controlled(t), job = running(jobs);
  t.mock.timers.enable({ apis: ['Date'], now: Date.now() });
  fail(jobs, job, '429 rate limit');
  assert.ok(job.recovery.pending);
  fs.writeFileSync(path.join(job.project_root, '.envrc'), 'fixture');
  t.mock.timers.tick(60_000);
  assert.equal(jobs.result(job.id).sensitive_review_status, 'changed');
  jobs.tickJobs();
  assert.equal(jobs.jobs.size, 1);
  const disk = saved(jobs, job);
  assert.equal(disk.status, 'blocked');
  assert.equal(disk.recovery_skipped, 'sensitive_review');
  assert.equal(disk.recovery.pending, false);
  assert.equal(jobs.result(job.id).sensitive_exit_audit.sensitive_review_status, 'clean');
});

test('a recovery result retains a changed parent audit when the child audit is clean', t => {
  const config = sandbox(), first = controlled(t, config), parent = running(first);
  t.mock.timers.enable({ apis: ['Date'], now: Date.now() });
  watch(first, parent);
  first.tickJobs();
  const child = first.get(parent.recovery.child_job_id);
  assert.equal(saved(first, child).parent_sensitive_audits[0].sensitive_review_status, 'clean');
  first.finish(child, 1, 'fixture exit');
  assert.equal(child.sensitive_audit.sensitive_review_status, 'clean');
  fs.writeFileSync(path.join(parent.project_root, '.envrc'), 'fixture');
  t.mock.timers.tick(60_000);
  assert.equal(first.result(parent.id).sensitive_review_status, 'changed');
  fs.unlinkSync(path.join(parent.project_root, '.envrc'));
  const result = first.result(child.id);
  assert.equal(result.status, 'blocked');
  assert.equal(result.execution_status, 'failed');
  assert.equal(result.sensitive_review_status, 'changed');
  assert.deepEqual(result.sensitive_changes, ['.envrc']);
  assert.equal(result.parent_sensitive_audits[0].job_id, parent.id);
  assert.equal(result.parent_sensitive_audits[0].sensitive_review_status, 'changed');

  // Restart from a child record written before parent audits were carried.
  delete child.parent_sensitive_audits;
  first.save(child);
  crash(first);
  const restored = controlled(t, config);
  assert.equal(saved(restored, child).parent_sensitive_audits[0].sensitive_review_status, 'changed');
  assert.equal(restored.result(child.id).sensitive_review_status, 'changed');
});

test('a recovery already queued when a parent finding arrives is blocked before launch', t => {
  const jobs = controlled(t), parent = running(jobs);
  t.mock.timers.enable({ apis: ['Date'], now: Date.now() });
  watch(jobs, parent);
  jobs.safeDrain = () => {};
  jobs.tickJobs();
  const child = jobs.get(parent.recovery.child_job_id);
  assert.equal(child.status, 'queued');
  fs.writeFileSync(path.join(parent.project_root, '.envrc'), 'fixture');
  t.mock.timers.tick(60_000);
  assert.equal(jobs.result(parent.id).status, 'blocked');
  jobs.drain();
  assert.equal(child.started_at, undefined);
  assert.equal(child.status, 'blocked');
  assert.equal(saved(jobs, child).parent_sensitive_audits[0].sensitive_review_status, 'changed');
});

test('contract: no thread ID starts fresh and watchdog then transient uses both original-job budgets', t => {
  const config = sandbox(); config.supervision = { streamRetrySeconds: 0 };
  const jobs = controlled(t, config), root = running(jobs);
  watch(jobs, root, 'looping'); jobs.tick();
  const first = jobs.get(root.recovery.child_job_id);
  assert.equal(first.task.resume_job_id, undefined);
  assert.equal(first.recovery_of, root.id);
  fail(jobs, first, '502 Bad Gateway'); jobs.tick();
  const second = jobs.get(first.recovery.child_job_id);
  assert.equal(second.task.task_id, 'original-r2');
  assert.equal(second.recovery_of, first.id);
  fail(jobs, second, '503 Service Unavailable');
  assert.equal(second.final_report, 'same transient error twice: 503 Service Unavailable');
  jobs.tick(); assert.equal(jobs.jobs.size, 3);
});

test('contract: enqueue validation failure clears pending and explains final outcome', t => {
  const jobs = controlled(t), job = running(jobs);
  watch(jobs, job);
  job.session_id = 'malformed-thread';
  jobs.tick();
  const disk = saved(jobs, job);
  assert.equal(disk.recovery.pending, false);
  assert.equal(disk.recovery.child_job_id, undefined);
  assert.match(disk.final_report, /verified session ID; no automatic recovery$/);
});

test('contract: final transient and pending are in the first terminal save and restart re-arms the delay', async t => {
  const config = sandbox(); config.supervision = { tickMs: 20, streamRetrySeconds: 0.25 };
  const first = controlled(t, config), job = running(first), terminalSaves = [];
  const save = first.save.bind(first);
  first.save = j => { save(j); if (j.status === 'failed') terminalSaves.push(saved(first, j)); };
  fail(first, job, 'Reconnecting... 5/5 network unavailable');
  assert.equal(terminalSaves.length, 1);
  const retry = terminalSaves[0].recovery;
  assert.equal(retry.kind, 'transient'); assert.equal(retry.pending, true); assert.ok(Date.parse(retry.retry_at) > Date.now());
  assert.equal(first.isIdle(), false);
  crash(first);
  const next = controlled(t, config), restored = next.get(job.id);
  next.tick(); assert.equal(restored.recovery.child_job_id, undefined);
  await until(() => restored.recovery.child_job_id);
  const child = next.get(restored.recovery.child_job_id);
  assert.ok(Date.parse(child.created_at) >= Date.parse(retry.retry_at));
  fail(next, child, '429 rate limit');
  assert.match(child.final_report, /transient recovery budget exhausted/);
});

test('contract: final event determines retry and the two delay classes are distinct', t => {
  const jobs = controlled(t), job = running(jobs);
  const check = (messages, key) => {
    for (const message of messages) assert.equal(classifyTransient(message)?.[2], key, message);
  };
  check(['stream disconnected', 'Reconnecting... 5/5', '503 Service Unavailable', 'ECONNRESET'], 'streamRetrySeconds');
  check(['429', 'rate limit', 'high demand', 'at capacity'], 'capacityRetrySeconds');
  check(['preceded Reconnecting... 5/5', 'Reconnecting... 2/5', '502 disk full', 'ECONNREFUSED'], undefined);
  fail(jobs, job, 'permanent error');
  assert.equal(job.recovery, undefined);
  const capacity = running(jobs, task('capacity'));
  const start = Date.now(); fail(jobs, capacity, '429');
  assert.ok(Date.parse(capacity.recovery.retry_at) >= start + 600000);
  assert.equal(jobs.supervision.streamRetrySeconds, 120);
});

test('contract: Reconnecting then turn.completed and exit zero completes a valid worker report', t => {
  const jobs = controlled(t), job = running(jobs), dir = jobs.directory(job);
  fs.writeFileSync(path.join(dir, 'events.jsonl'), '{"type":"error","message":"Reconnecting... 5/5"}\n');
  jobs.readEvents(job); assert.match(job.runtime_error, /Reconnecting/);
  fs.appendFileSync(path.join(dir, 'events.jsonl'), '{"type":"turn.completed","usage":{}}\n');
  fs.writeFileSync(path.join(dir, 'worker-report.json'), JSON.stringify({ reported_status: 'completed', summary: 'ok',
    artifacts: [], tests: [], unresolved_issues: [] }));
  jobs.readEvents(job, true); jobs.finish(job, 0);
  assert.equal(saved(jobs, job).status, 'completed');
  assert.equal(job.runtime_error, undefined); assert.equal(job.recovery, undefined);
});

test('contract: 4 h default, 12 h maximum, and elapsed wall-clock ceiling', t => {
  assert.equal(Task.parse(task()).timeout_seconds, 14400);
  assert.equal(Task.parse({ ...task(), timeout_seconds: 43200 }).timeout_seconds, 43200);
  assert.throws(() => Task.parse({ ...task(), timeout_seconds: 43201 }));
  const jobs = controlled(t), job = running(jobs);
  job.started_at = new Date(Date.now() - 14400001).toISOString();
  jobs.tick(); jobs.finish(job, null);
  assert.equal(job.status, 'timed_out'); assert.equal(job.recovery, undefined);
});

test('contract: previous default ceiling remains idempotent for a pre-v2 job', t => {
  const config = sandbox(), before = controlled(t, config), input = task();
  const old = before.get(before.submit({ ...input, timeout_seconds: 900 }).job_id);
  delete old.bridge_version; before.save(old); crash(before);
  const jobs = controlled(t, config);
  assert.equal(jobs.submit(input).job_id, old.id);
  assert.throws(() => jobs.submit({ ...input, timeout_seconds: 14400 }), /different input/);
  assert.throws(() => jobs.submit({ ...input, goal: 'different' }), /different input/);
});

test('contract: manager.lock rejects a matching live identity and takes over a reused PID', t => {
  const config = sandbox(), current = controlled(t, config);
  const lock = path.join(current.state, 'manager.lock');
  assert.throws(() => new Jobs(config, { processStart: () => '101' }), /already using/);
  const record = JSON.parse(fs.readFileSync(lock, 'utf8'));
  crash(current);
  fs.writeFileSync(lock, JSON.stringify({ ...record, process_start_time: '100' }));
  const successor = controlled(t, config);
  assert.equal(JSON.parse(fs.readFileSync(lock, 'utf8')).token, successor.lockToken);
});

test('contract: restart adopts by PID and creation time, blocks only overlapping files and finalizes from the report', t => {
  const config = sandbox(), before = controlled(t, config), original = running(before);
  original.pid = 999999; original.process_start_time = '987'; before.save(original); crash(before);
  let alive = true;
  const jobs = controlled(t, config, pid => pid === 999999 && alive ? '987' : '101');
  const orphan = jobs.get(original.id);
  assert.equal(orphan.status, 'running');
  assert.throws(() => jobs.submit(task('overlaps')), /overlap a live adopted/);
  assert.doesNotThrow(() => jobs.submit({ ...task('disjoint'), allowed_files: ['test'] }));
  fs.writeFileSync(path.join(jobs.directory(orphan), 'worker-report.json'), JSON.stringify({ reported_status: 'blocked',
    summary: 'needs input', artifacts: [], tests: [], unresolved_issues: [] }));
  alive = false; jobs.tick();
  assert.equal(orphan.status, 'blocked'); assert.equal(orphan.exit_code, null);
  assert.doesNotThrow(() => jobs.submit(task('released')));
});

function raw(address, input) {
  return new Promise((resolve, reject) => {
    const socket = net.createConnection(address);
    let data = '';
    socket.on('error', reject);
    socket.on('connect', () => socket.write(JSON.stringify(input) + '\n'));
    socket.on('data', chunk => { data += chunk; });
    socket.on('end', () => resolve(JSON.parse(data)));
  });
}
test('contract: IPC dispatcher authenticates before parsing tasks and drain retains pending recovery', async t => {
  const jobs = controlled(t), shared = new SharedJobs(jobs.config, { owner: 'resident' });
  const token = crypto.randomBytes(32).toString('hex');
  shared.token = token; shared.jobs = jobs;
  await assert.rejects(shared.dispatch({ type: 'ping' }), /Unauthorized/);
  await assert.rejects(shared.dispatch({ type: 'submit', task: {} }), /Unauthorized/);
  assert.deepEqual(await shared.dispatch({ type: 'ping', token }), shared.ping());
  const job = running(jobs); fail(jobs, job, '429');
  assert.deepEqual((await shared.dispatch({ type: 'restart', force: true, token })).jobs, [job.id]);
  assert.equal(shared.draining, false);
  await shared.dispatch({ type: 'drain', token });
  await assert.rejects(shared.dispatch({ type: 'submit', task: task('late'), token }), /draining/);
  assert.equal(job.recovery.pending, true);
  const status = await shared.dispatch({ type: 'restart', force: true, yes: true, token });
  assert.equal(status.restarting, true);
  assert.equal(saved(jobs, job).recovery.pending, false);
});

test('contract: a crash between child and parent saves repairs the link without a second child', t => {
  const config = sandbox(), jobs = controlled(t, config), parent = running(jobs);
  watch(jobs, parent);
  const pending = saved(jobs, parent);
  jobs.tick(); const childId = parent.recovery.child_job_id;
  fs.writeFileSync(path.join(jobs.directory(parent), 'job.json'), JSON.stringify(pending));
  crash(jobs);
  const next = controlled(t, config); next.tick();
  assert.equal(next.get(parent.id).recovery.child_job_id, childId);
  assert.equal(next.jobs.size, 2);
});

test('contract: fallback keeps ownership for a delayed retry and releases it when fully drained', async t => {
  const jobs = controlled(t), fallback = new SharedJobs(jobs.config);
  let releases = 0;
  fallback.jobs = jobs; fallback.server = { close: () => { releases++; } };
  const job = running(jobs); fail(jobs, job, 'stream disconnected');
  await wait(0);
  fallback.checkIdle(); assert.equal(releases, 0);
  assert.equal(fallback.jobs, jobs);
  job.recovery.pending = false; jobs.save(job);
  fallback.checkIdle(); await wait(0);
  assert.equal(releases, 1); assert.equal(fallback.jobs, null);
  assert.ok(!fs.existsSync(path.join(jobs.state, 'manager.lock')));
});

test('native worker: watchdog stop launches one child whose Reconnecting then completed turn succeeds', async t => {
  const config = sandbox(); config.supervision = { tickMs: 30 };
  const fake = fileURLToPath(new URL('./fake-worker.mjs', import.meta.url));
  const jobs = await Jobs.open(config, { commandFor: (_c, task, dir) => ({ command: process.execPath,
    args: [fake, dir, task.task_id.endsWith('-r1') ? 'reconnect' : 'hold', path.join(config.stateDir, 'test.log')] }) });
  t.after(() => jobs.close());
  const parent = jobs.get(jobs.submit(task()).job_id);
  await until(() => parent.session_id && parent.progress);
  request(jobs, parent);
  await until(() => parent.recovery?.child_job_id);
  const child = jobs.get(parent.recovery.child_job_id);
  await until(() => child.finished_at);
  assert.equal(parent.status, 'stalled'); assert.equal(child.status, 'completed');
  assert.equal(child.exit_code, 0); assert.equal(child.recovery, undefined);
});
test('native IPC: resident owns an authenticated pipe, supports drain and restarts only after confirmation for force', async t => {
  const config = sandbox(), scheduler = await startScheduler(config);
  t.after(() => scheduler.close());
  const shared = scheduler.shared;
  assert.equal(await startScheduler(config), null);
  assert.match((await raw(shared.address, { type: 'ping' })).error, /Unauthorized/);
  assert.match((await raw(shared.address, { type: 'submit', task: task(), token: 'wrong' })).error, /Unauthorized/);
  const metadata = JSON.parse(fs.readFileSync(path.join(config.stateDir, 'scheduler.json'), 'utf8'));
  assert.deepEqual(await shared.request({ type: 'ping' }),
    { ok: true, owner: 'resident', pid: metadata.pid, nonce: metadata.nonce, version: metadata.version });
  assert.equal(metadata.pid, process.pid); assert.match(metadata.process_start_time, /^\d+$/);
  assert.equal((await shared.request({ type: 'restart', force: true })).requires_yes, true);
  assert.equal((await shared.request({ type: 'status' })).draining, false);
  assert.equal((await shared.request({ type: 'drain' })).draining, true);
  await assert.rejects(shared.submit(task()), /draining/);
  await shared.request({ type: 'restart' }); await scheduler.close();
  assert.ok(!fs.existsSync(path.join(config.stateDir, 'manager.lock')));
});

test('native IPC: resident waits for fallback, which drains its worker and relinquishes the pipe', async t => {
  const config = sandbox(), fake = fileURLToPath(new URL('./fake-worker.mjs', import.meta.url));
  const fallback = new SharedJobs(config, { commandFor: (_c, _t, dir) => ({ command: process.execPath,
    args: [fake, dir, 'hold', path.join(config.stateDir, 'test.log')] }) });
  const view = await fallback.submit(task());
  const dir = path.join(config.stateDir, view.job_id);
  t.after(async () => { fs.writeFileSync(path.join(dir, 'release'), ''); await fallback.close(); });
  assert.equal((await fallback.request({ type: 'ping' })).owner, 'fallback');
  const starting = startScheduler(config, fallback.options);
  await until(() => fallback.draining);
  const retry = fallback.submit(task('handoff-retry'));
  fs.writeFileSync(path.join(dir, 'release'), '');
  const resident = await starting;
  t.after(() => resident.close());
  const accepted = await retry;
  fs.writeFileSync(path.join(config.stateDir, accepted.job_id, 'release'), '');
  assert.equal((await fallback.request({ type: 'ping' })).owner, 'resident');
  assert.equal(fallback.jobs, null);
  assert.equal(JSON.parse(fs.readFileSync(path.join(dir, 'job.json'))).status, 'completed');
});

test('workflow pipe refuses an authenticated v1 frame and never contacts the legacy listener', async t => {
  const config = sandbox(), shared = new SharedJobs(config, {owner: 'resident', processStart: () => '101'});
  const key = crypto.createHash('sha256').update((process.platform === 'win32' ?
    fs.realpathSync.native(config.stateDir).toLowerCase() : fs.realpathSync.native(config.stateDir))).digest('hex').slice(0, 24);
  assert.ok(shared.address.includes('wf-bridge-v1-' + key));
  assert.equal(shared.residentAddress, shared.address + '-resident');
  let legacyConnections = 0;
  const legacy = net.createServer(socket => { legacyConnections++; socket.destroy(); });
  await new Promise((resolve, reject) => legacy.once('error', reject).listen(shared.address.replace('wf-bridge-v1-', 'claude-codex-'), resolve));
  t.after(() => new Promise(resolve => legacy.close(resolve)));
  const token = crypto.randomBytes(32).toString('hex');
  fs.writeFileSync(path.join(config.stateDir,'scheduler.token'), token);
  await shared.listen();
  t.after(() => shared.close());
  assert.match((await raw(shared.address,{type:'ping', token})).error,/Unsupported scheduler protocol/);
  assert.match((await raw(shared.address,{type:'submit', protocol:2, token, task:task()})).error,/Unsupported scheduler protocol/);
  assert.equal(shared.jobs.jobs.size, 0);
  assert.equal((await shared.request({type:'ping'})).owner,'resident');
  assert.equal(legacyConnections,0);
  assert.equal(shared.legacyReply(Object.assign(new Error('Unknown handoff'), {fromScheduler:true})),true);
  assert.match(fs.readFileSync(path.join(config.stateDir,'scheduler.log'),'utf8'), /legacy.*Unknown handoff/);
});
test('synthetic completed job restores its report', t => {
  const config = sandbox();
  const fixture = fileURLToPath(new URL('./fixtures/history/',import.meta.url));
  fs.cpSync(fixture,config.stateDir,{recursive:true});
  const jobs = controlled(t,config);
  assert.equal(jobs.jobs.size,1);
  for (const job of jobs.jobs.values()) {
    const historical = JSON.parse(fs.readFileSync(path.join(fixture,job.id,'job.json'),'utf8'));
    assert.equal(job.status,historical.status);
    assert.deepEqual(job.report,historical.report);
    assert.deepEqual(job.recovery,historical.recovery);
    assert.equal(jobs.view(job).final,true);
  }
});
test('Node consumes a request published by the Rust watchdog', t => {
  const jobs = controlled(t), job = running(jobs);
  const fixture = fileURLToPath(new URL('./fixtures/supervise.request.json', import.meta.url));
  const payload = JSON.parse(fs.readFileSync(fixture, 'utf8'));
  payload.job_started_at = job.started_at;
  fs.writeFileSync(path.join(jobs.directory(job), 'supervise.request.json'), JSON.stringify(payload));
  jobs.tick();
  assert.equal(job.stop_status,'stalled');
  assert.ok(fs.existsSync(path.join(jobs.directory(job),'supervise.request.' + job.supervision_request.nonce + '.done')));
});
test('looping accepts later growth and rejects truncation', t => {
  const jobs = controlled(t), job = running(jobs);
  request(jobs,job,{verdict:'looping',events_size:15}); jobs.tick();
  assert.equal(job.status,'running');
  request(jobs,job,{verdict:'looping'});
  fs.writeFileSync(path.join(jobs.directory(job),'events.jsonl'),'{}\n');
  jobs.tick(); assert.equal(job.stop_status,'looping');
});
test('denied identity is a nonmatch and concurrent PID lookups share work', async () => {
  let reads = 0;
  const denied = identityReader(async () => { reads++; throw Object.assign(new Error('denied'),{code:'EACCES'}); });
  assert.deepEqual(await Promise.all([denied(process.pid),denied(process.pid)]),[null,null]);
  assert.equal(reads,1);
  await denied(process.pid);
  assert.equal(reads,2);
});
test('event checkpoint failure and a broken scheduler log do not end a worker', t => {
  const jobs = controlled(t), job = running(jobs);
  fs.writeFileSync(path.join(jobs.directory(job),'events.jsonl'),'{"type":"turn.completed"}\n');
  const save = jobs.save;
  jobs.save = () => { throw new Error('sharing violation'); };
  jobs.readEvents(job);
  assert.match(fs.readFileSync(path.join(jobs.state,'scheduler.log'),'utf8'),/event save failed.*sharing violation/);
  assert.equal(job.status,'running');
  jobs.save = save;
  const log = path.join(jobs.state,'scheduler.log');
  fs.unlinkSync(log); fs.mkdirSync(log);
  fs.mkdirSync(path.join(jobs.directory(job),'supervise.request.json'));
  return assert.doesNotReject(jobs.tick());
});
test('recovery preserves long goals and status reports when to follow a child', async t => {
  for (const length of [15500,16000]) {
    const jobs = controlled(t), original = 'x'.repeat(length), parent = running(jobs,{...task(),goal:original});
    request(jobs,parent,{summary:'s'.repeat(4000)});
    jobs.tick(); jobs.finish(parent,null);
    assert.equal(jobs.result(parent.id).final,false);
    const waiting = jobs.status(parent.id,1);
    setImmediate(() => jobs.tick());
    const status = await waiting;
    assert.ok(status.recovery.child_job_id);
    assert.equal(status.final,false);
    const child = jobs.get(status.recovery.child_job_id);
    assert.ok(child.task.goal.endsWith(original));
    assert.ok(child.task.goal.length <= 16000);
    assert.equal(Task.safeParse(child.task).success,true);
  }
});
test('tick retries an overdue local stop', async t => {
  const jobs = controlled(t), job = running(jobs);
  let attempts = 0;
  jobs.terminateWorker = async () => { attempts++; };
  await jobs.stop(job,'timed_out');
  jobs.tick(); assert.equal(attempts,1);
  job.stop_requested_at = new Date(Date.now()-121000).toISOString();
  jobs.tick(); assert.equal(attempts,2);
});
test('restart leaves a queued job durable and restores it queued', async t => {
  const config = sandbox(), jobs = controlled(t,config), shared = new SharedJobs(config,{owner:'resident'});
  jobs.drain = () => {};
  const view = jobs.submit(task());
  shared.jobs = jobs; shared.token = 'test';
  const reply = await shared.dispatch({type:'restart',token:'test'});
  assert.deepEqual(reply.jobs,[]);
  assert.equal(jobs.isIdle(),true);
  await shared.close();
  const next = controlled(t,config);
  assert.equal(next.get(view.job_id).status,'queued');
});
test('client follows a draining fallback and submits only to a resident', async () => {
  const shared = new SharedJobs(sandbox());
  const calls = [];
  shared.request = async input => {
    calls.push(input);
    if (calls.length === 1) throw Object.assign(new Error('Scheduler is draining'),{owner:'fallback',fromScheduler:true});
    if (input.type === 'ping') return {owner:calls.length === 2 ? 'fallback' : 'resident'};
    assert.ok(input.resident_only);
    return {job_id:'accepted'};
  };
  assert.equal((await shared.submit(task())).job_id,'accepted');
  assert.deepEqual(calls.map(c => c.type),['submit','ping','ping','submit']);
});

test('wire dispatch refuses old protocol peers before queuing and accepts v3', async t => {
  const jobs = controlled(t), shared = new SharedJobs(jobs.config);
  shared.token = 'fake';
  shared.jobs = jobs;
  await assert.rejects(shared.dispatch({type:'ping',token:'fake'},false,true),/Unsupported scheduler protocol/);
  await assert.rejects(shared.dispatch({type:'submit',token:'fake',protocol:2,task:task()},false,true),/Unsupported scheduler protocol/);
  assert.equal(jobs.jobs.size, 0);
  assert.equal((await shared.dispatch({type:'ping',token:'fake',protocol:3},false,true)).owner,'fallback');
  assert.equal(shared.legacyReply(Object.assign(new Error('unknown command'),{fromScheduler:true})),true);
  assert.match(fs.readFileSync(path.join(jobs.state,'scheduler.log'),'utf8'),/Waiting for legacy scheduler owner: unknown command/);
});
