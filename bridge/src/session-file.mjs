import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

export const sessionId = /^(?:default|[A-Za-z0-9-]{8,64})$/;

export function threadSession(raw) {
  // Unicode White_Space matches Rust str::trim (including U+0085).
  const id = raw?.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, '');
  if (!id) return undefined;
  const key = /^[A-Za-z0-9-]{5,61}$/.test(id) ? id :
    createHash('sha256').update(id, 'utf8').digest('hex').slice(0, 32);
  return 't3-' + key;
}

export const toolSession = explicit => explicit ?? threadSession(process.env.T3CODE_THREAD_ID);

// Mirrored from wf-harness/src/codex_settings.rs (checked in the bridge tests).
export const defaultSession = Object.freeze({
  main: Object.freeze({ model: 'high', effort: 'high', fast: false }),
  claude_slots: Object.freeze([]),
  gpt_slots: Object.freeze([Object.freeze({ model: 'mid', effort: 'high', trait: 'auto', fast: false })]),
  mode: 'general',
});

export function readObject(file, relative) {
  let raw;
  try { raw = fs.readFileSync(file, 'utf8'); }
  catch (error) {
    if (error.code === 'ENOENT') return undefined;
    throw new Error(`Cannot read ${relative} (${error.code ?? 'read failed'})`);
  }
  let value;
  try { value = JSON.parse(raw.replace(/^\uFEFF/, '')); }
  catch { throw new SyntaxError(`Invalid JSON in ${relative}`); }
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error(`Expected an object in ${relative}`);
  return value;
}

export function readSession(stateDir, session) {
  if (typeof session !== 'string' || !sessionId.test(session)) throw new Error('Invalid session ID');
  const file = `sessions/${session}.json`;
  return readObject(path.join(stateDir, file), 'state/bridge/' + file);
}
