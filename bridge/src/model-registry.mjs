import fs from 'node:fs';
import path from 'node:path';

// Keep the default concrete GPT IDs with their historical names. Several
// historical names can select the same tier, but only one supplies its default.
const legacy = {
  gpt: { astra: ['high', 'gpt-6.2-astra'], sol: ['mid', 'gpt-6.2-sol'], terra: ['mid'], luna: ['low', 'gpt-6-luna'] },
  claude: { fable: ['opus'] },
};
export const defaultRegistry = Object.freeze({
  gpt: Object.freeze(Object.fromEntries(Object.values(legacy.gpt).filter(([, id]) => id))),
  claude: Object.freeze({ opus: 'opus', sonnet: 'sonnet', haiku: 'haiku' }),
});

export function lookupModelKey(models, family, key) {
  if (key === undefined || Object.hasOwn(models, key)) return key;
  const alias = Object.hasOwn(legacy[family], key) && legacy[family][key][0];
  if (alias && Object.hasOwn(models, alias)) return alias;
}

export function normalizeModel(models, family, key) {
  const resolved = lookupModelKey(models, family, key);
  if (key === undefined || resolved !== undefined) return resolved;
  throw new Error(`Unknown worker model: ${key}. Available: ${Object.keys(models).join(', ') || 'none'}`);
}

export const validModelId = id => typeof id === 'string' && /^[A-Za-z0-9][A-Za-z0-9._:\[\]-]*$/.test(id);

// Only the two flat tables and double-quoted string values used by models.toml.
export function parseModelRegistry(source) {
  const registry = {};
  let entries;
  // Same grammar as the panel, mod and harness readers: only space and tab count
  // as whitespace, and IDs are literal (no escapes).
  for (const [index, raw] of source.replace(/^﻿/, '').split(/\r?\n/).entries()) {
    const line = raw.replace(/^[ \t]+|[ \t]+$/g, '');
    if (!line || line.startsWith('#')) continue;
    const header = /^\[(gpt|claude)\]$/.exec(line);
    if (header && !Object.hasOwn(registry, header[1])) {
      entries = registry[header[1]] = Object.create(null);
      continue;
    }
    const pair = /^([A-Za-z0-9_-]+)[ \t]*=[ \t]*"([^"]*)"[ \t]*(?:#.*)?$/.exec(line);
    if (!pair || !entries || Object.hasOwn(entries, pair[1])) throw new Error(`Invalid models.toml at line ${index + 1}`);
    if (!validModelId(pair[2])) throw new Error(`Invalid model ID at line ${index + 1}`);
    entries[pair[1]] = pair[2];
  }
  for (const family of ['claude', 'gpt']) {
    if (!registry[family]) throw new Error(`Missing [${family}] in models.toml`);
    registry[family] = Object.freeze({ ...registry[family] });
  }
  return Object.freeze(registry);
}

export function registryReader(home, warn) {
  const file = path.join(home, 'presets', 'models.toml');
  let stamp, cached, lastWarning;
  return () => {
    let source, next;
    try {
      const stat = fs.statSync(file, { bigint: true });
      next = `${stat.mtimeNs}:${stat.size}:${stat.ino}`;
      if (next === stamp) return cached;
      source = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(fs.readFileSync(file));
    } catch (error) {
      const detail = error.code === 'ERR_ENCODING_INVALID_ENCODED_DATA' ? 'invalid UTF-8' : error.code ?? 'read failed';
      if (error.code !== 'ENOENT' && lastWarning !== error.code) warn(`Cannot read presets/models.toml (${error.code}). Using built-in model defaults.`,
        `Warning: models.toml (${detail}). Using built-in model defaults.`);
      lastWarning = error.code;
      stamp = undefined;
      return defaultRegistry;
    }
    try { cached = parseModelRegistry(source); }
    catch (error) {
      const detail = error.message.replace(/^Invalid .* at line (\d+)$/, 'invalid entry on line $1')
        .replace(/^Missing (\[\w+\]) in models\.toml$/, 'missing $1');
      warn(`Cannot parse presets/models.toml (${error.message}). Using built-in model defaults.`,
        `Warning: models.toml (${detail}). Using built-in model defaults.`);
      cached = defaultRegistry;
    }
    stamp = next;
    lastWarning = undefined;
    return cached;
  };
}
