import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { windowsScript } from './process-identity.mjs';
import { defaultLogBytes } from './scheduler-log.mjs';
export { schedulerLog } from './scheduler-log.mjs';

export const version = '0.6.0';
export const protocol = 3;
export const defaults = Object.freeze({ tickMs: 5000, streamRetrySeconds: 120, capacityRetrySeconds: 600,
  defaultCeilingSeconds: 14400, maxCeilingSeconds: 43200, logBytes: defaultLogBytes });

export function readToken(state) {
  const token = fs.readFileSync(path.join(state, 'scheduler.token'), 'utf8').trim();
  if (!/^[a-f0-9]{64}$/.test(token)) throw new Error('Invalid scheduler.token');
  return token;
}
export function ensureToken(state) {
  try { return readToken(state); } catch (error) { if (error.code !== 'ENOENT') throw error; }
  const temp = path.join(state, `scheduler.token.${crypto.randomUUID()}.tmp`);
  if (process.platform === 'win32') {
    windowsScript(`$sid=[Security.Principal.WindowsIdentity]::GetCurrent().User;
        $acl=New-Object Security.AccessControl.FileSecurity;
        $acl.SetAccessRuleProtection($true,$false);
        $acl.SetOwner($sid);
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid,'FullControl','Allow'));
        $f=[IO.FileStream]::new($env:BRIDGE_TOKEN_TEMP,'CreateNew',[Security.AccessControl.FileSystemRights]::FullControl,
          [IO.FileShare]::None,4096,[IO.FileOptions]::None,$acl); $f.Dispose()`, { ...process.env, BRIDGE_TOKEN_TEMP: temp });
  } else fs.writeFileSync(temp, '', { flag: 'wx', mode: 0o600 });
  try {
    fs.writeFileSync(temp, crypto.randomBytes(32).toString('hex') + '\n');
    // Publish a fully protected, complete file without ever replacing a peer's secret.
    try { fs.linkSync(temp, path.join(state, 'scheduler.token')); }
    catch (error) { if (error.code !== 'EEXIST') throw error; }
    return readToken(state);
  } finally { fs.unlinkSync(temp); }
}
