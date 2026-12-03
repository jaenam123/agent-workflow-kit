import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { parse } from 'smol-toml';
import { z } from 'zod';

import { checkAllowedRoot, documentsFolder, workflowHome } from './paths.mjs';
import { registryReader } from './model-registry.mjs';
import { schedulerLog } from './scheduler-log.mjs';
export { workflowHome };

const strings = z.record(z.string(), z.string().min(1));
const bridgeOptions = z.object({
  allowed_roots: z.array(z.string().min(1)).default([]),
  allow_sensitive_files: z.boolean().default(false),
  projects: strings.default({}),
  models: z.record(z.string().regex(/^[\w-]+$/), z.string().regex(/^[A-Za-z0-9._-]+$/)).optional(),
  claude_workers: z.boolean().default(false),
  pools: z.object({ levels: z.array(z.object({ high: z.int().nonnegative(), xhigh: z.int().nonnegative() }).strict()).length(4) }).strict().optional(),
  profiles: z.record(z.string(), z.object({
    model: z.string(), effort: z.enum(['low','medium','high','xhigh','max']),
    service_tier: z.enum(['fast','flex']).optional()
  }).strict()).default({}),
  default_profile: z.string().optional(),
  backend: z.enum(['codex']).default('codex'),
  codex_entry: z.string().min(1).optional(),
  windows_sandbox: z.enum(['unelevated','elevated']).optional()
}).strict();

function findCodex() {
  const windows = process.platform === 'win32';
  for (const dir of (process.env.PATH || '').split(path.delimiter).filter(path.isAbsolute)) {
    const native = path.join(dir, windows ? 'codex.exe' : 'codex');
    try {
      fs.accessSync(native, fs.constants.X_OK);
      if (fs.statSync(native).isFile()) return { codexExecutable: native };
    } catch { /* Continue searching PATH. */ }
    if (windows) {
      const entry = path.join(dir, 'node_modules', '@openai', 'codex', 'bin', 'codex.js');
      if (fs.existsSync(entry)) return { codexEntry: entry };
    }
  }
  return {};
}

export function readBridgeOptions(home) {
  let toml = {};
  try { toml = parse(fs.readFileSync(path.join(home, 'config.toml'), 'utf8').replace(/^\uFEFF/, '')); }
  catch (error) { if (error.code !== 'ENOENT') throw error; }
  return bridgeOptions.parse(toml.bridge ?? {});
}

export function loadConfig(home = workflowHome(), resolveDocuments = () => documentsFolder(undefined, process.env, home)) {
  const cfg = readBridgeOptions(home);
  const stateDir = path.join(home, 'state', 'bridge');
  const registry = registryReader(home, warning => {
    process.stderr.write(warning + '\n');
    schedulerLog({ stateDir }, warning);
  });
  let documents, expires = 0;
  const currentDocuments = () => {
    if (Date.now() >= expires) {
      documents = resolveDocuments();
      expires = Date.now() + 10 * 60_000;
    }
    return documents;
  };
  const resolve = value => value === '~' ? os.homedir()
    : /^~[\\/]/.test(value) ? path.resolve(os.homedir(), value.slice(2)) : path.resolve(home, value);
  return {
    stateDir,
    workflowHome: path.resolve(home),
    get documents() { return currentDocuments(); },
    allowSensitiveFiles: cfg.allow_sensitive_files,
    allowedRoots: cfg.allowed_roots.map(value => checkAllowedRoot(resolve(value), home, currentDocuments())),
    projects: Object.fromEntries(Object.entries(cfg.projects).map(([key, value]) => [key, resolve(value)])),
    profiles: Object.fromEntries(Object.entries(cfg.profiles).map(([key, p]) =>
      [key, { model: p.model, effort: p.effort, serviceTier: p.service_tier }])),
    defaultProfile: cfg.default_profile, backend: cfg.backend, pools: cfg.pools, claudeWorkers: cfg.claude_workers,
    modelOverrides: cfg.models,
    get models() { return cfg.models ?? registry().gpt; },
    get claudeModels() { return registry().claude; },
    ...(cfg.codex_entry ? { codexEntry: resolve(cfg.codex_entry) } : findCodex()),
    nodeExecutable: process.execPath,
    disabledMcpServers: ['pipeline_workers'], windowsSandbox: cfg.windows_sandbox
  };
}
