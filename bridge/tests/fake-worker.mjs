// Stands in for `codex exec`: reads the prompt, logs start/end, writes a valid report.
import fs from 'node:fs';
import path from 'node:path';

const [jobDir, ms, logFile] = process.argv.slice(2);
if (process.env.WF_WORKER !== '1' || process.env.CODEX_PIPELINE_WORKER !== '1') {
  throw new Error('Missing worker environment flags');
}
let input = '';
process.stdin.on('data', chunk => { input += chunk; });
process.stdin.on('end', async () => {
  fs.appendFileSync(logFile, `start ${Date.now()} ${path.basename(jobDir)}\n`);
  console.log(JSON.stringify({ type: 'thread.started', thread_id: crypto.randomUUID() }));
  if (ms === 'reconnect') console.log(JSON.stringify({ type: 'error', message: 'Reconnecting... 5/5' }));
  console.log(JSON.stringify({ type: 'item.completed', item: { id: 'p1', type: 'agent_message', text: 'PROGRESS 2/4: edit files.\n' } }));
  if (ms === 'hold') {
    while (!fs.existsSync(path.join(jobDir, 'release'))) await new Promise(resolve => setTimeout(resolve, 25));
  } else if (ms !== 'reconnect') await new Promise(resolve => setTimeout(resolve, Number(ms)));
  fs.writeFileSync(path.join(jobDir, 'worker-report.json'), JSON.stringify({
    reported_status: 'completed', summary: 'ok', artifacts: [], tests: [], unresolved_issues: [],
  }));
  console.log(JSON.stringify({ type: 'turn.completed', usage: {} }));
  fs.appendFileSync(logFile, `end ${Date.now()} ${path.basename(jobDir)}\n`);
});
