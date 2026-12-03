import fs from 'node:fs';
import path from 'node:path';
import { execFile, execFileSync } from 'node:child_process';
import { promisify } from 'node:util';

const run = promisify(execFile);
import { workflowHome } from './config.mjs';

const powershell = path.join(process.env.SystemRoot ?? '', 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
const psArgs = script => ['-NoProfile', '-NonInteractive', '-Command', "$ErrorActionPreference='Stop';" + script];
const options = { encoding: 'utf8', windowsHide: true, timeout: 10000 };
export function windowsScript(script, env) {
  return execFileSync(powershell, psArgs(script), { ...options, env }).trim();
}
export function alive(pid) {
  if (!Number.isSafeInteger(pid) || pid < 1) return false;
  try { process.kill(pid, 0); return true; } catch (error) { return error.code === 'EPERM'; }
}
const harness = path.join(workflowHome(), 'bin', 'wf-harness.exe');

async function lookup(pid) {
  if (process.platform !== 'win32') {
    const stat = await fs.promises.readFile('/proc/' + pid + '/stat', 'utf8');
    return stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19];
  }
  try {
    const { stdout } = await run(harness, ['proc-start', String(pid)], options);
    return stdout.trim() || null;
  } catch (error) {
    // A missing harness, or an older one without proc-start (it prints its usage), falls back to PowerShell.
    const older = /usage:/.test(`${error.stdout ?? ''}${error.stderr ?? ''}`);
    if (error.code !== 'ENOENT' && !older) throw error;
  }
  const script = "$p=Get-Process -Id " + pid + " -ErrorAction SilentlyContinue; if ($p) { try { " +
    "$time=$p.StartTime; if ($time) { $time.ToUniversalTime().ToFileTimeUtc() } } " +
    "catch [System.ComponentModel.Win32Exception] { if ($_.Exception.NativeErrorCode -ne 5) { throw } } }";
  return (await run(powershell, psArgs(script), options)).stdout.trim() || null;
}

// Share in-flight lookups only. Caching another process's completed lookup could mask PID reuse.
export function identityReader(read = lookup) {
  const pending = new Map();
  let self;
  return async function start(pid) {
    if (!Number.isSafeInteger(pid) || pid <= 0) return null;
    if (pid === process.pid && self) return self;
    if (!pending.has(pid)) pending.set(pid, (async () => {
      try {
        const value = await read(pid);
        if (value === null) return null;
        if (!/^\d+$/.test(value)) throw new Error('Invalid process creation time');
        if (pid === process.pid) self = value;
        return value;
      } catch (error) {
        if (['ENOENT', 'ESRCH', 'EPERM', 'EACCES'].includes(error.code) || !alive(pid)) return null;
        throw error;
      }
    })().finally(() => pending.delete(pid)));
    return pending.get(pid);
  };
}
export const processStart = identityReader();
export async function childStart(pid) {
  const start = await processStart(pid);
  if (!start) throw new Error('Worker identity unavailable before prompt delivery');
  return start;
}
export async function stopAdopted(pid, start) {
  if (!Number.isSafeInteger(pid) || pid <= 0 || !/^\d+$/.test(start)) return;
  if (process.platform === 'win32') {
    // Holding the verified process handle prevents PID reuse during taskkill.
    await run(powershell, psArgs(`$p=[Diagnostics.Process]::GetProcessById(${pid});$null=$p.Handle;
      if ($p.StartTime.ToUniversalTime().ToFileTimeUtc() -eq [int64]'${start}' -and !$p.HasExited) {
        & "$env:SystemRoot\\System32\\taskkill.exe" /PID ${pid} /T /F; exit $LASTEXITCODE }`), options);
  } else if (await processStart(pid) === String(start)) process.kill(pid, 'SIGKILL');
}
