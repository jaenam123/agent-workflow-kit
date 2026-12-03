import fs from 'node:fs';
import path from 'node:path';
import { displayHomePaths } from './paths.mjs';
import { toolSession } from './session-file.mjs';

export function isWorker(env) {
  return [env.WF_WORKER, env.CODEX_PIPELINE_WORKER].some(value =>
    Boolean(value) && !['0', 'false', 'no'].includes(value.toLowerCase()));
}

async function startServer() {
  const { loadConfig, workflowHome } = await import('./config.mjs');
  const { McpServer } = await import('@modelcontextprotocol/sdk/server/mcp.js');
  const { StdioServerTransport } = await import('@modelcontextprotocol/sdk/server/stdio.js');
  const { z } = await import('zod');
  const { Jobs, Task, SubmitInput, info, jobResult, terminal } = await import('./jobs.mjs');
  const { version } = await import('./scheduler-state.mjs');
  const { SharedJobs } = await import('./shared-jobs.mjs');
  const { workerSettings } = await import('./worker-settings.mjs');
  const home = workflowHome();
  let config, shared;
  const configuration = () => config ??= loadConfig(home);
  // All Claude connections submit through one local scheduler. Metadata reads
  // remain passive and never start workers or a model.
  const state = path.join(home, 'state', 'bridge');
  const sessionCache = new Map();
  // Resolve on the client connection, before crossing into the shared scheduler.
  const submit = input => (shared ??= new SharedJobs(configuration())).submit({
    ...input, session: toolSession(input.session),
  });
  function readJob(id) {
    if (!/^[0-9a-f-]{36}$/.test(id)) throw new Error('Invalid job ID');
    const job = JSON.parse(fs.readFileSync(path.join(state, id, 'job.json'), 'utf8'));
    if (job.id !== id) throw new Error('Saved identity mismatch');
    return job;
  }
  const view = job => Jobs.prototype.view.call({ config: configuration(), state, sessionCache: shared?.jobs?.sessionCache ?? sessionCache }, job);
  async function status(id, seconds, after) {
    const until = Date.now() + seconds * 1000;
    let job = readJob(id);
    while ((!terminal.has(job.status) || job.recovery?.pending) && Date.now() < until && (after === undefined || job.revision <= after)) {
      await new Promise(resolve => setTimeout(resolve, Math.min(200, until - Date.now())));
      job = readJob(id);
    }
    return view(job);
  }
  function result(id) {
    const job = readJob(id);
    return jobResult(job, path.join(state, id), view(job));
  }
  const server = new McpServer({ name: 'pipeline_workers', version }, {
    instructions: 'Call worker_settings first and pass its returned session to worker_submit. Call pipeline_info to inspect projects and capacity. Inspect worker_result evidence before acceptance.',
  });
  const answer = value => ({ content: [{ type: 'text', text: JSON.stringify(value) }] });
  function register(name, description, schema, callback, readOnly = false) {
    server.registerTool(name, { description, inputSchema: schema, annotations: { readOnlyHint: readOnly, destructiveHint: !readOnly, openWorldHint: !readOnly } }, async input => {
      try { return answer(await callback(input)); }
      catch (error) {
        const message = name === 'pipeline_info' || name === 'worker_settings' ? displayHomePaths(error.message) : error.message;
        return { ...answer({ error: message }), isError: true };
      }
    });
  }
  register('worker_settings', 'Read current worker settings and routing instructions. Omit session in T3 Code to use its thread. Use the returned session key for worker_submit.', z.object({ session: Task.shape.session }).strict(), i => workerSettings(home, state, i.session, config, shared?.jobs?.sessionCache), true);
  register('pipeline_info', 'List registered projects, allowed roots, model catalog, worker profiles, per-session slots or legacy pools, and evidence boundaries. Omit session in T3 Code to inspect its thread slots. Does not start any model.', z.object({ session: Task.shape.session }), i => info(configuration(), state, toolSession(i.session), shared?.jobs?.sessionCache ?? sessionCache), true);
  register('worker_submit', 'Queue one authorized worker task. family defaults to gpt. The optional claude backend requires bridge.claude_workers and read-only mode. Pass the session returned by worker_settings. Explicit "default" shares the slots in sessions/default.json (built-in settings when absent). Omitting session uses the T3 Code thread if set, otherwise legacy unlimited scheduling with a warning. project is a registered name or an absolute directory under allowed_roots. In slot mode model requests a catalog model and effort prefers a matching free slot; explicit profile supplies model/effort defaults, and omitting both model and profile allows any model. role selects an exact slot trait within that model, then the same family, then auto slots if neither is configured: debate-attack/defense, impl-main/sub, review-main/sub, research-main/sub. role auto targets only auto slots. Busy matching roles wait; unrelated fixed roles are never substituted. Unknown or unavailable models and roles without an exact, family or auto slot are errors. Slots supply the actual model, effort, fast service tier and trait. An empty slot list queues all valid jobs with a warning, including model and role requests. Unreadable session files reuse cached settings or hold jobs until readable. Legacy sessions retain profile defaults and pool modes. network=true enables live web search for online work. Same project/task_id plus identical input is idempotent across sessions. workspace-write requires allowed_files; overlap conflicts skip only that job. Capacity waits keep FIFO per session/model/role (legacy: class) and do not reserve files. Settings are read at start from sessions/<session>.json. Provider limits still apply. Returns job_id immediately. A Codex follow-up may resume a known Codex job once, keeping its exact model ID.', SubmitInput, submit);
  register('worker_status', 'Read job state; optionally wait up to 30 seconds for completion or a revision change. Prefer this over rapid polling.', z.object({ job_id: z.string().uuid(), wait_seconds: z.number().int().min(0).max(30).default(0), after_revision: z.number().int().optional() }), i => status(i.job_id, i.wait_seconds, i.after_revision), true);
  register('worker_result', 'Read the worker report, actual command events and artifact hashes. completed is execution completion, not user or orchestrator approval.', z.object({ job_id: z.string().uuid() }), i => result(i.job_id), true);
  register('worker_cancel', 'Cancel a queued job or ask its owner to terminate the worker process tree. Does not undo changes already made.', z.object({ job_id: z.string().uuid() }), async i => {
    const job = readJob(i.job_id);
    if (terminal.has(job.status)) return view(job);
    const jobs = shared?.jobs;
    if (jobs && !jobs.closed && jobs.jobs.has(i.job_id)) return jobs.stop(jobs.get(i.job_id), 'cancelled');
    fs.writeFileSync(path.join(state, i.job_id, 'cancel.request.json'), JSON.stringify({ requested_at: new Date().toISOString() }));
    return { ...view(job), cancellation_requested: true };
  });
  register('worker_list', 'List recent jobs without their full prompts or reports.', z.object({ limit: z.number().int().min(1).max(50).default(10) }), i => {
    if (!fs.existsSync(state)) return [];
    return fs.readdirSync(state).filter(name => /^[0-9a-f-]{36}$/.test(name)).map(readJob).sort((a, b) => b.created_at.localeCompare(a.created_at)).slice(0, i.limit).map(view);
  }, true);
  let closing = false;
  async function shutdown() {
    if (closing) return;
    closing = true;
    await shared?.close();
    await server.close();
    process.exit(0);
  }
  process.on('SIGINT', () => void shutdown());
  process.on('SIGTERM', () => void shutdown());
  process.stdin.on('end', () => void shutdown());
  await server.connect(new StdioServerTransport());
}

// Older Node 22 releases do not expose import.meta.main.
if (import.meta.main ?? (process.argv[1] && fs.existsSync(process.argv[1]) && fs.realpathSync(process.argv[1]) === import.meta.filename)) {
  if (isWorker(process.env)) {
    process.stderr.write('pipeline_workers cannot start inside a worker session.\n');
    process.exitCode = 1;
  } else {
    await startServer();
  }
}
