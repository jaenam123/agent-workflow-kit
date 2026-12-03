import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { pathKey, physicalPath } from './paths.mjs';

const sensitiveNames = new Set([
  '.claude', '.codex', '.agents', '.git', '.github', '.vscode', '.idea', '.cargo', '.husky',
  '.mcp.json', 'claude.md', 'agents.md', 'claude.local.md', '.envrc',
  '.npmrc', '.yarnrc', '.yarnrc.yml', '.yarn', '.gitmodules', '.gitattributes',
  '.devcontainer', '.cursor', '.gemini', '.windsurfrules', 'gemini.md', '.pre-commit-config.yaml',
]);
const reviewHints = new Set(['cargo.toml', 'build.rs', 'package.json', 'makefile', 'conftest.py']);

function sensitive(relative) {
  return relative.split(/[\\/]/).some(part => sensitiveNames.has(part.toLowerCase().replace(/[ .]+$/, '')));
}

export function checkWriteEntry(root, entry, allowSensitive) {
  if (entry.includes('..') || path.win32.isAbsolute(entry) || /^[a-z]:/i.test(entry))
    throw new Error('Unsafe write path (must be project-relative without ".."): ' + entry);
  if (allowSensitive !== true && (sensitive(path.join(root, entry)) || sensitive(physicalPath(path.resolve(root, entry)))))
    throw new Error('Sensitive write path requires bridge.allow_sensitive_files: ' + entry);
}

// Git object databases and refs are outside the administrative audit scope.
function gitAdminPath(relative, entry) {
  const match = /(?:^|\/)\.git\/(.*)$/i.exec(relative);
  if (!match) return true;
  const tail = match[1].toLowerCase();
  if (/^(?:head|config(?:\.worktree)?|worktrees\/[^/]+\/config)$/.test(tail)) return !entry.isDirectory();
  if (/^(?:hooks|info)(?:\/|$)|^modules\/.+\/hooks(?:\/|$)/.test(tail)) return true;
  if (/^modules\/.+\/config$/.test(tail)) return !entry.isDirectory();
  return (entry.isDirectory() || entry.isSymbolicLink()) && /^(?:modules(?:\/.*)?|worktrees(?:\/[^/]+)?)$/.test(tail);
}

// A sentinel retains path identity when content cannot safely be hashed.
export function snapshotSensitive(root, { maxFiles = 2000, maxBytes = 50 * 1024 * 1024, maxEntries = 100000 } = {}) {
  const files = [], hints = [], reasons = new Set();
  const buffer = Buffer.alloc(64 * 1024);
  const budgets = new Map();
  function budget(category) {
    if (!budgets.has(category)) budgets.set(category, { entries: 0, files: 0, bytes: 0 });
    return budgets.get(category);
  }
  function fingerprint(relative, entry, category) {
    const full = path.join(root, relative), used = budget(category);
    function sentinel(reason, value) {
      reasons.add(category + ': ' + reason);
      return value;
    }
    try {
      if (pathKey(fs.realpathSync.native(path.dirname(full))) !== pathKey(path.dirname(full)))
        return sentinel('directory replaced during scan', 'unreadable:replaced');
      const stat = fs.lstatSync(full);
      if (stat.isSymbolicLink()) {
        const target = crypto.createHash('sha256').update(fs.readlinkSync(full, { encoding: 'buffer' })).digest('hex');
        return sentinel('link target not scanned', 'link:' + target);
      }
      if (!stat.isFile() || !entry.isFile()) return sentinel('unsupported or replaced file', 'type:' + stat.mode);
      const metadata = stat.size + ':' + stat.mtimeMs;
      if (stat.size > maxBytes - used.bytes) return sentinel('byte limit', 'oversize:' + metadata);
      const fd = fs.openSync(full, fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW ?? 0) | (fs.constants.O_NONBLOCK ?? 0));
      try {
        const same = s => s.isFile() && s.size === stat.size && s.ino === stat.ino && s.dev === stat.dev && s.ctimeMs === stat.ctimeMs;
        const hash = crypto.createHash('sha256');
        if (same(fs.fstatSync(fd))) {
          let remaining = stat.size;
          while (remaining) {
            const n = fs.readSync(fd, buffer, 0, Math.min(remaining, buffer.length), null);
            if (!n) break;
            hash.update(buffer.subarray(0, n));
            used.bytes += n;
            remaining -= n;
          }
          if (!remaining && same(fs.fstatSync(fd)) && same(fs.lstatSync(full))) return hash.digest('hex');
        }
        return sentinel('file changed during scan', 'unstable:' + metadata);
      } finally { fs.closeSync(fd); }
    } catch (error) {
      return sentinel('unreadable file', 'unreadable:' + (error.code ?? 'unknown'));
    }
  }

  const discovery = [], sensitiveDirs = [], hintFiles = [];
  function record(relative, entry, category) {
    const used = budget(category);
    if (++used.files > maxFiles) { reasons.add(category + ': file limit'); return; }
    if (category === 'review hints') hintFiles.push([relative, entry]);
    else files.push([relative, fingerprint(relative, entry, category)]);
  }
  function scan(parent, category) {
    const directory = path.join(root, parent), used = budget(category);
    if (used.entries > maxEntries) return;
    try {
      if (pathKey(fs.realpathSync.native(directory)) !== pathKey(directory)) throw new Error('replaced');
      const dir = fs.opendirSync(directory);
      try {
        let entry;
        while ((entry = dir.readSync())) {
          if (++used.entries > maxEntries) { reasons.add(category + ': directory entry limit'); break; }
          const relative = parent ? parent + '/' + entry.name : entry.name;
          const name = entry.name.toLowerCase().replace(/[ .]+$/, '');
          const next = category === 'discovery' && sensitiveNames.has(name) ? name : category;
          if (next === 'discovery') {
            if (entry.isDirectory()) {
              if (name !== 'node_modules' && name !== 'target') discovery.push(relative);
            } else if (reviewHints.has(name)) record(relative, entry, 'review hints');
          } else if (gitAdminPath(relative, entry)) {
            if (entry.isDirectory()) sensitiveDirs.push([relative, next]);
            else record(relative, entry, next);
          }
        }
      } finally { dir.closeSync(); }
    } catch { reasons.add(category + ': unreadable or replaced directory'); }
  }
  scan('', sensitive(root) ? 'project' : 'discovery');
  while (sensitiveDirs.length || discovery.length) {
    if (sensitiveDirs.length) scan(...sensitiveDirs.pop());
    else scan(discovery.pop(), 'discovery');
  }
  for (const [relative, entry] of hintFiles) hints.push([relative, fingerprint(relative, entry, 'review hints')]);
  return { version: 3, files, hints, truncated: reasons.size > 0, reasons: [...reasons] };
}

export function sensitiveAudit(before, after) {
  const older = before.version !== 3;
  const reasons = [...new Set([...(before.reasons ?? []), ...after.reasons])];
  if (older) reasons.push('baseline used an older audit scope');
  function differences(previous, current) {
    const old = new Map(previous), fresh = new Map(current);
    const changes = [];
    for (const name of [...new Set([...old.keys(), ...fresh.keys()])].sort()) {
      if (old.get(name) === fresh.get(name)) continue;
      let change = 'modified';
      if (!old.has(name)) change = before.truncated || older ? 'possibly_added' : 'added';
      if (!fresh.has(name)) change = after.truncated || older ? 'possibly_removed' : 'removed';
      changes.push({ path: name, change });
    }
    return changes;
  }
  const changes = differences(before.files, after.files);
  const incomplete = Boolean(before.truncated || after.truncated || older);
  const confirmed = changes.some(c => !c.change.startsWith('possibly_'));
  return {
    sensitive_review_status: confirmed ? 'changed' : incomplete ? 'incomplete' : 'clean',
    sensitive_changes: changes.map(c => c.path), sensitive_change_details: changes,
    sensitive_snapshot_truncated: incomplete,
    ...(incomplete ? { sensitive_review_warning: reasons.join(', ') || 'incomplete snapshot' } : {}),
    review_hint_files: [...differences(before.hints, after.hints),
      ...changes.filter(c => reviewHints.has(path.posix.basename(c.path).toLowerCase()))].map(c => c.path).sort(),
  };
}
