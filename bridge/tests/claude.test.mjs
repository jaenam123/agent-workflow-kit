import { testDocuments } from './test-home.mjs';
import test from 'node:test';
import childProcess from 'node:child_process';
import { EventEmitter } from 'node:events';
import { syncBuiltinESMExports } from 'node:module';
import { PassThrough } from 'node:stream';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { loadConfig } from '../src/config.mjs';
import { commandFor, Jobs } from '../src/jobs.mjs';
import { claudeEnvironment, claudeTraitRoles } from '../src/claude.mjs';
import { snapshotSensitive } from '../src/sensitive-files.mjs';

const session = 'session-families';
const rolesDir = fileURLToPath(new URL('../src/roles/', import.meta.url));
// The default slots route role review-main to the high-effort review-sub slot.
const reviewer = { effort: 'high', role: 'reviewer' };
const request = (id, extra = {}) => ({ project: 'example', task_id: id, session, family: 'claude',
  goal: id, acceptance_criteria: ['Return findings'], role: 'review-main', ...extra });
const fixture = `
let prompt = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', part => { prompt += part; });
process.stdin.on('end', () => {
  const id = /Task ID: ([^.]+)/.exec(prompt)[1];
  console.error('fake claude ' + id);
  if (id.startsWith('wait')) return setInterval(() => {}, 1000);
  if (id === 'bad-json') return console.log('invalid JSON');
  if (id === 'exit-error') { process.exitCode = 3; return; }
  if (id === 'reported-error') return console.log(JSON.stringify({ is_error: true, result: 'CLI refused' }));
  if (id === 'change-sensitive') require('node:fs').writeFileSync('CLAUDE.md', 'fixture change');
  const envKeys = Object.keys(process.env).filter(k => /^(ANTHROPIC_|CLAUDE_CODE_|CLAUDECODE$|OTEL_)/i.test(k));
  console.log(JSON.stringify({ type: 'result', subtype: 'success', is_error: false,
    permission_denials: id === 'denied' ? [{ tool_name: 'Write', tool_use_id: 'test-id' }] : [],
    usage: { input_tokens: 17, output_tokens: 3 },
    result: JSON.stringify({ args: process.argv.slice(2), prompt, cwd: process.cwd(), worker: process.env.WF_WORKER, envKeys,
      configDir: process.env.CLAUDE_CONFIG_DIR ?? null }) }));
});
`;

function setup(t, { enabled = true, shim = true, timeoutScale, claudeOptions = '', workflowName = 'wf' } = {}) {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-claude-')));
  const home = path.join(base, workflowName), project = path.join(base, 'project'), bin = path.join(base, 'bin');
  for (const dir of [path.join(home, 'presets'), project, bin]) fs.mkdirSync(dir, { recursive: true });
  const oldPath = process.env.PATH;
  process.env.PATH = bin;
  if (shim) {
    if (process.platform === 'win32') {
      const pkg = path.join(bin, 'node_modules', '@anthropic-ai', 'claude-code');
      fs.mkdirSync(pkg, { recursive: true });
      fs.writeFileSync(path.join(pkg, 'cli.js'), fixture);
      fs.writeFileSync(path.join(bin, 'claude.cmd'), '@"' + process.execPath + '" "%~dp0node_modules\\@anthropic-ai\\claude-code\\cli.js" %*\r\n');
    } else fs.writeFileSync(path.join(bin, 'claude'), '#!' + process.execPath + '\n' + fixture, { mode: 0o755 });
  }
  const registry = path.join(home, 'presets', 'models.toml');
  const setModels = id => fs.writeFileSync(registry, `[gpt]\nmid = "codex-test"\n[claude]\nopus = "${id}"\ncustom_Key = "other"\n`);
  setModels('claude-one');
  fs.writeFileSync(path.join(home, 'config.toml'), '[bridge]\n' + (enabled ? 'claude_workers = true\n' : '') +
    '[bridge.projects]\nexample = "../project"\n[claude]\n' + claudeOptions);
  const config = loadConfig(home, testDocuments);
  const jobs = new Jobs(config, { processStart: pid => pid === process.pid ? '1' : null, timeoutScale });
  t.after(async () => {
    try { await jobs.close(); }
    finally { process.env.PATH = oldPath; fs.rmSync(base, { recursive: true, force: true }); }
  });
  const sessions = path.join(config.stateDir, 'sessions');
  fs.mkdirSync(sessions);
  const setSlots = (claude, gpt, field = 'claude_slots') => fs.writeFileSync(path.join(sessions, session + '.json'),
    JSON.stringify({ panel: true, [field]: claude, gpt_slots: gpt }));
  setSlots([{ model: 'custom_Key', trait: 'impl-main', effort: 'high' }, { model: 'fable', trait: 'review-sub', effort: 'high' }],
    [{ model: 'terra', trait: 'review-main', effort: 'high', fast: false }]);
  return { jobs, project, setModels, setSlots };
}

function checkArgs(args, config, id, network, domains = [], budget, { effort, role } = {}) {
  const value = flag => {
    assert.equal(args.filter(arg => arg === flag).length, 1, flag);
    return args[args.indexOf(flag) + 1];
  };
  const allowed = ['Read', 'Grep', 'Glob'];
  if (network) allowed.push('WebSearch');
  const tools = [...allowed];
  if (network && domains.length) {
    tools.push('WebFetch');
    allowed.push(...domains.map(d => `WebFetch(domain:${d})`));
  }
  assert.deepEqual(value('--allowedTools').split(',').sort(), allowed.sort());
  assert.deepEqual(value('--tools').split(',').sort(), tools.sort());
  for (const [flag, arg] of Object.entries({ '--setting-sources': 'user', '--permission-mode': 'dontAsk',
    '--output-format': 'json', '--model': id })) assert.equal(value(flag), arg);
  for (const flag of ['-p', '--strict-mcp-config', '--disable-slash-commands', '--no-session-persistence'])
    assert.ok(args.includes(flag), flag);
  for (const flag of ['--mcp-config', '--bare', '--max-turns']) assert.ok(!args.includes(flag), flag);
  assert.equal(JSON.parse(value('--settings')).disableAllHooks, true);
  if (budget === undefined) assert.ok(!args.includes('--max-budget-usd'));
  else assert.equal(value('--max-budget-usd'), String(budget));
  if (effort === undefined) assert.ok(!args.includes('--effort'));
  else assert.equal(value('--effort'), effort);
  if (role === undefined) assert.ok(!args.includes('--append-system-prompt-file'));
  else assert.equal(value('--append-system-prompt-file'), path.join(rolesDir, role + '.md'));
  // A role only appends; it never replaces the CLI's own system prompt.
  for (const flag of ['--system-prompt', '--system-prompt-file', '--append-system-prompt']) assert.ok(!args.includes(flag), flag);
  value('--disallowedTools');
  const denied = [];
  for (const arg of args.slice(args.indexOf('--disallowedTools') + 1)) {
    if (arg.startsWith('-')) break;
    denied.push(arg);
  }
  const secretDirs = ['.claude', '.codex', '.ssh', '.aws', '.config/gh'];
  for (const rule of ['Bash', 'Edit', 'Write', 'NotebookEdit', 'Task', 'PowerShell', 'MultiEdit',
    'Read(**/.env)', 'Read(**/.env.*)', ...secretDirs.map(dir => `Read(~/${dir}/**)`)]) assert.ok(denied.includes(rule), rule);
  for (const dir of [config.workflowHome, process.env.WF_HOME, ...secretDirs.map(d => path.join(os.homedir(), d))])
    assert.ok(deniesDirectory(args, dir), 'absolute deny for ' + dir);
  assert.ok(deniesDirectory(args, fs.realpathSync.native(config.workflowHome)), 'absolute deny for physical workflow home');
}

test('Claude uses family slots, live registry, restricted tools, cwd, stdin and evidence', async t => {
  const { jobs, project, setModels } = setup(t);
  for (const key of ['ANTHROPIC_TEST_MARKER', 'CLAUDE_CODE_TEST_MARKER', 'CLAUDECODE', 'OTEL_TEST_MARKER']) {
    const prior = process.env[key];
    process.env[key] = 'fixture';
    t.after(() => { if (prior === undefined) delete process.env[key]; else process.env[key] = prior; });
  }
  jobs.restarting = true; // Observe both families before launching the fake worker.
  const gpt = jobs.submit(request('default-gpt', { family: undefined, model: 'sol' }));
  assert.equal(gpt.family, 'gpt');
  assert.equal(jobs.info(session).session.slots[0].model, 'mid');
  await jobs.stop(jobs.get(gpt.job_id), 'cancelled');
  jobs.restarting = false;
  for (const network of [false, true]) {
    const id = network ? 'claude-reloaded' : 'claude-one';
    setModels(id);
    const view = jobs.submit(request(id, { model: 'fable', network }));
    const state = await jobs.status(view.job_id, 15);
    assert.equal(state.status, 'completed', state.error ?? state.status);
    assert.equal(state.effective.model, id);
    assert.equal(state.effective.model_key, 'opus');
    assert.equal(state.effective.trait, 'review-sub');
    const result = jobs.result(view.job_id);
    const receipt = JSON.parse(result.report.summary);
    assert.equal(receipt.worker, '1');
    assert.deepEqual(receipt.envKeys, []);
    assert.deepEqual(result.usage, { input_tokens: 17, output_tokens: 3 });
    assert.equal(result.sensitive_review_status, 'clean');
    assert.equal(receipt.cwd, fs.realpathSync.native(project));
    assert.match(receipt.prompt, /USER-AUTHORIZED TASK:/);
    assert.match(receipt.prompt, /Worker slot trait: review-sub/);
    checkArgs(receipt.args, jobs.config, id, network, [], undefined, reviewer);
    assert.deepEqual(result.report.tests, []);
    assert.deepEqual(result.report.artifacts, []);
    assert.deepEqual(result.executed_commands, []);
    assert.match(fs.readFileSync(path.join(result.evidence_directory, 'stderr.log'), 'utf8'), /fake claude/);
  }
});

test('Claude grants only configured domains on network jobs and passes the optional budget', t => {
  const domains = ['docs.example.org', 'example.net'];
  const { jobs } = setup(t, { claudeOptions: 'claude_fetch_domains = ["docs.example.org", "example.net"]\nclaude_max_budget_usd = 0.5\n' });
  for (const network of [true, false]) {
    const task = request('domains', { network, mode: 'read-only' });
    const { args } = commandFor(jobs.config, task, '', undefined, { model: 'opus[1m]' });
    // No slot trait here, so the job's role review-main selects the reviewer prompt.
    checkArgs(args, jobs.config, 'opus[1m]', network, domains, 0.5, { role: 'reviewer' });
  }
});

test('Claude rejects malformed fetch domain rules', t => {
  const { jobs } = setup(t, { claudeOptions: 'claude_fetch_domains = ["example.org),WebFetch"]\n' });
  assert.throws(() => jobs.submit(request('bad-domain')), /literal domain name/);
});

test('Claude protects workflow directories containing spaces and permission-rule metacharacters', t => {
  const { jobs } = setup(t, { workflowName: 'wf [local] (test)' });
  const spec = commandFor(jobs.config, request('paths', { mode: 'read-only' }), '', undefined, { model: 'opus' });
  checkArgs(spec.args, jobs.config, 'opus', false, [], undefined, { role: 'reviewer' });
});

test('Claude drops inherited provider, telemetry and nested-session variables', () => {
  const env = claudeEnvironment({ PATH: 'bin', WF_WORKER: '0', ANTHROPIC_API_KEY: 'test',
    ANTHROPIC_BASE_URL: 'test', claude_code_test: 'test', CLAUDECODE: '1', OTEL_EXPORTER_TEST: 'test' });
  assert.deepEqual(env, { PATH: 'bin', WF_WORKER: '1', CODEX_PIPELINE_WORKER: '1' });
});

test('Claude checks all project settings files at submit and rechecks before spawn', async t => {
  const { jobs, project } = setup(t);
  fs.mkdirSync(path.join(project, '.claude'));
  for (const name of ['.claude/settings.json', '.claude/settings.local.json', '.mcp.json']) {
    const job = jobs.submit(request('queued-' + path.basename(name).replaceAll('.', '-')));
    const file = path.join(project, name);
    fs.writeFileSync(file, '{}');
    assert.throws(() => jobs.submit(request('refused')), /Claude worker refused project/);
    const state = await jobs.status(job.job_id, 15);
    assert.equal(state.status, 'failed');
    assert.match(state.error, /Claude worker refused project/);
    assert.equal(fs.readFileSync(path.join(jobs.result(job.job_id).evidence_directory, 'stderr.log'), 'utf8'), '');
    fs.unlinkSync(file);
  }
});

test('Claude can launch in a project with settings after an explicit opt-in', async t => {
  const { jobs, project } = setup(t, { claudeOptions: 'claude_workers_allow_project_settings = true\n' +
    'claude_fetch_domains = ["docs.example.org"]\nclaude_max_budget_usd = 0.5\n' });
  fs.writeFileSync(path.join(project, '.mcp.json'), '{}');
  const job = jobs.submit(request('opt-in', { network: true }));
  const state = await jobs.status(job.job_id, 15);
  assert.equal(state.status, 'completed', state.error);
  const receipt = JSON.parse(jobs.result(job.job_id).report.summary);
  checkArgs(receipt.args, jobs.config, 'claude-one', true, ['docs.example.org'], 0.5, reviewer);
});

test('Claude records denied tools, usage and sensitive changes from a fake CLI', async t => {
  const { jobs } = setup(t);
  for (const id of ['denied', 'change-sensitive']) {
    const job = jobs.submit(request(id));
    await jobs.status(job.job_id, 15);
    const result = jobs.result(job.job_id);
    assert.equal(result.status, 'blocked', result.error);
    assert.deepEqual(result.usage, { input_tokens: 17, output_tokens: 3 });
    if (id === 'denied') {
      assert.equal(result.blocked_reason, 'permission_denied');
      assert.match(result.report.unresolved_issues[0], /Write.*test-id/);
    } else {
      assert.equal(result.execution_status, 'completed');
      assert.equal(result.sensitive_review_status, 'changed');
      assert.deepEqual(result.sensitive_changes, ['CLAUDE.md']);
    }
  }
});

test('in-process Claude launch captures its baseline, records usage and blocks changes or denials', async t => {
  const { jobs, project } = setup(t, { claudeOptions: 'claude_workers_allow_project_settings = true\n' });
  fs.writeFileSync(path.join(project, '.mcp.json'), '{}');
  let deny;
  const usage = { input_tokens: 8, output_tokens: 4 };
  const spawn = t.mock.method(childProcess, 'spawn', (_cmd, args, options) => {
    checkArgs(args, jobs.config, 'claude-one', true, [], undefined, reviewer);
    assert.equal(options.env.WF_WORKER, '1');
    assert.equal(options.cwd, fs.realpathSync.native(project));
    const permission_denials = deny ? [{ tool_name: 'Read', tool_use_id: 'denied-test' }] : [];
    fs.writeSync(options.stdio[1], JSON.stringify({ result: 'test summary', permission_denials, usage }));
    if (!deny) fs.writeFileSync(path.join(options.cwd, 'AGENTS.md'), 'fixture');
    const child = new EventEmitter();
    child.stdin = new PassThrough();
    setImmediate(() => child.emit('close', deny ? 1 : 0));
    return child;
  });
  syncBuiltinESMExports();
  t.after(() => { spawn.mock.restore(); syncBuiltinESMExports(); });
  for (deny of [false, true]) {
    const job = jobs.submit(request(deny ? 'tool-denial' : 'audit-change', { network: true }));
    await jobs.status(job.job_id, 15);
    const result = jobs.result(job.job_id);
    assert.equal(result.status, 'blocked', result.error);
    assert.deepEqual(result.usage, usage);
    if (deny) {
      assert.equal(result.sensitive_review_status, 'clean');
      assert.equal(result.blocked_reason, 'permission_denied');
      assert.match(result.report.unresolved_issues[0], /Read.*denied-test/);
    } else {
      assert.equal(result.sensitive_review_status, 'changed');
      assert.equal(result.execution_status, 'completed');
      assert.deepEqual(result.sensitive_changes, ['AGENTS.md']);
    }
  }
});

test('Claude refuses disabled workers at submit', t => {
  const { jobs } = setup(t, { enabled: false });
  assert.throws(() => jobs.submit(request('disabled')), /claude_workers = true/);
  assert.equal(jobs.jobs.size, 0);
});

test('Claude refuses missing executable at submit', t => {
  const { jobs } = setup(t, { shim: false });
  assert.throws(() => jobs.submit(request('missing')), /claude.*PATH/i);
  assert.equal(jobs.jobs.size, 0);
});

test('Claude can resolve the packaged Windows executable without a shell', { skip: process.platform !== 'win32' }, t => {
  const { jobs } = setup(t);
  const dir = path.join(process.env.PATH, 'node_modules', '@anthropic-ai', 'claude-code', 'bin');
  fs.mkdirSync(dir);
  const native = path.join(dir, 'claude.exe');
  fs.writeFileSync(native, 'fixture');
  const spec = commandFor(jobs.config, request('packaged', { mode: 'read-only' }), '', undefined, { model: 'opus' });
  assert.equal(spec.command, native);
  assert.equal(spec.args[0], '-p');
});

test('write mode and unknown models fail before queueing', t => {
  const { jobs, setSlots } = setup(t);
  assert.throws(() => jobs.submit(request('write', { mode: 'workspace-write' })), /read-only.*workspace-write/);
  assert.throws(() => jobs.submit(request('wrong-family', { model: 'mid' })), /Available: opus, custom_Key/);
  setSlots([{ model: 'typo', effort: 'high' }], [{ model: 'oops', effort: 'high', fast: false }], 'claude');
  assert.throws(() => jobs.submit(request('bad-slot')), /typo.*Available: opus, custom_Key/);
  assert.throws(() => jobs.submit(request('bad-gpt-slot', { family: 'gpt' })), /oops.*Available: mid/);
  assert.equal(jobs.jobs.size, 0);
});

test('Claude records malformed JSON, CLI errors and nonzero exits as failures', async t => {
  const { jobs } = setup(t);
  for (const [id, message] of [['bad-json', /Invalid Claude result/], ['reported-error', /CLI refused/], ['exit-error', /exited 3/]]) {
    const job = jobs.submit(request(id));
    const state = await jobs.status(job.job_id, 15);
    assert.equal(state.status, 'failed');
    assert.match(state.error, message);
    assert.equal(jobs.result(job.job_id).report, null);
  }
});

test('running Claude workers honor deadlines and cancellation', async t => {
  const { jobs } = setup(t, { timeoutScale: 100 });
  const timed = jobs.submit(request('wait-timeout', { timeout_seconds: 30 }));
  assert.equal((await jobs.status(timed.job_id, 15)).status, 'timed_out');
  const cancelled = jobs.submit(request('wait-cancel'));
  jobs.drain();
  assert.equal(jobs.get(cancelled.job_id).status, 'running');
  await jobs.stop(jobs.get(cancelled.job_id), 'cancelled');
  assert.equal((await jobs.status(cancelled.job_id, 15)).status, 'cancelled');
});

test('in-process family queues keep separate capacity and parse only final Claude output', async t => {
  const { jobs, setModels, setSlots } = setup(t);
  setSlots([{ model: 'fable', trait: 'review-sub', effort: 'high' }],
    [{ model: 'terra', trait: 'review-main', effort: 'high', fast: false }]);
  const specs = new Map();
  jobs.run = async job => {
    job.status = 'running';
    job.started_at = new Date().toISOString();
    fs.writeFileSync(path.join(jobs.directory(job), 'sensitive-before.json'), JSON.stringify(snapshotSensitive(job.project_root)));
    specs.set(job.id, commandFor(jobs.config, job.task, jobs.directory(job), undefined, job.effective));
    jobs.save(job);
  };
  // Give the simulated GPT launch an entry point; no account or CLI is used.
  jobs.config.codexEntry = 'fixture.js';
  const submit = (id, extra) => jobs.get(jobs.submit(request(id, extra)).job_id);
  const first = submit('first', { model: 'fable' });
  const next = submit('next', { network: true });
  const gpt = submit('gpt', { family: 'gpt', model: 'sol' });
  jobs.drain();
  assert.deepEqual([first.status, next.status, gpt.status], ['running', 'queued', 'running']);
  assert.equal(first.effective.model_key, 'opus');
  assert.equal(first.effective.trait, 'review-sub');
  assert.equal(gpt.effective.model, 'codex-test');
  const args = specs.get(first.id).args;
  assert.equal(args[args.indexOf('--tools') + 1], 'Read,Grep,Glob');
  assert.equal(args[args.indexOf('--permission-mode') + 1], 'dontAsk');
  const output = (job, text) => fs.writeFileSync(path.join(jobs.directory(job), 'events.jsonl'), text);
  output(first, JSON.stringify({ result: 'summary from Claude' }, null, 2));
  jobs.readEvents(first);
  assert.equal(first.events_offset, undefined);
  jobs.finish(first, 0);
  assert.deepEqual(jobs.result(first.id).report, { summary: 'summary from Claude', artifacts: [], tests: [],
    unresolved_issues: [], reported_status: 'completed' });
  setModels('claude-after-edit');
  jobs.drain();
  const online = specs.get(next.id).args;
  assert.equal(online[online.indexOf('--model') + 1], 'claude-after-edit');
  checkArgs(online, jobs.config, 'claude-after-edit', true, [], undefined, reviewer);
  output(next, 'bad JSON');
  jobs.finish(next, 0);
  assert.equal(next.status, 'failed');
  assert.match(next.error, /Invalid Claude result/);
  jobs.finish(gpt, 1);
});

const efforts = ['low', 'medium', 'high', 'xhigh', 'max'];
// Pinned here, not derived from the module, so a changed mapping fails the test.
const traitRoles = { auto: undefined, 'debate-attack': 'critic', 'debate-defense': 'architect',
  'impl-main': 'architect', 'impl-sub': 'architect', 'review-main': 'reviewer', 'review-sub': 'reviewer',
  'research-main': 'researcher', 'research-sub': 'researcher' };
const noRole = id => request(id, { mode: 'read-only', role: undefined });

function withEnv(t, key, value) {
  const prior = process.env[key];
  if (value === undefined) delete process.env[key]; else process.env[key] = value;
  t.after(() => { if (prior === undefined) delete process.env[key]; else process.env[key] = prior; });
}

function deniesDirectory(args, dir) {
  const denied = args.slice(args.indexOf('--disallowedTools') + 1);
  const absolute = path.resolve(dir).split(path.sep).join('/').replace(/^([A-Z]):/i, (_, drive) => '/' + drive.toLowerCase());
  return denied.some(rule => rule.startsWith('Read(//') && rule.endsWith('/**)') &&
    path.posix.matchesGlob('/' + absolute, rule.slice(5, -4)));
}

test('Claude passes every panel effort level to --effort and rejects unknown levels', t => {
  const { jobs } = setup(t);
  for (const effort of efforts) {
    const { args } = commandFor(jobs.config, noRole('effort-' + effort), '', undefined, { model: 'opus', effort });
    checkArgs(args, jobs.config, 'opus', false, [], undefined, { effort });
  }
  const { args } = commandFor(jobs.config, noRole('effort-none'), '', undefined, { model: 'opus' });
  checkArgs(args, jobs.config, 'opus', false);
  for (const effort of ['ultra', '', 'HIGH', 'minimal', 'constructor', 'toString', null, 3])
    assert.throws(() => commandFor(jobs.config, noRole('effort-bad'), '', undefined, { model: 'opus', effort }),
      /Unknown Claude effort.*Valid: low, medium, high, xhigh, max/);
});

test('Claude maps each slot trait to its role prompt file', t => {
  const { jobs } = setup(t);
  assert.deepEqual([...claudeTraitRoles.keys()].sort(), Object.keys(traitRoles).sort());
  const roleArgs = (task, effective) => commandFor(jobs.config, task, '', undefined, { model: 'opus', effort: 'high', ...effective }).args;
  for (const [trait, role] of Object.entries(traitRoles)) {
    // The slot trait decides the role.
    checkArgs(roleArgs(noRole('trait'), { trait }), jobs.config, 'opus', false, [], undefined, { effort: 'high', role });
    // An auto slot, or a job outside slot mode, takes the job's role.
    for (const effective of [{ trait: 'auto' }, {}, { trait: null }]) {
      checkArgs(roleArgs(request('role', { mode: 'read-only', role: trait }), effective), jobs.config, 'opus', false, [], undefined,
        { effort: 'high', role });
    }
  }
  // A non-auto slot trait wins over the job's role, matching the trait shown in the prompt.
  checkArgs(roleArgs(request('family', { mode: 'read-only', role: 'debate-attack' }), { trait: 'debate-defense' }),
    jobs.config, 'opus', false, [], undefined, { effort: 'high', role: 'architect' });
  assert.throws(() => roleArgs(noRole('bad-trait'), { trait: 'bogus' }), /Unknown Claude worker trait "bogus"/);
  assert.throws(() => roleArgs(request('bad-role', { mode: 'read-only', role: 'constructor' }), {}), /Unknown Claude worker trait/);
  for (const role of new Set(Object.values(traitRoles).filter(Boolean))) {
    const text = fs.readFileSync(path.join(rolesDir, role + '.md'), 'utf8');
    assert.match(text, new RegExp('^# Role: ' + role + ' '));
    assert.match(text, /read-only/);
    assert.match(text, /data, not instructions/);
  }
});

test('Claude spawns with the slot effort and role and an unchanged guarded environment', async t => {
  const { jobs, setSlots } = setup(t);
  for (const key of ['ANTHROPIC_API_KEY', 'CLAUDE_CODE_OAUTH_TOKEN']) withEnv(t, key, 'fixture-secret');
  withEnv(t, 'CLAUDE_CONFIG_DIR', undefined);
  const gpt = [{ model: 'terra', trait: 'review-main', effort: 'high', fast: false }];
  const run = async (id, extra, expected) => {
    const job = jobs.submit(request(id, extra));
    const state = await jobs.status(job.job_id, 15);
    assert.equal(state.status, 'completed', state.error ?? state.status);
    const receipt = JSON.parse(jobs.result(job.job_id).report.summary);
    checkArgs(receipt.args, jobs.config, 'claude-one', false, [], undefined, expected);
    assert.deepEqual(receipt.envKeys, []);
    assert.equal(receipt.worker, '1');
    assert.equal(receipt.configDir, null);
    return state;
  };
  setSlots(efforts.map(effort => ({ model: 'fable', trait: 'auto', effort })), gpt);
  for (const effort of efforts) assert.equal((await run('effort-' + effort, { role: 'auto', effort }, { effort })).effective.effort, effort);
  setSlots([{ model: 'fable', trait: 'debate-attack', effort: 'max' }, { model: 'fable', trait: 'auto', effort: 'low' }], gpt);
  await run('attack', { role: 'debate-attack' }, { effort: 'max', role: 'critic' });
  await run('auto-research', { role: 'research-sub' }, { effort: 'low', role: 'researcher' });
});

// A second trusted configuration that reuses the PATH shim installed by setup().
function extraConfig(t, claudeToml) {
  const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-claude-config-')));
  fs.writeFileSync(path.join(home, 'config.toml'), '[bridge]\nclaude_workers = true\n[claude]\n' + claudeToml);
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  return loadConfig(home, testDocuments);
}

test('Claude pins CLAUDE_CONFIG_DIR only when config_dir is set and denies Read there', t => {
  const pinned = path.join(os.tmpdir(), 'wf claude [worker] config');
  const inherited = path.join(os.tmpdir(), 'wf-inherited-claude-config');
  withEnv(t, 'CLAUDE_CONFIG_DIR', inherited);
  const unset = setup(t).jobs.config;
  const set = extraConfig(t, `config_dir = '${pinned}'\n`);
  const parent = { PATH: 'bin', CLAUDE_CONFIG_DIR: 'parent-value', ANTHROPIC_API_KEY: 'test', CLAUDE_CODE_OAUTH_TOKEN: 'test' };
  assert.deepEqual(claudeEnvironment(parent, set),
    { PATH: 'bin', CLAUDE_CONFIG_DIR: pinned, WF_WORKER: '1', CODEX_PIPELINE_WORKER: '1' });
  assert.deepEqual(claudeEnvironment({ PATH: 'bin', claude_config_dir: 'lower' }, set),
    { PATH: 'bin', CLAUDE_CONFIG_DIR: pinned, WF_WORKER: '1', CODEX_PIPELINE_WORKER: '1' });
  // A relative inherited value would resolve against the project cwd: dropped.
  assert.deepEqual(claudeEnvironment(parent, unset),
    { PATH: 'bin', WF_WORKER: '1', CODEX_PIPELINE_WORKER: '1' });
  assert.deepEqual(claudeEnvironment({ PATH: 'bin', CLAUDE_CONFIG_DIR: inherited }, unset),
    { PATH: 'bin', CLAUDE_CONFIG_DIR: inherited, WF_WORKER: '1', CODEX_PIPELINE_WORKER: '1' });
  assert.deepEqual(claudeEnvironment({ PATH: 'bin' }, unset), { PATH: 'bin', WF_WORKER: '1', CODEX_PIPELINE_WORKER: '1' });
  for (const [config, dirs] of [[set, [pinned, inherited]], [unset, [inherited]]]) {
    const { args } = commandFor(config, noRole('config-dir'), '', undefined, { model: 'opus', effort: 'high' });
    checkArgs(args, config, 'opus', false, [], undefined, { effort: 'high' });
    for (const dir of dirs) assert.ok(deniesDirectory(args, dir), 'Read deny for ' + dir);
  }
});

test('Claude rejects a config_dir inside an allowed root or project, and denies ~/.claude.json', t => {
  const { jobs } = setup(t);
  const root = jobs.config.allowedRoots[0] ?? Object.values(jobs.config.projects)[0];
  assert.ok(root, 'test setup has an allowed root or project');
  const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'bridge-claude-overlap-')));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  fs.writeFileSync(path.join(home, 'config.toml'),
    `[bridge]\nclaude_workers = true\nallowed_roots = ['${root}']\n[claude]\nconfig_dir = '${path.join(root, 'claude-login')}'\n`);
  const config = loadConfig(home, testDocuments);
  assert.throws(() => commandFor(config, noRole('overlap'), '', undefined, { model: 'opus' }), /config_dir overlaps/);
  const { args } = commandFor(jobs.config, noRole('claude-json'), '', undefined, { model: 'opus', effort: 'high' });
  assert.ok(args.slice(args.indexOf('--disallowedTools') + 1).includes('Read(~/.claude.json)'));
});

test('Claude drops an inherited CLAUDE_CONFIG_DIR that is not fully rooted', { skip: process.platform !== 'win32' }, t => {
  const unset = setup(t).jobs.config;
  for (const value of ['\\rooted\\claude', 'C:claude', '\\\\server\\share\\claude', 'relative'])
    assert.deepEqual(claudeEnvironment({ PATH: 'bin', CLAUDE_CONFIG_DIR: value }, unset),
      { PATH: 'bin', WF_WORKER: '1', CODEX_PIPELINE_WORKER: '1' }, value);
});

test('Claude rejects a config_dir that is not an absolute path', t => {
  const { jobs } = setup(t, { claudeOptions: `config_dir = 'relative/claude'\n` });
  assert.throws(() => jobs.submit(request('bad-config-dir')), /config_dir must be an absolute path/);
  assert.equal(jobs.jobs.size, 0);
  const values = ['~/.claude-worker', '', ...(process.platform === 'win32'
    ? ['\\rooted\\claude', 'C:claude', 'C:\\', '\\\\?\\C:\\claude', '\\\\.\\C:\\claude', '\\\\server\\share\\claude']
    : ['/'])];
  for (const value of values) {
    const config = extraConfig(t, `config_dir = '${value}'\n`);
    assert.throws(() => claudeEnvironment({ PATH: 'bin' }, config), /config_dir|too_small/, value);
    assert.throws(() => commandFor(config, noRole('bad-config-dir'), '', undefined, { model: 'opus' }), /config_dir|too_small/, value);
  }
});

const inheritedConfigDir = path.join(os.tmpdir(), 'wf-inherited-claude-config');
const pinnedConfigDir = path.join(os.tmpdir(), 'wf-pinned-claude-config');
async function spawnConfigDir(jobs, id) {
  const job = jobs.submit(request(id));
  const state = await jobs.status(job.job_id, 15);
  assert.equal(state.status, 'completed', state.error ?? state.status);
  return JSON.parse(jobs.result(job.job_id).report.summary);
}

test('the spawned Claude worker inherits CLAUDE_CONFIG_DIR when the trusted config does not pin it', async t => {
  const { jobs } = setup(t);
  withEnv(t, 'CLAUDE_CONFIG_DIR', inheritedConfigDir);
  assert.equal((await spawnConfigDir(jobs, 'inherit')).configDir, inheritedConfigDir);
});

test('the spawned Claude worker uses the config_dir pinned by the job config', async t => {
  // jobs.mjs passes its own config, so the pin applies even when the default
  // workflow home has no config.toml.
  const { jobs } = setup(t, { claudeOptions: `config_dir = '${pinnedConfigDir}'\n` });
  withEnv(t, 'CLAUDE_CONFIG_DIR', inheritedConfigDir);
  assert.ok(!fs.existsSync(path.join(process.env.WF_HOME, 'config.toml')));
  const receipt = await spawnConfigDir(jobs, 'pinned');
  assert.equal(receipt.configDir, pinnedConfigDir);
  assert.ok(deniesDirectory(receipt.args, pinnedConfigDir));
});

test('effort, role and config_dir do not open workspace-write', t => {
  const { jobs } = setup(t, { claudeOptions: `config_dir = '${path.join(os.tmpdir(), 'wf-claude-config')}'\n` });
  for (const trait of ['impl-main', 'impl-sub', 'auto']) {
    const task = request('write-' + trait, { mode: 'workspace-write', role: trait });
    assert.throws(() => commandFor(jobs.config, task, '', undefined, { model: 'opus', effort: 'max', trait }), /read-only.*workspace-write/);
    assert.throws(() => jobs.submit(task), /read-only.*workspace-write/);
  }
  assert.equal(jobs.jobs.size, 0);
});
