import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse } from 'smol-toml';
import { z } from 'zod';
import { overlapsDirectory, physicalPath, workflowHome } from './paths.mjs';

// An absolute, fully rooted, non-root path. On Windows only drive-letter paths
// pass: \dir and C:dir resolve against a cwd, and UNC or device forms
// (\\server\share, \\?\C:\x) defeat the Read deny patterns below.
const absolutePath = value => typeof value === 'string' && !value.includes('\0') && (process.platform === 'win32'
  ? /^[A-Za-z]:[\\/]/.test(value) && path.parse(path.resolve(value)).root !== path.resolve(value)
  : value.startsWith('/') && path.resolve(value) !== '/');

const domainLabel = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i;
const optionsSchema = z.object({
  claude_workers_allow_project_settings: z.boolean().default(false),
  claude_fetch_domains: z.array(z.string().max(253).refine(
    domain => domain.split('.').every(label => domainLabel.test(label)), 'Expected a literal domain name')).default([]),
  claude_max_budget_usd: z.number().positive().optional(),
  // Pins CLAUDE_CONFIG_DIR for workers. Unset keeps the scheduler's inherited value.
  config_dir: z.string().min(1).max(1024).refine(absolutePath,
    'claude.config_dir must be an absolute path (drive letter or /) that is not a root')
    .transform(value => path.resolve(value)).optional(),
}).strict();

// The worker panel's effort values mapped onto `claude --effort` levels
// (claude 2.1.333: low, medium, high, xhigh, max). The CLI only warns about an
// unknown level and falls back to its default, so the bridge rejects it here.
export const claudeEfforts = new Map([['low', 'low'], ['medium', 'medium'], ['high', 'high'], ['xhigh', 'xhigh'], ['max', 'max']]);

// Slot traits mapped onto role prompt files in bridge/src/roles/ (shipped with src). A read-only
// worker designs rather than implements, so impl-* and debate-defense use the
// architect role. auto has no role of its own; the job's role decides.
export const claudeTraitRoles = new Map([
  ['auto', null],
  ['debate-attack', 'critic'], ['debate-defense', 'architect'],
  ['impl-main', 'architect'], ['impl-sub', 'architect'],
  ['review-main', 'reviewer'], ['review-sub', 'reviewer'],
  ['research-main', 'researcher'], ['research-sub', 'researcher'],
]);
const rolesDirectory = fileURLToPath(new URL('./roles/', import.meta.url));

// The [claude] table lives in the trusted workflow configuration, outside the project.
const optionsByConfig = new WeakMap();
function claudeOptions(config) {
  if (optionsByConfig.has(config)) return optionsByConfig.get(config);
  let table;
  try {
    const file = path.join(config.workflowHome ?? workflowHome(), 'config.toml');
    table = parse(fs.readFileSync(file, 'utf8').replace(/^\uFEFF/, '')).claude;
  } catch (error) { if (error.code !== 'ENOENT') throw error; }
  const options = optionsSchema.parse(table ?? {});
  // The login directory must stay outside every place a worker may write or a
  // project may live. Otherwise a workspace-write job could plant settings
  // (env, apiKeyHelper) that the next Claude worker loads as user settings.
  if (options.config_dir !== undefined) {
    const places = [...(config.allowedRoots ?? []), ...Object.values(config.projects ?? {})];
    if (config.allowedRoots !== undefined && config.documents) places.push(config.documents);
    const clash = places.find(place => overlapsDirectory(options.config_dir, place));
    if (clash !== undefined)
      throw new Error(`claude.config_dir overlaps ${clash}. Keep it outside allowed roots, projects and Documents, for example under the workflow home.`);
  }
  optionsByConfig.set(config, options);
  return options;
}

export function checkClaudeProject(config, root) {
  if (claudeOptions(config).claude_workers_allow_project_settings) return;
  for (const name of ['.claude/settings.json', '.claude/settings.local.json', '.mcp.json']) {
    if (fs.lstatSync(path.join(root, name), { throwIfNoEntry: false }))
      throw new Error(`Claude worker refused project containing ${name}. Review the project settings before enabling claude_workers_allow_project_settings.`);
  }
}

// Without a bridge config, use the trusted config of the default workflow home,
// which is what server.mjs and scheduler.mjs load. Not cached, like a reread.
const defaultOptions = () => claudeOptions({});

// The pinned config directory, or undefined to inherit the parent's value.
export function claudeConfigDir(config) {
  return (config ? claudeOptions(config) : defaultOptions()).config_dir;
}

// Builds the worker environment. Values are never logged or persisted here.
export function claudeEnvironment(parent, config) {
  const env = Object.fromEntries(Object.entries(parent).filter(([key]) =>
    !/^(?:ANTHROPIC_|CLAUDE_CODE_|CLAUDECODE$|OTEL_)/i.test(key)));
  const configDir = claudeConfigDir(config);
  for (const key of Object.keys(env)) {
    if (key.toUpperCase() !== 'CLAUDE_CONFIG_DIR') continue;
    // Drop any differently cased inherited spelling so only the pinned value
    // reaches the child. A relative inherited value would resolve against the
    // project cwd and let a repository supply the user settings, so drop it too.
    if (configDir !== undefined || !absolutePath(env[key])) delete env[key];
  }
  if (configDir !== undefined) env.CLAUDE_CONFIG_DIR = configDir;
  return { ...env, WF_WORKER: '1', CODEX_PIPELINE_WORKER: '1' };
}

function deniedTools(config) {
  const dirs = ['.claude', '.codex', '.ssh', '.aws', '.config/gh'];
  const rules = ['Bash', 'Edit', 'Write', 'NotebookEdit', 'Task', 'Agent', 'PowerShell', 'MultiEdit',
    'Read(**/.env)', 'Read(**/.env.*)', 'Read(//**/.env)', 'Read(//**/.env.*)',
    // ~/.claude.json holds the account identity and user MCP server env values.
    'Read(~/.claude.json)', 'Read(~/.claude.json.*)'];
  const protectedDirs = new Set([config.workflowHome ?? workflowHome(), workflowHome()]);
  const rulesByPath = new Set();
  for (const dir of dirs) {
    protectedDirs.add(path.join(os.homedir(), dir));
  }
  // The worker's Claude config directory holds its login. Deny it wherever it
  // lives: pinned in this config or the default home's, or inherited.
  const inherited = process.env.CLAUDE_CONFIG_DIR;
  for (const dir of [claudeConfigDir(config), claudeConfigDir(), inherited]) {
    if (absolutePath(dir)) protectedDirs.add(path.resolve(dir));
  }
  // A Windows 8.3 path and its long spelling need separate CLI deny patterns.
  // An unresolvable spelling keeps only the configured pattern.
  for (const dir of [...protectedDirs]) {
    try { protectedDirs.add(physicalPath(dir)); } catch { /* keep the configured form */ }
  }
  for (const dir of protectedDirs) {
    const relative = path.relative(os.homedir(), dir);
    if (relative && !path.isAbsolute(relative) && relative !== '..' && !relative.startsWith('..' + path.sep))
      rulesByPath.add(`~/${relative.split(path.sep).join('/')}`);
    // Claude uses // for filesystem-rooted patterns, including //c/ on Windows.
    const absolute = path.resolve(dir).split(path.sep).join('/');
    const pattern = absolute.replace(/^([A-Za-z]):\//, (_, drive) => '/' + drive.toLowerCase() + '/');
    rulesByPath.add('/' + pattern);
    if (pattern !== absolute) rulesByPath.add('//' + absolute);
  }
  // A real directory name may contain rule delimiters or glob syntax. Widen
  // those characters within their path component so the deny still covers it.
  for (const pattern of rulesByPath) {
    const safePattern = pattern.replace(/[\[\](){},!?#*\\\s]+/g, '*');
    rules.push(`Read(${safePattern}/**)`);
  }
  return rules;
}

function executable(file) {
  try {
    fs.accessSync(file, fs.constants.X_OK);
    return fs.statSync(file).isFile();
  } catch { return false; }
}

export function claudeLauncher(config, task) {
  if (!config.claudeWorkers) throw new Error('Claude workers are disabled. Set claude_workers = true under [bridge] in config.toml.');
  if (task.mode !== 'read-only') throw new Error('Claude workers require read-only mode. workspace-write is unsupported.');
  if (task.resume_job_id) throw new Error('Claude workers do not support resume_job_id.');
  const windows = process.platform === 'win32';
  for (const dir of (process.env.PATH ?? '').split(path.delimiter).filter(path.isAbsolute)) {
    const command = path.join(dir, windows ? 'claude.exe' : 'claude');
    if (executable(command)) return { command, args: [] };
    // npm shims are batch files on Windows. Launch the adjacent CLI entry
    // directly so model IDs and user-supplied text never enter a shell.
    if (windows && executable(path.join(dir, 'claude.cmd'))) {
      const pkg = path.join(dir, 'node_modules', '@anthropic-ai', 'claude-code');
      const native = path.join(pkg, 'bin', 'claude.exe');
      if (executable(native)) return { command: native, args: [] };
      const entry = path.join(pkg, 'cli.js');
      if (executable(entry)) return { command: process.execPath, args: [entry] };
    }
  }
  throw new Error('Cannot find Claude Code executable (claude) on PATH.');
}

// Returns the CLI effort level, or undefined when no effort was resolved.
export function claudeEffort(effort) {
  if (effort === undefined) return undefined;
  if (typeof effort === 'string' && claudeEfforts.has(effort)) return claudeEfforts.get(effort);
  throw new Error(`Unknown Claude effort ${JSON.stringify(effort)}. Valid: ${[...claudeEfforts.keys()].join(', ')}.`);
}

// The slot trait decides the role. An auto slot, or a job without a slot
// trait, takes the job's requested role instead. Returns a role name or null.
export function claudeRole(task, effective) {
  const trait = effective?.trait;
  const source = trait != null && trait !== 'auto' ? trait : task.role;
  if (source == null) return null;
  if (typeof source !== 'string' || !claudeTraitRoles.has(source))
    throw new Error(`Unknown Claude worker trait ${JSON.stringify(source)}. Valid: ${[...claudeTraitRoles.keys()].join(', ')}.`);
  return claudeTraitRoles.get(source);
}

export function claudeRoleFile(role) {
  const file = path.join(rolesDirectory, role + '.md');
  if (!fs.statSync(file, { throwIfNoEntry: false })?.isFile())
    throw new Error(`Missing Claude role prompt ${file}. Reinstall the bridge with its roles directory.`);
  return file;
}

export function claudeCommand(config, task, effective) {
  const { command, args } = claudeLauncher(config, task);
  if (!effective?.model) throw new Error('Missing effective Claude model ID.');
  const effort = claudeEffort(effective.effort);
  const role = claudeRole(task, effective);
  const options = claudeOptions(config);
  const tools = ['Read', 'Grep', 'Glob'];
  const allowed = [...tools];
  if (task.network) {
    tools.push('WebSearch');
    allowed.push('WebSearch');
    const domains = options.claude_fetch_domains;
    if (domains.length) tools.push('WebFetch');
    for (const domain of domains) allowed.push(`WebFetch(domain:${domain.toLowerCase()})`);
  }
  // --tools limits availability. --allowedTools grants unattended use.
  args.push('-p', '--output-format', 'json', '--permission-mode', 'dontAsk',
    '--tools', tools.join(','), '--allowedTools', allowed.join(','), '--disallowedTools', ...deniedTools(config),
    '--setting-sources', 'user', '--strict-mcp-config', '--disable-slash-commands', '--no-session-persistence',
    '--settings', '{"disableAllHooks":true}', '--model', effective.model);
  if (effort !== undefined) args.push('--effort', effort);
  if (role) args.push('--append-system-prompt-file', claudeRoleFile(role));
  if (options.claude_max_budget_usd !== undefined) args.push('--max-budget-usd', String(options.claude_max_budget_usd));
  return { command, args };
}

export function claudeReport(value) {
  const denials = value?.permission_denials ?? [];
  if (!Array.isArray(denials)) throw new Error('Invalid permission_denials');
  if (denials.length) {
    const summary = typeof value.result === 'string' && value.result.trim() ? value.result : 'Claude reported denied tool use.';
    return { reported_status: 'blocked', summary,
      artifacts: [], tests: [], unresolved_issues: denials.map(denial => 'permission_denied: ' + JSON.stringify(denial)) };
  }
  if (!value || value.is_error || (value.subtype && value.subtype !== 'success') || value.stop_reason === 'refusal')
    throw new Error('Claude Code reported an error: ' + (value?.result || value?.subtype || value?.stop_reason || 'missing result'));
  if (typeof value.result !== 'string' || !value.result.trim()) throw new Error('Missing Claude result text');
  return { reported_status: 'completed', summary: value.result, artifacts: [], tests: [], unresolved_issues: [] };
}
