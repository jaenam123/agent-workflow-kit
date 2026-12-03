import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import net from 'node:net';
import { Jobs } from './jobs.mjs';
import { ensureToken, readToken, schedulerLog, version, protocol } from './scheduler-state.mjs';

const unavailable = new Set(['ENOENT', 'ECONNREFUSED', 'EADDRINUSE']);
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

export class SharedJobs {
  constructor(config, options = {}) {
    this.config = config;
    this.options = options;
    this.owner = options.owner ?? 'fallback';
    this.nonce = crypto.randomUUID();
    fs.mkdirSync(config.stateDir, { recursive: true });
    const state = fs.realpathSync.native(config.stateDir);
    const key = crypto.createHash('sha256').update(process.platform === 'win32' ? state.toLowerCase() : state).digest('hex').slice(0, 24);
    const name = 'wf-bridge-v1-' + key;
    this.address = process.platform === 'win32' ? '\\\\.\\pipe\\' + name :
      process.platform === 'linux' ? '\0' + name : path.join(state, name + '.sock');
    this.residentAddress = this.address + '-resident';
    this.jobs = null;
    this.server = null;
    this.starting = null;
    this.closing = false;
    this.draining = false;
  }

  ping() { return { ok: true, pid: process.pid, version, nonce: this.nonce, owner: this.owner }; }

  async dispatch(input, election, wire = false) {
    const token = Buffer.from(typeof input?.token === 'string' ? input.token : '');
    const secret = Buffer.from(this.token);
    if (token.length !== secret.length || !crypto.timingSafeEqual(token, secret)) throw new Error('Unauthorized');
    if (wire && input.protocol !== protocol) throw new Error('Unsupported scheduler protocol');
    if (input.resident_only && this.owner !== 'resident') throw new Error('Scheduler is draining');
    if (input.type === 'ping') return this.ping();
    if (election || !this.jobs || this.jobs.closed) throw new Error('Scheduler is starting or releasing the pipe');
    if (input.type === 'handoff' && this.owner === 'fallback') {
      const resident = await this.request({ type: 'ping' }, this.residentAddress);
      if (resident.owner !== 'resident' || resident.nonce !== input.nonce) throw new Error('Resident identity mismatch');
      this.draining = true;
      this.checkIdle();
      return this.ping();
    }
    const jobs = this.jobs;
    if (['status', 'drain', 'restart'].includes(input.type)) {
      const active = [...jobs.jobs.values()].filter(j => jobs.busy(j) && !(input.type === 'restart' && j.status === 'queued')).map(j => j.id);
      if (input.force && input.yes !== true) return { ...this.ping(), requires_yes: true, jobs: active };
      if (input.type !== 'status') {
        this.draining = true;
        if (input.type === 'restart') this.restart = jobs.restarting = true;
        if (input.force) await Promise.all(active.map(async id => {
          const j = jobs.get(id);
          if (j.recovery?.pending) {
            j.recovery.pending = false; j.final_report = 'Cancelled by forced scheduler drain'; jobs.save(j);
          } else if (j.stop_status && jobs.busy(j)) {
            j.stop_status = 'cancelled'; jobs.save(j);
          } else await jobs.stop(j, 'cancelled');
        }));
        this.checkIdle();
      }
      return { ...this.ping(), draining: this.draining, restarting: Boolean(this.restart), jobs: active };
    }
    if (input.type !== 'submit') throw new Error('Unknown scheduler request');
    if (this.owner === 'fallback' && !this.draining && fs.existsSync(path.join(this.config.stateDir, 'scheduler.json'))) {
      try { this.draining = (await this.request({ type: 'ping' }, this.residentAddress)).owner === 'resident'; }
      catch (error) {
        if (this.legacyReply(error)) throw new Error('Scheduler is starting or releasing the pipe');
        if (!unavailable.has(error.code)) throw error;
      }
      if (this.draining) this.checkIdle();
    }
    if (this.draining || this.closing) throw new Error('Scheduler is draining');
    try { return jobs.submit(input.task); } finally { this.checkIdle(); }
  }

  legacyReply(error) {
    if (!error.fromScheduler || ['Unauthorized', 'Unsupported scheduler protocol', 'Resident identity mismatch', 'Scheduler is draining',
        'Scheduler is starting or releasing the pipe'].includes(error.message)) return false;
    schedulerLog(this.config, 'Waiting for legacy scheduler owner: ' + error.message);
    return true;
  }

  async bind(address, election = false) {
    this.token = ensureToken(this.config.stateDir);
    const server = net.createServer(socket => {
      socket.setEncoding('utf8');
      socket.setTimeout(10000, () => socket.destroy());
      socket.on('error', () => {});
      let data = '', answered = false;
      socket.on('data', async chunk => {
        if (answered) return;
        data += chunk;
        if (Buffer.byteLength(data) > 256 * 1024) { answered = true; socket.destroy(); return; }
        const newline = data.indexOf('\n');
        if (newline < 0) return;
        answered = true;
        let reply;
        try { reply = await this.dispatch(JSON.parse(data.slice(0, newline)), election, true); }
        catch (error) { reply = { error: error.message, owner: this.owner }; }
        socket.end(JSON.stringify(reply) + '\n');
      });
    });
    await new Promise((resolve, reject) => {
      server.once('error', reject);
      server.listen({ path: address, exclusive: true }, () => {
        server.off('error', reject);
        server.on('error', error => process.stderr.write(`Worker IPC failed: ${error.message}\n`));
        resolve();
      });
    });
    try {
      const pong = await this.request({ type: 'ping' }, address);
      if (pong.pid !== process.pid || pong.nonce !== this.nonce) throw new Error('Pipe ownership verification failed');
    } catch (error) { server.close(); throw error; }
    return server;
  }

  async listen() {
    if (this.server?.listening) return;
    if (this.starting) return this.starting;
    this.starting = (async () => {
      const server = await this.bind(this.address);
      try {
        this.draining = false;
        this.restart = false;
        this.jobs = await Jobs.open(this.config, { ...this.options, ownsPipe: true, onIdle: () => this.checkIdle() });
        this.server = server;
      } catch (error) { server.close(); throw error; }
    })();
    try { await this.starting; } finally { this.starting = null; }
  }

  async request(input, address = this.address, timeout = 10000) {
    const token = readToken(this.config.stateDir);
    return new Promise((resolve, reject) => {
      const socket = net.createConnection(address);
      let data = '', settled = false;
      const finish = (error, value) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        socket.destroy();
        if (error) reject(error); else resolve(value);
      };
      socket.setEncoding('utf8');
      const timer = setTimeout(() => finish(new Error('Worker IPC timed out; retry with the same task_id.')), timeout);
      socket.once('error', error => finish(error));
      socket.once('connect', () => socket.write(JSON.stringify({ ...input, protocol, token }) + '\n'));
      socket.on('data', chunk => {
        data += chunk;
        if (Buffer.byteLength(data) > 256 * 1024) return finish(new Error('Oversized worker IPC response'));
        const newline = data.indexOf('\n');
        if (newline < 0) return;
        try {
          const reply = JSON.parse(data.slice(0, newline));
          if (reply.error && !reply.job_id) finish(Object.assign(new Error(reply.error), { fromScheduler: true, owner: reply.owner })); else finish(null, reply);
        } catch (error) { finish(error); }
      });
      socket.once('close', () => finish(new Error('Worker IPC closed; retry with the same task_id.')));
    });
  }

  async submit(task) {
    if (this.closing) throw new Error('Bridge connection is closing');
    for (let attempt = 0; attempt < 50; attempt++) {
      try { return await this.request({ type: 'submit', task }); }
      catch (error) {
        if (error.message === 'Scheduler is draining' && error.owner === 'fallback') return this.submitToResident(task);
        if (error.message === 'Scheduler is starting or releasing the pipe') { await delay(20); continue; }
        if (!unavailable.has(error.code)) throw error;
      }
      // A resident elected while the previous fallback was draining gets priority.
      try { await this.request({ type: 'ping' }, this.residentAddress); }
      catch (error) {
        if (this.legacyReply(error)) { await delay(200); continue; }
        if (!unavailable.has(error.code)) throw error;
        try { await this.listen(); } catch (e) { if (!unavailable.has(e.code)) throw e; }
      }
      await delay(20);
    }
    throw new Error('Worker scheduler could not start; retry with the same task_id.');
  }

  async submitToResident(task) {
    const deadline = Date.now() + 60000;
    const remaining = () => Math.max(1, Math.min(10000, deadline - Date.now()));
    while (!this.closing && Date.now() < deadline) {
      try {
        const owner = await this.request({ type: 'ping' }, this.address, remaining()).catch(error => {
          if (this.legacyReply(error)) return {};
          throw error;
        });
        if (owner.owner === 'resident' && Date.now() < deadline)
          return await this.request({ type: 'submit', task, resident_only: true }, this.address, remaining());
      } catch (error) {
        if (!unavailable.has(error.code) && !(error.fromScheduler && error.owner === 'fallback') &&
            error.message !== 'Scheduler is starting or releasing the pipe') throw error;
      }
      await delay(Math.min(200, remaining()));
    }
    throw new Error('Resident scheduler did not accept the handoff within 60 seconds');
  }

  checkIdle() {
    const manager = this.jobs;
    if (!manager || manager.closed || !manager.isIdle()) return;
    if (this.owner === 'resident') {
      if (this.restart) setImmediate(() => this.options.onRestart?.());
    } else {
      const server = this.server;
      this.server = null;
      this.jobs = null;
      void manager.close().then(() => { server?.close(); });
    }
  }

  async close() {
    this.closing = true;
    if (this.starting) await this.starting.catch(() => {});
    while (this.jobs && !this.jobs.isIdle()) await delay(50);
    if (this.jobs && !this.jobs.closed) await this.jobs.close();
    if (this.server?.listening) await new Promise(resolve => this.server.close(resolve));
  }
}
