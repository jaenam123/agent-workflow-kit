import { testDocuments } from './test-home.mjs';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { loadConfig } from '../src/config.mjs';
import { Jobs } from '../src/jobs.mjs';
import { documentsFolder } from '../src/paths.mjs';
import { sensitiveAudit, snapshotSensitive } from '../src/sensitive-files.mjs';

function fixture(t, options = {}) {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'write-gate-'));
  const home = path.join(base, 'workflow'), project = path.join(base, 'project');
  fs.mkdirSync(home); fs.mkdirSync(project);
  fs.writeFileSync(path.join(home, 'config.toml'), '[bridge]\n' +
    (options.optIn ? 'allow_sensitive_files = true\n' : '') +
    'codex_entry = "unused"\n[bridge.projects]\nnamed = "../project"\n');
  const config = loadConfig(home, options.resolveDocuments ?? testDocuments);
  const jobs = new Jobs(config, { processStart: () => '1', commandFor: options.commandFor });
  // The tests drive launch or completion explicitly, without spawning a worker.
  jobs.safeDrain = () => {};
  t.after(async () => { await jobs.close(); fs.rmSync(base, { recursive: true, force: true }); });
  const submit = (extra = {}) => jobs.submit({ project: 'named', goal: 'check', task_id: 'gate',
    acceptance_criteria: ['check'], mode: 'workspace-write', allowed_files: ['src'], ...extra });
  return { home, project, config, jobs, submit };
}

test('write declarations reject sensitive names and nonrelative paths in both lists', t => {
  const { project, submit } = fixture(t);
  for (const entry of ['mixed\\.CLAUDE/hooks.ps1', '.CODEX', 'a/.agents/p.psm1', '.GiT/hooks/post-checkout',
    '.github/workflows/check.yml', 'nested\\.vscode\\tasks.json', '.idea/model', '.cargo/config.toml',
    'dir/.mCp.JsOn', 'A/claude.md', 'AGENTS.md', 'CLAUDE.Local.Md', '.husky/pre-commit',
    'src/.NPMrc', '.yarnrc', 'nested/.YARNRC.yml', '.yarn/plugin', 'a/.gitmodules',
    'a/.gitattributes', 'a/.devcontainer/settings', '.CURSOR/rules', '.gemini/settings',
    'nested/.windsurfrules', 'a/Gemini.MD', '.pre-commit-config.yaml',
    'src/.ENVRC', 'src/../file', 'src\\..\\file', 'C:\\absolute', '\\\\server\\share\\x', '/absolute']) {
    for (const field of ['allowed_files', 'expected_files'])
      assert.throws(() => submit({ [field]: [entry] }), e => e.message.includes(entry));
  }
  fs.mkdirSync(path.join(project, '.github'));
  fs.symlinkSync(path.join(project, '.github'), path.join(project, 'alias'), 'junction');
  assert.throws(() => submit({ allowed_files: ['alias/future.yml'] }), /alias\/future.yml/);
  assert.doesNotThrow(() => submit({ allowed_files: ['src/go.ps1', 'tools/run.cmd', 'tools/build.bat', 'normal.psm1'] }));
});

test('only trusted config permits explicit sensitive paths and never permits traversal', t => {
  const { submit } = fixture(t, { optIn: true });
  assert.throws(() => submit({ allow_sensitive_files: true }), /allow_sensitive_files/);
  assert.throws(() => submit({ expected_files: ['x/../CLAUDE.md'] }), /x\/\.\.\/CLAUDE.md/);
  assert.doesNotThrow(() => submit({ allowed_files: ['tool/.claude/settings.json'], expected_files: ['AGENTS.md'] }));
});

test('Documents lookup expands Personal and falls back on missing or failed queries', () => {
  const redirected = path.join(os.homedir(), 'redirected 文書');
  assert.equal(documentsFolder(() => '    Personal    REG_EXPAND_SZ    %FIXTURE_DOCS%\r\n',
    { FIXTURE_DOCS: redirected }), redirected);
  assert.equal(documentsFolder(() => { throw new Error('timeout'); }), testDocuments());
  assert.equal(documentsFolder(() => 'Personal REG_SZ relative'), testDocuments());
  assert.match(fs.readFileSync(path.join(process.env.WF_HOME, 'state/bridge/scheduler.log'), 'utf8'), /Warning: Documents/);
});

test('registered writes check redirected Documents, OneDrive, Startup, tool directories and ancestors', t => {
  const home = os.homedir(), redirected = path.join(home, 'redirected docs');
  let calls = 0;
  const { config, submit } = fixture(t, { resolveDocuments: () => { calls++; return redirected; } });
  const paths = [home, testDocuments(), [process.env.APPDATA, '..', 'Roaming'].join(path.sep),
    path.join(process.env.APPDATA, 'npm'), path.join(process.env.ProgramData, 'Microsoft/Windows/Start Menu/Programs/StartUp'),
    ...['.cargo', '.rustup', 'scoop', '.local/bin'].map(p => path.join(home, p))];
  for (const directory of [redirected, path.join(home, 'OneDrive - Example', 'Documents'),
    path.join(home, 'OneDrive - Example', '문서')]) {
    paths.push(directory);
    for (const profile of ['PowerShell', 'WindowsPowerShell']) paths.push(path.join(directory, profile));
  }
  for (const [i, directory] of paths.entries()) {
    fs.mkdirSync(directory, { recursive: true });
    config.projects.named = directory;
    assert.throws(() => submit(), /Unsafe allowed root|Editing is not allowed/);
    assert.doesNotThrow(() => submit({ task_id: 'read-' + i, mode: 'read-only', allowed_files: [] }));
  }
  assert.equal(calls, 1);
});

test('final write result identifies sensitive edits, additions and deletions despite a completed report', t => {
  const { project, jobs, submit } = fixture(t);
  const file = name => path.join(project, name);
  fs.mkdirSync(file('nested/.vscode'), { recursive: true });
  fs.writeFileSync(file('nested/.vscode/tasks.json'), 'old');
  fs.writeFileSync(file('.envrc'), 'old');
  fs.writeFileSync(file('AGENTS.md'), 'unchanged');
  const job = jobs.get(submit().job_id), dir = jobs.directory(job);
  fs.writeFileSync(path.join(dir, 'sensitive-before.json'), JSON.stringify(snapshotSensitive(job.project_root)));
  fs.writeFileSync(file('nested/.vscode/tasks.json'), 'new');
  fs.unlinkSync(file('.envrc'));
  fs.writeFileSync(file('CLAUDE.local.md'), 'new');
  fs.writeFileSync(file('ordinary.ps1'), 'unrelated');
  job.turn_completed = true;
  fs.writeFileSync(path.join(dir, 'worker-report.json'), JSON.stringify({
    reported_status: 'completed', summary: 'done', artifacts: [], tests: [], unresolved_issues: [],
  }));
  jobs.finish(job, 0);
  const result = jobs.result(job.id);
  assert.equal(result.sensitive_review_status, 'changed');
  assert.equal(result.status, 'blocked');
  assert.equal(result.execution_status, 'completed');
  assert.equal(result.sensitive_snapshot_truncated, false);
  assert.deepEqual(result.sensitive_changes, ['.envrc', 'CLAUDE.local.md', 'nested/.vscode/tasks.json']);
  assert.deepEqual(result.sensitive_change_details.map(c => c.change), ['removed', 'added', 'modified']);
  for (const limits of [{ maxFiles: 0 }, { maxBytes: 2 }, { maxEntries: 1 }])
    assert.ok(snapshotSensitive(job.project_root, limits).truncated);
});

test('launch rechecks queued declarations and verifies cwd after preparing the command', async t => {
  let project;
  const f = fixture(t, { optIn: true, commandFor: () => {
    const moved = project + '-moved';
    fs.renameSync(project, moved);
    fs.symlinkSync(moved, project, 'junction');
    return { command: 'unused', args: [] };
  } });
  project = f.project;
  const job = f.jobs.get(f.submit({ allowed_files: ['AGENTS.md'] }).job_id);
  f.config.allowSensitiveFiles = false;
  await assert.rejects(f.jobs.run(job), /AGENTS.md/);
  f.config.allowSensitiveFiles = true;
  await assert.rejects(f.jobs.run(job), /cwd changed before spawn/);
  assert.ok(fs.existsSync(path.join(f.jobs.directory(job), 'sensitive-before.json')));
  assert.ok(snapshotSensitive(job.project_root).truncated);
});

test('Documents cache refreshes on write validation after ten minutes', t => {
  let redirected = testDocuments(), calls = 0;
  const { config, project, submit } = fixture(t, { resolveDocuments: () => { calls++; return redirected; } });
  t.mock.timers.enable({ apis: ['Date'], now: Date.now() });
  submit();
  redirected = project;
  t.mock.timers.tick(599_999);
  submit();
  assert.equal(calls, 1);
  t.mock.timers.tick(1);
  assert.throws(() => submit(), /Unsafe allowed root/);
  assert.equal(config.documents, project);
  assert.equal(calls, 2);
});

function prepareExit(t, allowed = ['src'], limits) {
  const { jobs, project, submit } = fixture(t);
  const job = jobs.get(submit({ allowed_files: allowed }).job_id);
  const write = (name, value) => {
    const file = path.join(project, name);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, value);
  };
  const dir = jobs.directory(job);
  // Match Jobs.run: pin the approved physical root for the baseline and all later audits.
  assert.equal(job.project_root, fs.realpathSync.native(project));
  const baseline = () => fs.writeFileSync(path.join(dir, 'sensitive-before.json'), JSON.stringify(snapshotSensitive(job.project_root, limits)));
  fs.writeFileSync(path.join(dir, 'worker-report.json'), JSON.stringify({
    reported_status: 'completed', summary: 'done', artifacts: [], tests: [], unresolved_issues: [],
  }));
  job.turn_completed = true;
  return { write, baseline, job, jobs, result: () => jobs.result(job.id) };
}

test('ordinary Git activity and build output are skipped, changed manifests appear as hints', t => {
  const hints = ['nested/Cargo.toml', 'build.rs', 'package.json', 'Makefile', 'conftest.py'].sort();
  const { write, baseline, jobs, job, result } = prepareExit(t, hints);
  write('nested/Cargo.toml', 'original');
  baseline();
  for (const name of [...hints, '.git/objects/ab/hash', '.git/logs/HEAD', '.git/refs/heads/test',
    '.git/index', '.git/packed-refs', '.git/modules/sub/objects/x', 'nested/node_modules/.npmrc',
    'target/deps/.cargo/config']) write(name, 'new');
  jobs.finish(job, 0);
  assert.equal(result().status, 'completed');
  assert.equal(result().sensitive_review_status, 'clean');
  assert.deepEqual(result().review_hint_files, hints);
});

test('Git administrative changes block while preserving the watchdog verdict', t => {
  for (const verdict of ['stalled', 'looping']) {
    const { write, baseline, jobs, job, result } = prepareExit(t);
    baseline();
    const names = ['nested/.git/config', '.git/HEAD', '.git/hooks/pre-commit', '.git/info/exclude',
      '.git/modules/sub/config', '.git/modules/sub/hooks/post-checkout', '.git/config.worktree',
      '.git/worktrees/branch/config', '.git/modules/group/nested/config', '.git/modules/group/nested/hooks/pre-push',
      '.git/hooks/target/file', '.vscode/node_modules/task'].sort();
    for (const name of names) write(name, 'new');
    job.stop_status = verdict;
    jobs.finish(job, 1);
    const r = result();
    assert.equal(r.status, 'blocked');
    assert.equal(r.execution_status, verdict);
    assert.equal(r.recovery_skipped, 'sensitive_review');
    assert.equal(r.recovery, undefined);
    jobs.tickJobs();
    assert.equal(jobs.jobs.size, 1);
    assert.deepEqual(r.sensitive_changes, names);
  }
});

test('unchanged oversize sentinel blocks at exit and on follow-up, including transient recovery', t => {
  const { write, baseline, jobs, job, result } = prepareExit(t);
  write('.npmrc', 'x');
  fs.truncateSync(path.join(job.project_root, '.npmrc'), 50 * 1024 * 1024 + 1);
  t.mock.timers.enable({ apis: ['Date'], now: Date.now() });
  baseline();
  job.runtime_error = '429 rate limit';
  job.turn_completed = false;
  jobs.finish(job, 1);
  for (const delay of [0, 60_000]) {
    t.mock.timers.tick(delay);
    const r = result();
    assert.equal(r.sensitive_review_status, 'incomplete');
    assert.equal(r.status, 'blocked');
    assert.equal(r.execution_status, 'failed');
    assert.equal(r.recovery_skipped, 'sensitive_review');
    assert.equal(r.recovery, undefined);
    assert.match(r.sensitive_review_warning, /byte limit/);
    assert.deepEqual(r.sensitive_changes, []);
  }
  // Reconcile pending recovery saved by a scheduler predating the gate.
  job.recovery = { kind: 'transient', pending: true };
  jobs.tickJobs();
  assert.equal(job.recovery.pending, false);
  assert.equal(jobs.jobs.size, 1);
});

test('padding a Git hook past the hash limit retains the modified path', t => {
  const { write, baseline, jobs, job, result } = prepareExit(t);
  const hook = '.git/hooks/pre-commit';
  write(hook, 'initial');
  baseline();
  fs.truncateSync(path.join(job.project_root, hook), 50 * 1024 * 1024 + 1);
  jobs.finish(job, 0);
  assert.equal(result().status, 'blocked');
  assert.equal(result().sensitive_review_status, 'changed');
  assert.deepEqual(result().sensitive_change_details, [{ path: hook, change: 'modified' }]);
});

test('a missing baseline reports paths observable only at exit', t => {
  const { write, jobs, job, result } = prepareExit(t);
  write('.git/config', 'fixture');
  jobs.finish(job, 0);
  assert.equal(result().status, 'blocked');
  assert.equal(result().sensitive_review_status, 'incomplete');
  assert.match(result().sensitive_review_warning, /Unreadable audit baseline/);
  assert.deepEqual(result().sensitive_change_details, [{ path: '.git/config', change: 'possibly_added' }]);
});

test('a full editor category leaves Git and review hints independently observable', t => {
  const { write, baseline, jobs, job, result } = prepareExit(t);
  for (let i = 0; i < 2001; i++) write('.vscode/junk-' + i, '');
  baseline();
  write('.git/hooks/pre-commit', 'fixture');
  write('package.json', '{}');
  jobs.finish(job, 0);
  const r = result();
  assert.equal(r.status, 'blocked');
  assert.match(r.sensitive_review_warning, /\.vscode: file limit/);
  assert.deepEqual(r.sensitive_change_details, [{ path: '.git/hooks/pre-commit', change: 'possibly_added' }]);
  assert.deepEqual(r.review_hint_files, ['package.json']);
});

test('an existing junction retains its sentinel and partial diffs in both directions', t => {
  const { write, baseline, jobs, job, result } = prepareExit(t);
  const root = job.project_root;
  fs.mkdirSync(path.join(root, '.claude'));
  fs.mkdirSync(path.join(root, 'target'));
  fs.symlinkSync(path.join(root, 'target'), path.join(root, '.claude', 'linked'), 'junction');
  write('.claude/old', 'old');
  assert.match(new Map(snapshotSensitive(root).files).get('.claude/linked'), /^link:/);
  baseline();
  fs.unlinkSync(path.join(root, '.claude/old'));
  write('.claude/settings.json', '{}');
  jobs.finish(job, 0);
  assert.equal(result().status, 'blocked');
  assert.deepEqual(result().sensitive_change_details, [{ path: '.claude/old', change: 'possibly_removed' },
    { path: '.claude/settings.json', change: 'possibly_added' }]);
});

test('a sharing violation retains the locked path and scanning continues', t => {
  const { write, job } = prepareExit(t);
  write('.claude/locked', 'old');
  write('.claude/settings.json', '{}');
  const before = snapshotSensitive(job.project_root), open = fs.openSync;
  t.mock.method(fs, 'openSync', (file, ...args) => {
    if (file === path.join(job.project_root, '.claude/locked')) throw Object.assign(new Error('locked'), { code: 'EBUSY' });
    return open(file, ...args);
  });
  const after = snapshotSensitive(job.project_root);
  assert.equal(new Map(after.files).get('.claude/locked'), 'unreadable:EBUSY');
  assert.ok(new Map(after.files).has('.claude/settings.json'));
  const audit = sensitiveAudit(before, after);
  assert.equal(audit.sensitive_review_status, 'changed');
  assert.deepEqual(audit.sensitive_change_details, [{ path: '.claude/locked', change: 'modified' }]);
});

test('first result read after the grace period records late changes', t => {
  const { write, baseline, jobs, job, result } = prepareExit(t);
  t.mock.timers.enable({ apis: ['Date'], now: Date.now() });
  baseline();
  jobs.finish(job, 0);
  write('.git/hooks/post-commit', 'late');
  t.mock.timers.tick(59_999);
  assert.equal(result().sensitive_review_status, 'clean');
  t.mock.timers.tick(1);
  const r = result();
  assert.equal(r.status, 'blocked');
  assert.equal(r.execution_status, 'completed');
  assert.equal(r.sensitive_exit_audit.sensitive_review_status, 'clean');
  assert.deepEqual(r.sensitive_changes, ['.git/hooks/post-commit']);
  t.mock.timers.tick(60_000);
  assert.deepEqual(result().sensitive_followup_audit, r.sensitive_followup_audit);
});
