// Minimal codex exec CLI adapter for the real MCP transport test; no API calls.
import path from 'node:path';
import fs from 'node:fs';
const output = process.argv[process.argv.indexOf('-o') + 1];
const dir = path.dirname(output);
fs.writeFileSync(path.join(dir, 'invocation.json'), JSON.stringify(process.argv.slice(2)));
process.argv = [process.execPath, process.argv[1], dir, '800', path.join(path.dirname(dir), 'run.log')];
await import('./fake-worker.mjs');
