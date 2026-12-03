import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { SharedJobs } from '../src/shared-jobs.mjs';

const config = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'));
const fake = fileURLToPath(new URL('./fake-worker.mjs', import.meta.url));
const shared = new SharedJobs(config, { commandFor: (_c, _t, dir) => ({
  command: process.execPath, args: [fake, dir, String(config.testDuration ?? 1000), path.join(config.stateDir, 'run.log')],
}) });
process.on('message', async message => {
  if (message.close) { await shared.close(); process.exit(0); }
  try { process.send({ id: message.id, result: await shared.submit(message.task) }); }
  catch (error) { process.send({ id: message.id, error: error.message }); }
});
process.send({ ready: true });
