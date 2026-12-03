import fs from 'node:fs';
import path from 'node:path';

export const defaultLogBytes = 1024 * 1024;

export function schedulerLog(config, message) {
  try {
    fs.mkdirSync(config.stateDir, { recursive: true });
    const file = path.join(config.stateDir, 'scheduler.log');
    const cap = config.supervision?.logBytes ?? defaultLogBytes;
    const line = Buffer.from(`${new Date().toISOString()} ${message}\n`).subarray(0, cap);
    const bytes = fs.statSync(file, { throwIfNoEntry: false })?.size ?? 0;
    fs.writeFileSync(file, line, { flag: bytes + line.length > cap ? 'w' : 'a' });
  } catch (error) { process.stderr.write('Scheduler log unavailable: ' + error.message + '\n'); }
}
