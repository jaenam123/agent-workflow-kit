import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { atomicJson } from './jobs.mjs';
import { SharedJobs } from './shared-jobs.mjs';
import { processStart } from './process-identity.mjs';
import { schedulerLog, version } from './scheduler-state.mjs';

import { loadConfig, workflowHome } from './config.mjs';

const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

export async function startScheduler(config, options = {}) {
  const shared = new SharedJobs(config, { ...options, owner: 'resident', onRestart: () => void close() });
  let election;
  try { election = await shared.bind(shared.residentAddress, true); }
  catch (error) { if (error.code === 'EADDRINUSE') return null; throw error; }
  const metadata = path.join(config.stateDir, 'scheduler.json');
  let closing;
  function close() {
    return closing ??= (async () => {
      await shared.close();
      try {
        if (JSON.parse(fs.readFileSync(metadata, 'utf8')).nonce === shared.nonce) fs.unlinkSync(metadata);
      } catch (error) { if (error.code !== 'ENOENT') throw error; }
      await new Promise(resolve => election.close(resolve));
      schedulerLog(config, 'resident stopped');
    })();
  }
  try {
    atomicJson(metadata, { pid: process.pid, process_start_time: await (options.processStart ?? processStart)(process.pid),
      started_at: new Date().toISOString(), version, nonce: shared.nonce });
    for (;;) {
      try { await shared.listen(); break; }
      catch (error) { if (error.code !== 'EADDRINUSE') throw error; }
      try { await shared.request({ type: 'handoff', nonce: shared.nonce }); }
      catch (error) {
        if (!shared.legacyReply(error) && !['ENOENT', 'ECONNREFUSED'].includes(error.code) &&
            error.message !== 'Scheduler is starting or releasing the pipe') throw error;
      }
      await delay(200);
    }
    schedulerLog(config, 'resident owns worker pipe');
    return { shared, close };
  } catch (error) { await close(); throw error; }
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
  let config;
  try {
    config = loadConfig();
    const scheduler = await startScheduler(config);
    if (scheduler) {
      process.once('SIGINT', scheduler.close);
      process.once('SIGTERM', scheduler.close);
    }
  } catch (error) {
    const logConfig = config?.stateDir ? config : { stateDir: path.join(workflowHome(), 'state', 'bridge') };
    try { fs.mkdirSync(logConfig.stateDir, { recursive: true }); } catch { /* schedulerLog also reports to stderr */ }
    schedulerLog(logConfig, 'Fatal scheduler startup: ' + error.message);
    process.stderr.write(error.message + '\n');
    process.exitCode = 1;
  }
}
