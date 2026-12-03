import path from 'node:path';
import { displayHomePaths } from './paths.mjs';
import { readBridgeOptions } from './config.mjs';
import { PANEL_DEFAULT_SESSION, canonicalSession, effectiveSessionSlots } from './jobs.mjs';
import { lookupModelKey, registryReader } from './model-registry.mjs';
import { defaultSession as builtin, readObject, readSession as readFileSettings, toolSession } from './session-file.mjs';
export { sessionId } from './session-file.mjs';

export const defaultSession = Object.freeze({ ...builtin, workflow: 'revision' });

export function readSession(stateDir, session) {
  const settings = readFileSettings(stateDir, session);
  if (settings === undefined) return undefined;
  for (const key of Object.keys(settings)) {
    if (['research', 'study', 'air', 'profile_request'].includes(key) || key.endsWith('_options')) delete settings[key];
  }
  if (typeof settings.mode !== 'number') settings.mode = 'general';
  settings.workflow = 'revision';
  return settings;
}

function modelSettings(settings, family, registry) {
  const models = registry[family];
  const key = lookupModelKey(models, family, settings.model);
  return {
    model: key ?? settings.model,
    model_id: key === undefined ? null : models[key],
    effort: typeof settings.effort === 'string' ? settings.effort : 'unspecified',
    fast: settings.fast === true,
  };
}

function modelLabel(model, models) {
  const choices = Object.keys(models).sort().join(', ') || 'none';
  return `${model.model} (${model.model_id ?? 'unknown; valid: ' + choices})`;
}

function slotLabels(slots, models) {
  return slots.map(slot => `${modelLabel(slot, models)} / ${slot.effort} / ${slot.trait}`).join(', ');
}

export function workerSettings(home, stateDir, requested, config, sessionCache) {
  let session = canonicalSession(toolSession(requested) ?? 'default');
  // panel-default is an explicit live alias of the default template (hookless hosts).
  const alias = session === PANEL_DEFAULT_SESSION;
  let settings = readSession(stateDir, alias ? 'default' : session);
  let source = session === 'default' || alias ? 'default' : 'session';
  if (settings === undefined && session !== 'default' && !alias) {
    if (!session.startsWith('t3-')) session = 'default';
    settings = readSession(stateDir, 'default');
    source = 'default';
  }
  if (settings === undefined) source = 'built-in';
  settings ??= defaultSession;
  const warnings = [];
  const registryWarnings = [];
  const catalog = registryReader(home, (message, detail) => {
    registryWarnings.push(message);
    warnings.push(detail);
  })();
  const overrides = config ? config.modelOverrides : readBridgeOptions(home).models;
  const registry = { ...catalog, gpt: overrides ?? catalog.gpt };
  const models = { models: registry.gpt, claudeModels: registry.claude };
  function slotsFor(family) {
    const cacheKey = family === 'gpt' ? session : 'claude:' + session;
    const slots = effectiveSessionSlots(models, settings, family, sessionCache?.get(cacheKey));
    if (slots.slots_warning) {
      const warning = sessionCache ? slots.slots_warning : slots.slots_warning.replace(
        'using legacy session pools', 'scheduler uses its last good slots if cached, otherwise legacy session pools');
      warnings.push('Warning: ' + warning);
    }
    if (slots.slots_error) warnings.push(`Warning: ${family.toUpperCase()} slots unavailable. ${slots.slots_error}`);
    return slots;
  }
  const claude = slotsFor('claude'), gpt = slotsFor('gpt');
  function displaySlots(slots, family) {
    return (slots.slots ?? []).map(slot => ({
      ...modelSettings(slot, family, registry), trait: slot.trait ?? 'auto',
    }));
  }
  const claudeSlots = displaySlots(claude, 'claude'), gptSlots = displaySlots(gpt, 'gpt');
  let presetName = null;
  try {
    const preset = readObject(path.join(home, 'panel', 'preset.json'), 'panel/preset.json');
    if (preset !== undefined) {
      if (typeof preset.name !== 'string' || !preset.name.trim()) throw new Error('Missing preset name in panel/preset.json');
      presetName = preset.name;
    }
  } catch (error) { warnings.push('Warning: ' + error.message); }
  const lines = ['Worker settings (this session)', `worker_submit session="${session}"`, 'Mode: general'];
  lines.push(...warnings);
  if (presetName !== null) lines.push('Last applied preset: ' + presetName);
  // The bridge cannot see its host. A T3 thread picks its main (Claude, Codex or
  // Gemini) in T3 itself, and panel-default is the Antigravity app/IDE alias.
  const t3Thread = /^t3-/i.test(session);
  let main = null;
  if (typeof settings.main?.model === 'string' && !t3Thread) {
    const family = lookupModelKey(registry.claude, 'claude', settings.main.model) === undefined ? 'gpt' : 'claude';
    main = modelSettings(settings.main, family, registry);
    lines.push('Main: ' + modelLabel(main, registry[family]));
  }
  if (t3Thread) lines.push('Main: the model chosen for this thread in T3 Code');
  const host = t3Thread ? 'Host' : alias ? 'Antigravity' : 'Codex';
  lines.push(host + ' subagents: architect, researcher, reviewer, critic');
  const unsigned = value => Number.isInteger(value) && value >= 0;
  if (claudeSlots.length) {
    lines.push('Claude workers (read-only; require bridge claude_workers = true): ' + slotLabels(claudeSlots, registry.claude));
  } else if (!Object.hasOwn(settings, 'claude_slots') && unsigned(settings.claude)) {
    lines.push(`Legacy Claude count: ${settings.claude} (no explicit bridge slots)`);
  } else if (!Object.hasOwn(settings, 'claude_slots') && unsigned(settings.c)) {
    lines.push(`Legacy Claude pool level: ${settings.c} (no explicit bridge slots)`);
  }
  if (gpt.mode === 'slots') lines.push('GPT slots: ' + (slotLabels(gptSlots, registry.gpt) || 'none'));
  else if (gpt.mode !== 'hold' && (!gpt.slots_warning || sessionCache)) {
    const level = unsigned(settings.gpt) ? Math.min(settings.gpt, 3) : 0;
    const poolMode = unsigned(settings.mode) ? Math.max(1, Math.min(settings.mode, 3)) : 1;
    lines.push(`Legacy GPT pools: level ${level}, mode ${poolMode}. See pipeline_info for pool limits.`);
  }
  lines.push('For configured slots, route by role: exact trait, then same family, then auto. Ask the user to add a slot when none fits. Use a different reviewer; no self-review.');
  return displayHomePaths({ session, source, mode: 'general', workflow: 'revision', main, claude_slots: claudeSlots, gpt_slots: gptSlots,
    active_preset: presetName, registry_warnings: registryWarnings, warnings, text: lines.join('\n') });
}
