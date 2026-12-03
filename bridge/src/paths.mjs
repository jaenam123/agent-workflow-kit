import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { schedulerLog } from './scheduler-log.mjs';

export const workflowHome = () => path.resolve(process.env.WF_HOME || path.join(os.homedir(), '.wf'));

// Format copies at the tool boundary. Jobs and permission checks keep their
// absolute paths. Warnings and user-configured labels can also contain paths.
export function displayHomePaths(value) {
  const home = os.homedir();
  if (home === path.parse(home).root) return value;
  const escape = s => s.replace(/[.*+?^$()|[\]{}\\]/g, '\\$&');
  const prefix = home.split(/[\\/]/).map(escape).join('[\\\\/]');
  const pattern = new RegExp(prefix, 'gi');
  function display(item) {
    if (typeof item === 'string') return item.replace(pattern, '~');
    if (Array.isArray(item)) return item.map(display);
    if (item && typeof item === 'object') {
      return Object.fromEntries(Object.entries(item).map(([key, val]) => [display(key), display(val)]));
    }
    return item;
  }
  return display(value);
}
export const pathKey = p => process.platform === 'win32' ? path.resolve(p).toLowerCase() : path.resolve(p);
export function containsPath(outer, inner) {
  const relative = path.relative(pathKey(outer), pathKey(inner));
  return relative !== '..' && !relative.startsWith('..' + path.sep) && !path.isAbsolute(relative);
}

// Resolve existing ancestors too, so future directories under a junction compare correctly.
export function physicalPath(p) {
  const full = path.resolve(p);
  try {
    fs.lstatSync(full);
  } catch (error) {
    const parent = path.dirname(full);
    if (error.code !== 'ENOENT' || parent === full) throw error;
    return path.join(physicalPath(parent), path.basename(full));
  }
  return fs.realpathSync.native(full);
}

const overlap = (a, b) => containsPath(a, b) || containsPath(b, a);
export function overlapsDirectory(a, b) {
  return overlap(a, b) || overlap(physicalPath(a), physicalPath(b));
}

function queryPersonal() {
  if (process.platform !== 'win32') return '';
  const system = path.join(process.env.SystemRoot, 'System32');
  const options = { encoding: 'utf8', timeout: 5000, windowsHide: true, stdio: ['ignore', 'pipe', 'ignore'] };
  const output = execFileSync(path.join(system, 'reg.exe'),
    ['query', 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders', '/v', 'Personal'],
    options);
  if (!/[^\x00-\x7f]|\?/.test(output)) return output;
  // reg.exe can emit a legacy console encoding or substitute '?' for a Unicode
  // path. Obtain the Known Folder in Unicode instead of trusting a lossy name.
  const encoded = execFileSync(path.join(system, 'WindowsPowerShell/v1.0/powershell.exe'),
    ['-NoProfile', '-NonInteractive', '-Command',
      "[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes([Environment]::GetFolderPath('MyDocuments','DoNotVerify')))"], options);
  return 'Personal REG_SZ ' + Buffer.from(encoded.trim(), 'base64').toString('utf8');
}

export function documentsFolder(query = queryPersonal, env = process.env, home = workflowHome()) {
  try {
    const value = /^\s*Personal\s+REG_(?:EXPAND_)?SZ\s+(.+)$/im.exec(query())?.[1].trim();
    const expanded = value?.replace(/%([^%]+)%/g, (match, key) => env[key] ?? match);
    if (expanded && path.isAbsolute(expanded) && !/%[^%]+%/.test(expanded)) return expanded;
  } catch { /* Fall back when the Known Folder cannot be read. */ }
  const message = 'Warning: Documents Known Folder lookup failed. Using the home Documents folder.';
  process.stderr.write(message + '\n');
  const stateDir = path.join(home, 'state', 'bridge');
  schedulerLog({ stateDir }, message);
  return path.join(os.homedir(), 'Documents');
}

export function checkAllowedRoot(root, wfHome, documents = path.join(os.homedir(), 'Documents')) {
  const home = os.homedir();
  const protectedDirs = [wfHome, ...['.wf', '.claude', '.codex', '.agents',
    '.cargo', '.rustup', 'scoop', '.local/bin'].map(p => path.join(home, p))];
  const documentRoots = new Set([documents, path.join(home, 'Documents')]);
  const isDirectory = (entry, full) => entry.isDirectory() ||
    (entry.isSymbolicLink() && fs.statSync(full, { throwIfNoEntry: false })?.isDirectory());
  for (const entry of fs.readdirSync(home, { withFileTypes: true })) {
    const drive = path.join(home, entry.name);
    if (!/^OneDrive/i.test(entry.name) || !isDirectory(entry, drive)) continue;
    documentRoots.add(path.join(drive, 'Documents'));
    for (const child of fs.readdirSync(drive, { withFileTypes: true })) {
      const directory = path.join(drive, child.name);
      if (isDirectory(child, directory)) documentRoots.add(directory);
    }
  }
  for (const directory of documentRoots) {
    protectedDirs.push(path.join(directory, 'WindowsPowerShell'), path.join(directory, 'PowerShell'));
  }
  for (const directory of [process.env.APPDATA, process.env.LOCALAPPDATA]) {
    if (directory) protectedDirs.push(directory);
  }
  protectedDirs.push(path.join(process.env.APPDATA || path.join(home, 'AppData/Roaming'),
    'Microsoft/Windows/Start Menu/Programs/Startup'));
  if (process.env.ProgramData) protectedDirs.push(path.join(process.env.ProgramData,
    'Microsoft/Windows/Start Menu/Programs/StartUp'));
  const physical = physicalPath(root);
  // A project may live below home or below a drive root. Neither can be an allowed root itself.
  if (containsPath(root, home) || containsPath(physical, physicalPath(home))
      || [root, physical].some(p => pathKey(p) === pathKey(path.parse(p).root))
      || protectedDirs.some(p => overlapsDirectory(root, p))) {
    throw new Error(`Unsafe allowed root: ${root}`);
  }
  return physical;
}
