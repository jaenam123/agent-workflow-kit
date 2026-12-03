import { atom, read, update } from 'claude-code'
import type { Register } from 'claude-code'
import { builtin, modelKey, parseCatalog } from './models'
import type { Provider } from './models'

import type { ClaudeModel, ClaudeSlot, Effort, GptSlot, Settings, Trait } from '../types'

const PLUGIN = 'worker-panel'
const PANE = 'worker-panel'
const EFFORTS: Effort[] = ['low', 'medium', 'high', 'xhigh', 'max']
let catalog = builtin
let catalogLoaded = false
let catalogWarning = ''
const keys = (provider: Provider) => Object.keys(catalog[provider])
function preferred(provider: Provider, name: string): string {
  const key = Object.hasOwn(catalog[provider], name) ? name : keys(provider)[0]
  if (key === undefined) throw Error('No models configured for ' + provider)
  return key
}
function requireKey(provider: Provider, value: string): string {
  const key = modelKey(catalog, provider, value)
  if (key === undefined) throw Error('Unknown ' + provider + ' model ' + value + '. Valid keys: ' + keys(provider).join(', '))
  return key
}
const TRAITS: Trait[] = ['auto', 'debate-attack', 'debate-defense', 'impl-main', 'impl-sub', 'review-main', 'review-sub', 'research-main', 'research-sub']
const TRAIT_LABELS: Record<Trait, string> = {
  auto: '자동',
  'debate-attack': '토의 메인 공격', 'debate-defense': '토의 메인 방어', 'impl-main': '구현 메인', 'impl-sub': '구현 서브',
  'review-main': '검토 메인', 'review-sub': '검토 서브', 'research-main': '조사 메인', 'research-sub': '조사 서브',
}
// What a worker in that trait is told; agents talk to each other in English.
const TRAIT_BRIEFS: Record<Trait, string> = {
  auto: 'No fixed role: do the task the orchestrator assigned, in the role its prompt names, and apply that role\'s working rules.',
  'debate-attack': 'Debate, main attacker. Attack hard and concretely: the logic, the validity and truthfulness of sources and data, whether the work actually accomplishes the task, and whether it drifts from the topic. Attacking other workers\' reasoning and task performance is allowed. Back every objection with evidence or a concrete counterexample; no politeness padding.',
  'debate-defense': 'Debate, main defender. Answer each objection point by point with evidence: rebut what is wrong, concede what is right and propose a fix. Never defend by assertion.',
  'impl-main': 'Implementation lead: own the main implementation; state what you changed and how you verified it, so reviewers can attack it.',
  'impl-sub': 'Implementation support: take the bounded pieces, fixes, tests and follow-ups assigned to you on top of the lead implementation, and flag anything in the lead work that looks wrong.',
  'review-main': 'Lead reviewer, aggressive by default: attack correctness, evidence, the validity and truthfulness of sources, whether the task is actually accomplished, and topic drift. Rank findings by severity with concrete evidence.',
  'review-sub': 'Second reviewer, aggressive and independent: review without relying on the lead review and focus on what a lead may miss (topic drift, unsupported claims, missed acceptance criteria). Your findings are compared with the lead\'s afterwards.',
  'research-main': 'Lead researcher: investigate the main question with cited sources; mark confidence and what is still unverified.',
  'research-sub': 'Supporting researcher: independently verify the lead\'s sources and facts (validity, truthfulness), add missing sources, and flag any claim you could not confirm.',
}
// Which slot traits each Claude role prefers, best first.
const ROLE_TRAITS: Record<string, Trait[]> = {
  critic: ['debate-attack', 'review-sub', 'review-main'],
  architect: ['debate-defense', 'impl-main', 'impl-sub'],
  reviewer: ['review-main', 'review-sub'],
  researcher: ['research-main', 'research-sub'],
}
const isObj = (v: any) => v && typeof v === 'object' && !Array.isArray(v)
type Slots = Pick<Settings, 'claude' | 'gpt'>
function validSlots(x: any): Slots | null {
  if (!isObj(x) || !Array.isArray(x.claude) || !Array.isArray(x.gpt)) return null
  if (x.claude.length > MAX_CLAUDE || x.gpt.length > MAX_GPT) return null
  const claude = x.claude.map((c: any) => {
    const model = isObj(c) ? modelKey(catalog, 'claude', c.model) : undefined
    return model && EFFORTS.includes(c.effort) && TRAITS.includes(c.trait) ? { model, effort: c.effort, trait: c.trait } : null
  })
  const gpt = x.gpt.map((g: any) => {
    const model = isObj(g) ? modelKey(catalog, 'gpt', g.model) : undefined
    return model && EFFORTS.includes(g.effort) && typeof g.fast === 'boolean' && TRAITS.includes(g.trait) ? { model, effort: g.effort, fast: g.fast, trait: g.trait } : null
  })
  if (claude.includes(null) || gpt.includes(null)) return null
  return { claude, gpt }
}

const exactKeys = (x: any, keys: string[]) =>
  isObj(x) && Object.keys(x).length === keys.length && keys.every(k => Object.prototype.hasOwnProperty.call(x, k))

let loadingCatalog: Promise<void> | undefined
function ensureCatalog($: any, refresh = false) {
  if (refresh || !catalogLoaded) loadingCatalog ??= loadCatalog($).finally(() => { loadingCatalog = undefined })
  return loadingCatalog
}

const shortReason = (error: any) => String(error?.message ?? error ?? '').replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u2028-\u202e\u2060-\u2064\ufeff\s]+/g, ' ').trim().slice(0, 120)

const MAX_CLAUDE = 6
const MAX_GPT = 8
// Roles the panel's Claude slots run; the definitions are read from the Claude config folder's agents/ (installed by `wf install`).
const ROLES = ['architect', 'researcher', 'reviewer', 'critic']
const ACTIVE = new Set(['pending', 'running', 'waiting'])
// Coordinators that spawn the slotted workers themselves run outside the slots (none ship with the kit; add names here).
const UNSLOTTED = new Set<string>()

// Same as the old C0_GPT0_1 default.
const initialSettings = (): Settings => ({
  mode: 'general', workflow: 'revision',
  main: { model: preferred('claude', 'opus'), effort: 'high', fast: false },
  claude: [{ model: preferred('claude', 'sonnet'), effort: 'medium', trait: 'research-main' }, { model: preferred('claude', 'opus'), effort: 'high', trait: 'review-main' }],
  gpt: [
    { model: preferred('gpt', 'high'), effort: 'high', fast: false, trait: 'review-main' },
    { model: preferred('gpt', 'high'), effort: 'high', fast: false, trait: 'impl-sub' },
    { model: preferred('gpt', 'high'), effort: 'xhigh', fast: false, trait: 'impl-main' },
  ],
})
const DEFAULTS = initialSettings()

// ---- Presets ------------------------------------------------------------------------------------------------
// A preset is $WF_HOME/presets/<name>.toml (model aliases resolved through models.toml next to it). The choice is
// written to $WF_HOME/panel/preset.json in the shape `wf preset use` writes, and read back as the new-session default.
const PRESET_NAMES = ['full', 'standard', 'lite', 'solo-claude', 'solo-gpt']
const PRESET_NAME = /^[a-z0-9][a-z0-9-]{0,39}$/
const PRESET_KEYS = ['main_provider', 'main_model', 'main_effort', 'claude_slots', 'gpt_slots', 'debate_max_rounds', 'reviewers',
  'critic_policy', 'study_cross_solve_rate', 'auto_compact_window']
type ResolvedPreset = {
  name: string; main_provider: string; main_model: string; main_effort: Effort
  claude_slots: string[]; gpt_slots: string[]
  debate_max_rounds: number; reviewers: number; critic_policy: string; study_cross_solve_rate: number
  auto_compact_window?: number
}

// Recommended general-purpose slot layout.
const layout = (): Slots => ({
  claude: [
    { model: preferred('claude', 'opus'), effort: 'high', trait: 'review-main' },
    { model: preferred('claude', 'sonnet'), effort: 'medium', trait: 'research-main' },
    { model: preferred('claude', 'opus'), effort: 'high', trait: 'debate-attack' },
    { model: preferred('claude', 'sonnet'), effort: 'high', trait: 'debate-defense' },
  ],
  gpt: [
    { model: preferred('gpt', 'mid'), effort: 'high', fast: false, trait: 'impl-main' },
    { model: preferred('gpt', 'mid'), effort: 'high', fast: false, trait: 'impl-sub' },
    { model: preferred('gpt', 'mid'), effort: 'high', fast: false, trait: 'review-sub' },
  ],
})

// The flat subset of TOML the presets use: [tables], key = "string" | number | boolean | ["string", ...], # comments.
function parseToml(text: string): Record<string, any> {
  const root: Record<string, any> = Object.create(null)
  let table = root
  for (const raw of text.replace(/^﻿/, '').split(/\r?\n/)) {
    const line = raw.trim()
    if (!line || line.startsWith('#')) continue
    const head = /^\[([A-Za-z0-9_-]+)\]\s*(?:#.*)?$/.exec(line)
    if (head) { table = root[head[1]!] = Object.create(null); continue }
    const kv = /^([A-Za-z0-9_-]+)\s*=\s*(.*)$/.exec(line)
    if (!kv) continue
    const value = tomlValue(kv[2]!)
    if (value !== undefined) table[kv[1]!] = value
  }
  return root
}
function tomlValue(raw: string): unknown {
  const text = raw.replace(/\s+#[^"\]]*$/, '').trim()
  if (text === 'true' || text === 'false') return text === 'true'
  if (/^-?\d+(\.\d+)?$/.test(text)) return Number(text)
  try {
    const v = JSON.parse(text)
    return typeof v === 'string' || (Array.isArray(v) && v.every(x => typeof x === 'string')) ? v : undefined
  } catch { return undefined }
}

async function loadCatalog($: any) {
  const dir = `${await wfHome($)}/presets`
  catalog = builtin
  catalogWarning = ''
  const warning = '경고: models.toml을 읽을 수 없거나 형식이 잘못되어 기본 모델 목록을 사용합니다.'
  try {
    const text = await $.fs.read(`${dir}/models.toml`)
    try { catalog = parseCatalog(text) } catch { catalogWarning = warning }
  } catch {
    // Some hosts expose a generic read error even for an absent file.
    try {
      if ((await $.fs.list(dir)).some((entry: any) => entry.name === 'models.toml')) catalogWarning = warning
    } catch { /* no installed registry is visible */ }
  }
  catalogLoaded = true
}

// Directory listings describe the entry itself, including dangling links.
async function readModelOverride($: any, home: string, name: string) {
  let path = home
  for (const [part, kind] of [['state', 'dir'], ['panel', 'dir'], ['preset-overrides.json', 'file']] as const) {
    const info = (await $.fs.list(path)).find((entry: any) => entry.name === part)
    if (!info) return
    if (info.isLink || info.kind !== kind) throw Error('unexpected override path type')
    path += '/' + part
  }
  const store = JSON.parse(await $.fs.read(path))
  if (!isObj(store)) throw Error('invalid override store')
  if (!Object.hasOwn(store, name)) return
  const entry = store[name]
  // Overrides contain current registry keys. Legacy spellings are for installed TOML only.
  await loadCatalog($)
  const known = (provider: Provider, alias: unknown) => typeof alias === 'string' && Object.hasOwn(catalog[provider], alias)
  const slots = (provider: Provider, list: unknown) => Array.isArray(list) && list.length <= 6 && list.every(a => known(provider, a))
  if (!exactKeys(entry, ['main_provider', 'main_model', 'main_effort', 'claude_slots', 'gpt_slots'])
    || (entry.main_provider !== 'claude' && entry.main_provider !== 'gpt') || !known(entry.main_provider, entry.main_model)
    || !EFFORTS.includes(entry.main_effort) || !slots('claude', entry.claude_slots) || !slots('gpt', entry.gpt_slots)
    || !entry.claude_slots.length && !entry.gpt_slots.length) throw Error('invalid model override')
  return entry
}

async function readPreset($: any, name: string): Promise<{ preset: ResolvedPreset; warning: string } | string> {
  if (!PRESET_NAME.test(name) || name === 'models') return `쓸 수 없는 프리셋 이름: ${name}`
  const home = await wfHome($)
  let t: Record<string, any>
  try { t = parseToml(await $.fs.read(`${home}/presets/${name}.toml`)) } catch { return `프리셋 파일을 읽을 수 없습니다: presets/${name}.toml` }
  const strs = (v: unknown) => (Array.isArray(v) && v.every(x => typeof x === 'string') ? v as string[] : null)
  const claude = strs(t.claude_slots), gpt = strs(t.gpt_slots)
  if (Object.keys(t).some(k => !PRESET_KEYS.includes(k)) || (t.main_provider !== 'claude' && t.main_provider !== 'gpt')
    || typeof t.main_model !== 'string' || !EFFORTS.includes(t.main_effort) || !claude || !gpt
    || !Number.isInteger(t.debate_max_rounds) || !Number.isInteger(t.reviewers) || typeof t.critic_policy !== 'string'
    || typeof t.study_cross_solve_rate !== 'number' || (t.auto_compact_window !== undefined && !Number.isInteger(t.auto_compact_window))) {
    return `프리셋 ${name}의 내용이 올바르지 않습니다.`
  }
  let warning = ''
  try { Object.assign(t, await readModelOverride($, home, name)) } catch {
    warning = `경고: ${name}의 모델 재설정을 적용할 수 없어 설치된 프리셋 값을 사용했습니다.`
  }
  const id = (provider: Provider, alias: string) => {
    const key = modelKey(catalog, provider, alias)
    return key === undefined ? undefined : catalog[provider][key]
  }
  const main = id(t.main_provider, t.main_model)
  const claudeIds = (t.claude_slots as string[]).map(a => id('claude', a)), gptIds = (t.gpt_slots as string[]).map(a => id('gpt', a))
  if (!main || claudeIds.includes(undefined) || gptIds.includes(undefined)) return `프리셋 ${name}에 models.toml에 없는 모델 별칭이 있습니다. ${validModelChoices()}`
  const preset = { name, main_provider: t.main_provider, main_model: main, main_effort: t.main_effort, claude_slots: claudeIds as string[], gpt_slots: gptIds as string[],
    debate_max_rounds: t.debate_max_rounds, reviewers: t.reviewers, critic_policy: t.critic_policy, study_cross_solve_rate: t.study_cross_solve_rate,
    ...(t.auto_compact_window === undefined ? {} : { auto_compact_window: t.auto_compact_window }) }
  return { preset, warning }
}

// Same bytes as `wf preset use`: keys sorted, two-space JSON, trailing newline.
async function writePresetFile($: any, p: ResolvedPreset) {
  const sorted = Object.fromEntries(Object.entries(p).sort(([a], [b]) => (a < b ? -1 : 1)))
  const dest = `${await wfHome($)}/panel/preset.json`
  const temp = `${dest}.${await $.clock.now()}-${Math.random().toString(36).slice(2)}.tmp`
  const staged = await $.fs.write(temp, `${JSON.stringify(sorted, null, 2)}\n`, { ifVersion: 0 })
  if (!staged.isSet) throw new Error('프리셋 임시 파일을 만들지 못했습니다.')
  try {
    await $.fs.rename(temp, dest)
  } catch (error) {
    await $.fs.remove(temp, { ifVersion: staged.version }).catch(() => {})
    throw error
  }
}
async function readPresetFile($: any): Promise<ResolvedPreset | null> {
  try {
    const p = JSON.parse((await $.fs.read(`${await wfHome($)}/panel/preset.json`)).replace(/^﻿/, ''))
    const strs = (v: unknown) => Array.isArray(v) && v.every(x => typeof x === 'string')
    return isObj(p) && typeof p.name === 'string' && typeof p.main_model === 'string' && EFFORTS.includes(p.main_effort) && strs(p.claude_slots) && strs(p.gpt_slots) ? p : null
  } catch { return null }
}

function keyFromId(provider: Provider, id: string): string {
  const match = keys(provider).find(k => catalog[provider][k] === id)
  return match ?? requireKey(provider, id)
}
// Slot counts and models come from the preset; each slot keeps the effort, Fast and trait it already had (new slots: high, off, auto).
function withPreset(s: Settings, p: ResolvedPreset): Settings {
  const claude: ClaudeSlot[] = p.claude_slots.slice(0, MAX_CLAUDE).map((id, i) => ({ model: keyFromId('claude', id), effort: s.claude[i]?.effort ?? 'high', trait: s.claude[i]?.trait ?? 'auto' }))
  const gpt: GptSlot[] = p.gpt_slots.slice(0, MAX_GPT).map((id, i) => ({ model: keyFromId('gpt', id), effort: s.gpt[i]?.effort ?? 'high', fast: s.gpt[i]?.fast ?? false, trait: s.gpt[i]?.trait ?? 'auto' }))
  const main = p.main_provider === 'claude' ? { ...s.main, model: keyFromId('claude', p.main_model), effort: p.main_effort } : s.main
  return { ...s, main, claude, gpt }
}

// Preset names offered on the panel: the files in presets/, else the five the kit ships; re-read at most every 30 s.
let presetList: string[] = PRESET_NAMES
let presetListAt = -Infinity
async function presetOptions($: any): Promise<string[]> {
  const now = await $.clock.now()
  if (now - presetListAt < 30_000) return presetList
  presetListAt = now
  try {
    const found = (await $.fs.list(`${await wfHome($)}/presets`)).filter((x: any) => x.kind === 'file' && /\.toml$/i.test(x.name))
      .map((x: any) => x.name.replace(/\.toml$/i, '')).filter((n: string) => PRESET_NAME.test(n) && n !== 'models')
    const known = PRESET_NAMES.filter(n => found.includes(n))
    presetList = found.length ? [...known, ...found.filter((n: string) => !known.includes(n)).sort()] : PRESET_NAMES
  } catch { presetList = PRESET_NAMES }
  return presetList
}

// Picks a preset for this session and for new ones: writes preset.json, applies the slots and (Claude main) the main model.
async function usePreset($: any, name: string): Promise<string> {
  const result = await readPreset($, name)
  if (typeof result === 'string') return result
  const { preset: p, warning } = result
  try { await writePresetFile($, p) } catch (error: any) { return `프리셋을 저장하지 못했습니다: ${shortReason(error)}` }
  await update($, presetName, () => p.name)
  await change($, x => withPreset(x, p), 'gpt')
  if (p.main_provider === 'claude') await applyMain($, await read($, settings))
  const now = await read($, settings)
  return `${warning ? warning + '\n' : ''}${p.name} 프리셋을 적용했습니다 (Claude 워커 ${now.claude.length}자리, GPT 워커 ${now.gpt.length}자리). 새 세션의 기본값이기도 합니다 ("기본값으로 저장"한 설정이 있으면 그쪽이 우선합니다).`
}

function workersOnly({ main, claude, gpt }: Settings): Settings {
  return { mode: 'general', workflow: 'revision', main, claude, gpt }
}

function validModelChoices() {
  return `Valid Claude keys: ${keys('claude').join(', ')}. Valid GPT keys: ${keys('gpt').join(', ')}.`
}

function normalizedSettings(s: Settings): Settings {
  const slots = validSlots(withTraits(s))
  if (!slots) throw Error('Invalid worker slots. ' + validModelChoices())
  return { ...workersOnly(s), main: { ...s.main, model: requireKey('claude', s.main.model) }, ...slots }
}

function withTraits(s: Settings): Settings {
  const fill = <T extends { trait?: Trait }>(list: T[], fallback: Trait) =>
    list.map(x => ({ ...x, trait: x.trait && TRAITS.includes(x.trait) ? x.trait : fallback }))
  return { ...s, claude: fill(s.claude, 'auto'), gpt: fill(s.gpt, 'auto') }
}

const settings = atom({ plugin: 'worker-panel', key: 'settings' } as const, DEFAULTS, { shape: 'settings-2' })
const agentSlots = atom({ plugin: 'worker-panel', key: 'agentSlots' } as const, {})
const notice = atom({ plugin: 'worker-panel', key: 'notice' } as const, '')
const lastSent = atom({ plugin: 'worker-panel', key: 'lastSent' } as const, '')
const bandHidden = atom({ plugin: 'worker-panel', key: 'bandHidden' } as const, false)
const appliedNonce = atom({ plugin: 'worker-panel', key: 'appliedNonce' } as const, '')
const applyError = atom({ plugin: 'worker-panel', key: 'applyError' } as const, '')
const appliedMain = atom({ plugin: 'worker-panel', key: 'appliedMain' } as const, '')
const topic = atom({ plugin: 'worker-panel', key: 'topic' } as const, '')
// The preset chosen on the panel or in /workers (name in $WF_HOME/panel/preset.json; '' = none).
const presetName = atom({ plugin: 'worker-panel', key: 'presetName' } as const, '')
// A state mirror that failed to write is retried on the next poll round.
let mirrorPending = false
// Bumped on every session.start so a reloaded module's old poll loop stops.
let pollGeneration = 0

type Role = { name: string; description: string; prompt: string; tools?: string[]; model: ClaudeModel }
let roles: Role[] = []
let registered = false
// Variants of the current slots are offered; dispatch of any other is allowed
// only while our own agent.spawn hook is handing a role spawn to it.
const dispatching = new Set<string>()
// Slots chosen by spawns that have not been recorded yet.
const reserved = new Set<number>()

const cycle = <T,>(list: readonly T[], value: T) => list[(list.indexOf(value) + 1) % list.length] ?? value
// A stale editor must still abort the update if its target has disappeared.
function entryAt<T>(list: readonly T[], index: number): T {
  const entry = list[index]
  if (entry === undefined) throw new TypeError(`Missing panel entry at index ${index}`)
  return entry
}
const variant = (role: string, model: ClaudeModel, effort: Effort) => `${role}--${model}-${effort}`

function parseAgent(name: string, text: string): Role | null {
  const m = /^---\r?\n([\s\S]*?)\r?\n---\r?\n?([\s\S]*)$/.exec(text)
  const header = m?.[1], body = m?.[2]
  if (header === undefined || body === undefined) return null
  const field = (key: string) => new RegExp(`^${key}:\\s*(.*)$`, 'm').exec(header)?.[1]?.trim()
  const model = field('model')
  const tools = field('tools')?.split(/,\s*(?![^(]*\))/).map(t => t.trim()).filter(Boolean)
  return {
    name, description: field('description') ?? name, prompt: body.trim(), tools,
    model: preferred('claude', model ?? 'sonnet'),
  }
}

// Every state and data path comes from WF_HOME (default ~/.wf); nothing in this mod names a machine path.
async function userHome($: any): Promise<string> {
  const dir = (await $.env.get('USERPROFILE')) ?? (await $.env.get('HOME'))
  if (!dir) throw new Error('no home folder (USERPROFILE or HOME)')
  return String(dir).replace(/\\/g, '/')
}
async function wfHome($: any): Promise<string> {
  const set = await $.env.get('WF_HOME')
  return (set ? String(set) : `${await userHome($)}/.wf`).replace(/\\/g, '/').replace(/\/+$/, '')
}
// Claude Code's own config folder: where `wf install` puts the subagent definitions.
async function claudeDir($: any): Promise<string> {
  const set = await $.env.get('CLAUDE_CONFIG_DIR')
  return (set ? String(set) : `${await userHome($)}/.claude`).replace(/\\/g, '/').replace(/\/+$/, '')
}

async function loadRoles($: any) {
  const dir = `${await claudeDir($)}/agents`
  const found: Role[] = []
  for (const name of ROLES) {
    try {
      const role = parseAgent(name, await $.fs.read(`${dir}/${name}.md`))
      if (role) found.push(role)
    } catch { /* A missing role is simply not mapped to slots. */ }
  }
  roles = found
}

// Every role x model x effort, so a panel change applies without waiting a turn.
async function registerVariants($: any) {
  if (registered) return
  if (roles.length === 0) await loadRoles($)
  for (const role of roles) {
    for (const model of keys('claude')) {
      for (const effort of EFFORTS) {
        await $.agent.register({
          name: variant(role.name, model, effort),
          description: `${role.description} [worker-panel slot: ${model} ${effort}]`,
          prompt: role.prompt, model: catalog.claude[model], effort,
          ...(role.tools ? { tools: role.tools } : {}),
        })
      }
    }
  }
  registered = true
}

async function bridgeFile($: any) {
  return `${await wfHome($)}/state/bridge/sessions/${await $.session.id()}.json`
}

async function readBridge($: any): Promise<Record<string, any>> {
  let text: string
  try { text = await $.fs.read(await bridgeFile($)) } catch { return {} }
  const doc = JSON.parse(text.replace(/^\uFEFF/, ''))
  if (!isObj(doc)) throw Error('Invalid session slot file')
  return doc
}
function restoredSlots(saved: Record<string, any>, s: Settings): Slots {
  const value = withTraits({ ...s, claude: saved.claude_slots ?? s.claude, gpt: saved.gpt_slots ?? s.gpt })
  const slots = validSlots(value)
  if (!slots) throw Error('Invalid session slots. ' + validModelChoices())
  return slots
}
async function writeBridge($: any, s: Settings) {
  const saved = await readBridge($)
  for (const key of Object.keys(saved)) {
    if (['research', 'study', 'air', 'profile_request'].includes(key) || key.endsWith('_options')) delete saved[key]
  }
  const next = { ...saved, mode: typeof saved.mode === 'number' ? saved.mode : 'general', workflow: 'revision',
    claude_slots: s.claude, gpt_slots: s.gpt, panel: true, set_at: new Date(await $.clock.now()).toISOString() }
  await $.fs.write(await bridgeFile($), `${JSON.stringify(next, null, 2)}\n`)
}

async function trySet($: any, keys: string[], value: unknown) {
  for (const key of keys) {
    try {
      const r = await $.config.set({ key, value })
      if (!r?.deny) return `${key}=${String(value)}`
    } catch { /* try the next spelling */ }
  }
  return null
}

async function applyMain($: any, s: Settings) {
  let message = ''
  try {
    const done = [
      await trySet($, ['model'], catalog.claude[s.main.model]),
      await trySet($, ['effort', 'effortLevel'], s.main.effort),
      await trySet($, ['fastMode', 'fast'], s.main.fast),
    ]
    const failed = ['모델', '추론', 'Fast'].filter((_, i) => !done[i])
    message = failed.length ? `메인 ${failed.join('·')}은 이 패널에서 바꿀 수 없습니다. 앱의 모델 선택기를 쓰세요.` : ''
  } catch (error: any) {
    message = `메인 설정 적용 실패: ${error?.message ?? error}`
  }
  // What the app actually runs, kept apart from the requested settings: a failed apply must not
  // look applied to the next request that asks for the same main.
  await update($, appliedMain, () => (message ? '' : JSON.stringify(s.main)))
  await update($, notice, () => message || '메인 설정을 적용했습니다.')
  return message
}

// Remote settings page (worker-panel-web): this session mirrors its settings to state/<sid>.json and
// applies requests the page writes to inbox/<sid>.json. The folder sits outside the mod so writes never reload it.
async function remoteDir($: any) {
  return `${await wfHome($)}/state/panel/remote`
}

// Mirrors run one at a time so two writers never interleave on the state file.
let mirrorChain: Promise<void> = Promise.resolve()
function mirror($: any) {
  mirrorChain = mirrorChain.then(() => writeMirror($))
  return mirrorChain
}

// Off until session.start or an attach decides, so an attach that lands mid-start is not skipped.
let remoteEnabled = false

async function startRemote($: any) {
  // A resumed session names itself from its first real request.
  try {
    if (!(await read($, topic))) {
      const rows = await $.session.messages()
      const first = (Array.isArray(rows) ? rows : (rows as any)?.messages ?? []).filter((m: any) => m.role === 'user').map((m: any) => topicFrom(m.text)).find(Boolean)
      if (first) await update($, topic, () => first)
    }
  } catch { /* named on the first prompt instead */ }
  await mirror($)
  void pollRemote($, pollGeneration)
}

// A readable name for the page: the first real request of the session, without system tags.
function topicFrom(text: unknown) {
  const plain = String(text ?? '')
    .replace(/<([A-Za-z][\w-]*)[^>]*>[\s\S]*?<\/\1>/g, ' ')
    .replace(/<[^>]+>/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
  if (!plain || /^(This session is being continued|\[harness-|Caveat:)/.test(plain)) return ''
  return plain.length > 40 ? `${plain.slice(0, 40)}…` : plain
}


// The project folder's name, '' for the app's per-session scratch folders (they carry no meaning for the reader).
async function projectName($: any) {
  const folder = String(await $.session.cwd()).replace(/\\/g, '/').split('/').filter(Boolean).pop() ?? ''
  return /^(scratch|spare)-/.test(folder) ? '' : folder
}

async function sessionLabel($: any, sid: string, place: string) {
  const name = await read($, topic)
  return [place, name].filter(Boolean).join(' · ') || `세션 ${sid.slice(0, 8)}`
}

async function writeMirror($: any) {
  if (!remoteEnabled) return
  try {
    const sid = await $.session.id()
    const s = await read($, settings)
    const project = await projectName($)
    // `project` lets the page group sessions; `label` keeps the folder for pages that predate it.
    const state = { session_id: sid, project, label: await sessionLabel($, sid, project), updated_at: new Date(await $.clock.now()).toISOString(),
      applied_nonce: (await read($, appliedNonce)) || null, apply_error: (await read($, applyError)) || null,
      settings: workersOnly(s) }
    const text = JSON.stringify(state)
    await $.fs.write(`${await remoteDir($)}/state/${sid}.json`, `${text}\n`)
    mirrorPending = false
  } catch { mirrorPending = true /* retried by the poll loop */ }
}

// Accepts only what the panel itself can produce; anything else is ignored.
function validSettings(x: any): Settings | null {
  if (!isObj(x) || !isObj(x.main)) return null
  if (!['general', 'arch', 'research', 'study', 'ai-review', 'aireview'].includes(x.mode)
    || !['revision', 'crit', 'code', 'research', 'panel', 'policy'].includes(x.workflow)) return null
  const main = x.main
  const mainKey = modelKey(catalog, 'claude', main.model)
  if (mainKey === undefined || !EFFORTS.includes(main.effort) || typeof main.fast !== 'boolean') return null
  const slots = validSlots(x)
  if (!slots) return null
  return { mode: 'general', workflow: 'revision', main: { model: mainKey, effort: main.effort, fast: main.fast }, ...slots }
}

async function pollRemote($: any, generation: number) {
  while (generation === pollGeneration) {
    // A sleep that rejects means the session or module is going away: stop polling.
    try { await $.clock.sleep(3000) } catch { return }
    if (generation !== pollGeneration) return
    if (mirrorPending) await mirror($)
    try {
      const sid = await $.session.id()
      const req = JSON.parse((await $.fs.read(`${await remoteDir($)}/inbox/${sid}.json`)).replace(/^\uFEFF/, ''))
      if (typeof req?.nonce !== 'string' || req.nonce === (await read($, appliedNonce))) continue
      // A refused request is marked done and its reason shown on the page; nothing else is applied.
      const refuse = async (shown: string, error = shown) => {
        await update($, notice, () => shown)
        await update($, applyError, () => error)
        await update($, appliedNonce, () => req.nonce)
        await mirror($)
      }
      if (req.settings === undefined && Object.hasOwn(req, 'profile_request')) continue
      const next = validSettings(req.settings)
      if (!next) {
        const raw = req.settings
        const unknown = (p: Provider, slot: any) => typeof slot?.model === 'string' && modelKey(catalog, p, slot.model) === undefined
        const badModel = unknown('claude', raw?.main) || (['claude', 'gpt'] as const).some(p =>
          Array.isArray(raw?.[p]) && raw[p].some((slot: any) => unknown(p, slot)))
        const why = badModel ? validModelChoices() : undefined
        await refuse(why ?? '원격 설정 요청이 올바르지 않아 무시했습니다.', why ?? '요청한 설정 값이 올바르지 않아 적용하지 않았습니다.')
        continue
      }
      const written = await update($, settings, () => next)
      // The page shows "적용됨" only once the bridge file is saved; a failure is reported back instead.
      let failed = ''
      try { await writeBridge($, written) } catch (error: any) { failed = `브리지 저장 실패: ${error?.message ?? error}` }
      // A main model/effort the app refuses is reported too, so the page never shows a false "적용됨".
      // Compared with what was last applied successfully, not with the requested settings.
      if ((await read($, appliedMain)) !== JSON.stringify(next.main)) {
        const mainFailed = await applyMain($, next)
        if (mainFailed) failed = failed ? `${failed} / ${mainFailed}` : mainFailed
      }
      await update($, applyError, () => failed)
      await update($, appliedNonce, () => req.nonce)
      await update($, notice, () => failed || '원격 설정 페이지에서 바꾼 설정을 적용했습니다.')
      await mirror($)
    } catch { /* no request yet, or a half-written file: try again next round */ }
  }
}

type Part = 'main' | 'claude' | 'gpt'
async function change($: any, fn: (s: Settings) => Settings | null, part: Part) {
  let refused = false
  const next = await update($, settings, s => {
    const changed = fn(JSON.parse(JSON.stringify(workersOnly(s))))
    refused = changed === null
    return changed ?? s
  })
  if (refused) return
  const s = next ?? (await read($, settings))
  void mirror($)
  if (part === 'gpt' || part === 'claude') {
    try { await writeBridge($, s); await update($, notice, () => '워커 설정을 브리지에 저장했습니다.') }
    catch (error: any) { await update($, notice, () => `브리지 저장 실패: ${error?.message ?? error}`) }
  }
  if (part === 'main') await applyMain($, s)
}

function describe(s: Settings, sid: string) {
  const claude = s.claude.map((c, i) => `#${i + 1} ${c.model} (${catalog.claude[c.model]})/${c.effort} [${c.trait}]`).join(', ') || 'none'
  const gpt = s.gpt.map((g, i) => `#${i + 1} ${g.model} (${catalog.gpt[g.model]})/${g.effort}${g.fast ? '+fast' : ''} [${g.trait}]`).join(', ') || 'none'
  return [
    '# Worker panel (this session)',
    ...(catalogWarning ? [catalogWarning] : []),
    'Mode: general',
    'The user sets workers in the worker panel beside the chat (/workers).',
    'Each worker slot has a trait the user chose: auto (no fixed role: you decide what that slot does for each task), debate-attack, debate-defense (debate main attacker / defender), impl-main, impl-sub (implementation lead / support), review-main, review-sub (lead / second reviewer), research-main, research-sub (lead / supporting researcher). Route work by trait, not by fixed role tables: debates go to the attack and defense slots, implementation to impl, review to review (never the implementer of the same change), research to research. Auto slots take whatever job you assign, and also catch roles whose own trait has no slot.',
    `Claude subagent slots (${s.claude.length}): ${claude}. Every subagent spawn (except forks, workflow agents and teammates) takes a free slot: ${ROLES.join(', ')} prefer the matching trait (critic: debate-attack, architect: debate-defense/impl, reviewer: review, researcher: research), then auto slots, and run with the slot's model, effort and trait brief; other agent types (general-purpose, Explore, Plan, ...) prefer auto slots and get the slot's model and trait brief (their effort stays their own). When every slot is busy the spawn is refused: wait for a running subagent to finish, do not retry in a loop.`,
    `GPT (Codex) worker slots (${s.gpt.length}): ${gpt}. Call worker_submit with session "${sid}" and role set to the trait of the slot you want, or role "auto" to use an auto slot for a job you choose; a role whose trait has no slot falls to an auto slot (model optional: ${keys('gpt').join(', ')}; effort optional). A role or model with no slot is an error, never a silent fallback: tell the user to add a slot in the panel. Extra jobs wait for this session's slots.`,
  ].join('\n')
}

// Word tables are plain objects: 'constructor' or 'toString' must not match.
const own = <T,>(table: Record<string, T>, key: string): T | undefined =>
  Object.prototype.hasOwnProperty.call(table, key) ? table[key] : undefined
const TRAIT_WORDS: Record<string, Trait> = {
  자동: 'auto', 공격: 'debate-attack', 방어: 'debate-defense', 구현메인: 'impl-main', 구현서브: 'impl-sub',
  검토메인: 'review-main', 검토서브: 'review-sub', 조사메인: 'research-main', 조사서브: 'research-sub',
}
const help = () => [
  '/workers 사용법 (패널이 안 보이는 기기에서도 됩니다)',
  '  /workers                      현재 설정 보기',
  '  /workers 배치                  권장 자리 배치 적용',
  '  /workers 프리셋 <이름>          프리셋(full standard lite solo-claude solo-gpt)의 자리 수·모델을 적용하고 새 세션 기본값으로 기록',
  '  /workers main <모델> <추론> [fast|nofast]',
  '  /workers claude <개수>          Claude 워커 자리 수 (0~6)',
  '  /workers claude <번호> <모델> <추론> <특성>',
  '  /workers gpt <개수>             GPT 워커 자리 수 (0~8)',
  '  /workers gpt <번호> <모델> <추론> <특성> [fast|nofast]',
  '  /workers 저장                  지금 워커 설정을 새 세션 기본값으로 저장',
  `  모델: ${keys('claude').join(' ')} / ${keys('gpt').join(' ')}   추론: ${EFFORTS.join(' ')}`,
  '  특성: 자동 공격 방어 구현메인 구현서브 검토메인 검토서브 조사메인 조사서브 (영문 키도 가능)',
  '  단어 순서는 자유롭고, 번호 뒤에 바꿀 항목만 적어도 됩니다.',
].join('\n')

function summary(s: Settings, preset = '') {
  const lines = [
    ...(catalogWarning ? [catalogWarning] : []),
    ...(preset ? [`프리셋: ${preset}`] : []),
    `Claude 메인: ${s.main.model} ${s.main.effort}${s.main.fast ? ' Fast' : ''}`,
    `Claude 워커 ${s.claude.length}자리`,
    ...s.claude.map((c, i) => `  #${i + 1} ${c.model} ${c.effort} · ${TRAIT_LABELS[c.trait]}`),
    `GPT 워커 ${s.gpt.length}자리`,
    ...s.gpt.map((g, i) => `  #${i + 1} ${g.model} ${g.effort}${g.fast ? ' Fast' : ''} · ${TRAIT_LABELS[g.trait]}`),
  ]
  return lines.join('\n')
}


type Applied = { settings: Settings; part: Part; done: string } | { done: string; saveDefaults: true } | { error: string }

function applyCommand(current: Settings, args: string): Applied {
  const s: Settings = JSON.parse(JSON.stringify(current))
  const words = args.split(/\s+/).filter(Boolean)
  const head = words[0]?.toLowerCase() ?? ''
  const rest = words.slice(1).map(w => w.toLowerCase())
  const trait = (w: string) => own(TRAIT_WORDS, w) ?? (TRAITS.includes(w as Trait) ? w as Trait : undefined)
  if (head === '배치' || head === 'preset') return { settings: { ...s, ...layout() }, part: 'gpt', done: '권장 자리 배치를 적용했습니다.' }
  if (head === '저장' || head === 'save') return { done: '새 세션의 워커 설정을 저장했습니다.', saveDefaults: true }
  if (head === 'main' || head === '메인') {
    let picked = false
    for (const raw of words.slice(1)) {
      const w = raw.toLowerCase()
      const key = modelKey(catalog, 'claude', raw)
      if (key !== undefined && (!picked || !EFFORTS.includes(w as Effort))) { s.main.model = key; picked = true }
      else if (EFFORTS.includes(w as Effort)) s.main.effort = w as Effort
      else if (w === 'fast') s.main.fast = true
      else if (w === 'nofast') s.main.fast = false
      else return { error: `main에 쓸 수 없는 값: ${w}` }
    }
    return { settings: s, part: 'main', done: '메인 설정을 바꿨습니다.' }
  }
  if (head === 'claude' || head === 'gpt') {
    const isGpt = head === 'gpt'
    const list: (ClaudeSlot | GptSlot)[] = isGpt ? s.gpt : s.claude
    const max = isGpt ? MAX_GPT : MAX_CLAUDE
    const n = Number(rest[0])
    if (!Number.isInteger(n)) return { error: `${head} 뒤에는 개수나 자리 번호가 와야 합니다.` }
    if (rest.length === 1) {
      if (n < 0 || n > max) return { error: `${head} 자리 수는 0~${max}입니다.` }
      while (list.length < n) list.push({ ...(list.at(-1) ?? (isGpt ? { model: preferred('gpt', 'high'), effort: 'high', fast: false, trait: 'auto' } : { model: preferred('claude', 'sonnet'), effort: 'medium', trait: 'auto' })) } as any)
      list.length = n
      return { settings: s, part: isGpt ? 'gpt' : 'claude', done: `${isGpt ? 'GPT' : 'Claude'} 워커를 ${n}자리로 바꿨습니다.` }
    }
    const slot = list[n - 1] as any
    if (!slot) return { error: `#${n} 자리가 없습니다 (지금 ${list.length}자리).` }
    let picked = false
    for (const raw of words.slice(2)) {
      const w = raw.toLowerCase()
      const key = modelKey(catalog, head, raw)
      if (key !== undefined && (!picked || !EFFORTS.includes(w as Effort))) { slot.model = key; picked = true }
      else if (EFFORTS.includes(w as Effort)) slot.effort = w
      else if (trait(w)) slot.trait = trait(w)
      else if (isGpt && w === 'fast') slot.fast = true
      else if (isGpt && w === 'nofast') slot.fast = false
      else return { error: `${head} #${n}에 쓸 수 없는 값: ${w}` }
    }
    return { settings: s, part: isGpt ? 'gpt' : 'claude', done: `${isGpt ? 'GPT' : 'Claude'} #${n} 자리를 바꿨습니다.` }
  }
  return { error: `모르는 명령: ${words[0]}` }
}

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    const result = await next(e)
    await ensureCatalog($, true)
    const saved = (await $.store.get('defaults')) as Settings | undefined
    const current = await read($, settings)
    try {
      const fresh = JSON.stringify(current) === JSON.stringify(DEFAULTS)
      let start = fresh ? initialSettings() : current
      if (fresh) {
        const chosen = await readPresetFile($)
        if (saved) start = workersOnly(saved)
        else if (chosen) start = withPreset(start, chosen)
        if (chosen) await update($, presetName, () => chosen.name)
        start = { ...start, ...restoredSlots(await readBridge($), start) }
      }
      const normalized = normalizedSettings(start)
      if (JSON.stringify(normalized) !== JSON.stringify(current)) await update($, settings, () => normalized)
      await writeBridge($, normalized)
    } catch (error) { await update($, notice, () => shortReason(error)) }
    await $.command.register({ name: 'workers', description: 'Worker settings: open the panel, or set them by text (/workers help)', argumentHint: '[help | claude <n> | gpt <i> <model> <effort> <trait> | 프리셋 <이름>]' })
    void $.ui.open({ id: PANE, title: '워커 설정' })
    try { await registerVariants($) } catch { /* retried on the first prompt */ }
    // Desktop app sessions are SDK-hosted and start with isInteractive false: they join the page once a
    // surface draws them (already, after a reload; else at session.attach). `-p` runs never get a surface.
    let drawn = false
    try { drawn = (await $.session.surfaces()).length > 0 } catch { /* none yet */ }
    remoteEnabled = (e.isInteractive !== false || drawn)
    pollGeneration += 1
    if (!remoteEnabled) return result
    await startRemote($)
    return result
  })

  // The model is told the settings beside a prompt only when they changed since it was last told.
  on('prompt.submit', async ($, e, next) => {
    await ensureCatalog($)
    try { await registerVariants($) } catch { /* the session is not bound yet */ }
    if (remoteEnabled && !(await read($, topic))) {
      const first = topicFrom(e.text)
      if (first) { await update($, topic, () => first); void mirror($) }
    }
    const text = describe(await read($, settings), await $.session.id())
    if (text === (await read($, lastSent))) return next(e)
    await update($, lastSent, () => text)
    return next({ ...e, context: [...(e.context ?? []), text] })
  })

  // A compaction drops what was attached, so tell the model again on the next prompt.
  on('session.compact', async ($, e, next) => {
    await update($, lastSent, () => '')
    return next(e)
  })

  // A device that joins later (Remote Control from another computer, a phone) never saw the
  // session.start open, so open the pane again for it.
  on('session.attach', async ($, e, next) => {
    const result = await next(e)
    await ensureCatalog($)
    // An SDK-hosted session (the desktop app) joins the remote page once a surface attaches; the poll
    // loop started here is stopped by the next session.start, like the one session.start starts.
    if (!remoteEnabled) {
      let cwd = ''
      try { cwd = String(await $.session.cwd()) } catch { /* not bound yet: the next attach retries */ }
      // Re-checked and set with no await between, so attaches arriving together start one poll loop.
      if (!remoteEnabled && cwd) {
        remoteEnabled = true
        try { await startRemote($) } catch { remoteEnabled = false }
      }
    }
    // Diagnostics for remote surfaces: which client joined and whether the pane was placed (kept under state/panel/).
    try {
      const log = `${await wfHome($)}/state/panel/attach.log`
      let old = ''
      try { old = await $.fs.read(log) } catch { /* first entry */ }
      const at = new Date(await $.clock.now()).toISOString()
      // Hosts without an opened binding have always skipped this optional diagnostic.
      const host: object = globalThis
      if (!('opened' in host)) return result
      const line = JSON.stringify({ at, surface: e.surface, clientId: e.clientId, opened: host.opened, surfaces: await $.session.surfaces(), panes: await $.ui.panes() })
      await $.fs.write(log, (old + line + '\n').slice(-20000))
    } catch { /* diagnostics only */ }
    return result
  })

  // A pane opened unasked waits undrawn on a narrow window; the band's button is an ask, so it opens at any width.
  on('ui.render', { component: 'AbovePrompt' }, async ($, e, next) => {
    if (e.surface === 'terminal' || e.props.hasSurvey || (await read($, bandHidden))) return next(e)
    await ensureCatalog($)
    const { Box, Button, Text } = $.ui.resolve(e) as any
    const s = await read($, settings)
    return (
      <Box flexDirection="row" gap={1} flexWrap="wrap">
        <Text dimColor>워커: Claude {s.claude.length} · GPT {s.gpt.length}</Text>
        <Button key="band-open" label="설정 열기" onPress={() => void $.ui.open({ id: PANE, title: '워커 설정' })} />
        <Button key="band-hide" label="숨기기" onPress={() => update($, bandHidden, () => true)} />
      </Box>
    )
  })

  on('command.run', { command: 'workers' }, async ($, e) => {
    await ensureCatalog($)
    await update($, bandHidden, () => false)
    void $.ui.open({ id: PANE, title: '워커 설정' })
    const args = e.args.trim()
    if (!args) return { text: summary(await read($, settings), await read($, presetName)) }
    const chosen = /^(?:프리셋|preset)\s+(\S+)$/i.exec(args)
    if (chosen) {
      const message = await usePreset($, chosen[1]!.toLowerCase())
      await update($, notice, () => message)
      return { text: `${message}\n\n${summary(await read($, settings), await read($, presetName))}` }
    }
    if (/^(help|도움말|\?)$/i.test(args)) return { text: help() }
    const current = await read($, settings)
    const result = applyCommand(current, args)
    if ('error' in result) return { text: `${result.error}\n\n${help()}` }
    if ('saveDefaults' in result) await $.store.set('defaults', workersOnly(current))
    else await change($, () => result.settings, result.part)
    return { text: `${result.done}\n\n${summary('settings' in result ? result.settings : current, await read($, presetName))}` }
  })

  on('agent.offer', async ($, e, next) => {
    if (!e.agent.startsWith(`${PLUGIN}:`)) return next(e)
    // The engine checks dispatch against what it offered, so the variants of the
    // current slots stay offered; the other model x effort variants stay hidden.
    const s = await read($, settings)
    const current = s.claude.some(slot => roles.some(role => e.agent === `${PLUGIN}:${variant(role.name, slot.model, slot.effort)}`))
    return { isOffered: dispatching.has(e.agent) || current }
  })

  on('agent.spawn', async ($, e, next) => {
    // Forks inherit the parent, workflow agents and teammates are not ours to place, and a coordinator
    // holding a slot would starve the subagents it spawns.
    if (e.fork || e.workflow || e.isTeammate || UNSLOTTED.has(e.subagentType)) return next(e)
    const map = await read($, agentSlots)
    // A slotted agent's own helpers share its slot.
    if (e.parentAgentId !== undefined && map[e.parentAgentId] !== undefined) return next(e)
    if (roles.length === 0) { try { await registerVariants($) } catch { /* not bound yet: roles take the plain path */ } }
    const s = await read($, settings)
    const live = (await $.agent.list()).filter(a => ACTIVE.has(a.status) && map[a.id] !== undefined)
    const busy = new Set([...live.map(a => map[a.id]), ...reserved])
    const free = s.claude.map((slot, index) => ({ slot, index })).filter(({ index }) => !busy.has(index))
    const full = () => ({ deny: `All ${s.claude.length} Claude worker slots are busy (worker panel). Wait for a running subagent to finish, or ask the user to add a slot. Do not retry in a loop.` })
    // A resumed run continues in a slot: its old one if it still holds it, else a free one.
    const resumed = e.resume?.agentId
    if (resumed !== undefined && map[resumed] !== undefined && live.some(a => a.id === resumed)) return next(e)
    if (free.length === 0 || live.length + reserved.size >= s.claude.length) return full()
    // A direct call to a listed variant still goes through slot assignment.
    const role = roles.find(r => r.name === e.subagentType || e.subagentType.startsWith(`${PLUGIN}:${r.name}--`))
    const wanted = role ? ROLE_TRAITS[role.name] ?? [] : []
    // Matching traits first, then auto slots (the orchestrator decides their job), then any other free slot.
    const rank = (t: Trait) => { const r = wanted.indexOf(t); return r >= 0 ? r : t === 'auto' ? wanted.length : wanted.length + 1 }
    const chosen = free.sort((x, y) => rank(x.slot.trait) - rank(y.slot.trait) || x.index - y.index)[0]
    if (!chosen) return full()
    const { slot, index } = chosen
    // Reserved before any await, so a second spawn in the same tick cannot take this slot.
    reserved.add(index)
    try {
      const record = async (agentId?: string) => {
        if (!agentId) return
        const now = new Set((await $.agent.list()).filter(a => ACTIVE.has(a.status)).map(a => a.id))
        await update($, agentSlots, m => Object.fromEntries([...Object.entries(m).filter(([id]) => now.has(id)), [agentId, index]]))
      }
      if (resumed !== undefined) {
        const started = await next(e)
        await record(started.agentId ?? resumed)
        return started
      }
      const prompt = `[Worker panel slot #${index + 1}, trait ${slot.trait}] ${TRAIT_BRIEFS[slot.trait]}

${e.prompt}`
      // Other agent types keep their own definition; the slot sets their model (effort cannot be set per spawn).
      if (!role) {
        const started = await next({ ...e, model: catalog.claude[slot.model], prompt })
        await record(started.agentId)
        return started
      }
      const type = `${PLUGIN}:${variant(role.name, slot.model, slot.effort)}`
      dispatching.add(type)
      try {
        const started = await next({ ...e, subagentType: type, model: undefined, prompt })
        await record(started.agentId)
        return started
      } finally {
        dispatching.delete(type)
      }
    } finally {
      reserved.delete(index)
    }
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    await ensureCatalog($)
    const { Box, Text, Button, Select } = $.ui.resolve(e) as any
    const s = await read($, settings)
    const msg = await read($, notice)
    const map = await read($, agentSlots)
    const active = (await $.agent.list()).filter(a => ACTIVE.has(a.status) && map[a.id] !== undefined)
    const busy = new Set(active.map(a => map[a.id]))
    const presets = await presetOptions($)
    const presetNow = await read($, presetName)
    const useSelect = e.surface === 'desktop' && Select

    // A dropdown on the desktop app, a cycling button elsewhere (every surface draws buttons).
    const pick = <T extends string,>(key: string, list: readonly T[], value: T, onPick: (v: T) => void) =>
      useSelect
        ? <Select key={key} options={list.map(v => ({ value: v, label: v }))} value={value} onSelect={(v: T) => onPick(v)} />
        : <Button key={key} label={`${value} ▸`} onPress={() => onPick(cycle(list, value))} />
    const toggle = (key: string, isOn: boolean, onPress: () => void) =>
      <Button key={key} label={isOn ? 'Fast ON' : 'Fast off'} variant={isOn ? 'primary' : 'secondary'} onPress={onPress} />
    const counter = (key: string, n: number, max: number, set: (n: number) => void) => (
      <Box flexDirection="row" gap={1}>
        <Button key={`${key}-minus`} label="−" onPress={() => n > 0 && set(n - 1)} />
        <Text bold>{n}</Text>
        <Button key={`${key}-plus`} label="+" onPress={() => n < max && set(n + 1)} />
      </Box>
    )

    const withCurrent = (list: string[], v: string) => (list.includes(v) ? list : [...list, v])
    const pickL = <T extends string,>(key: string, list: readonly T[], value: T, labels: Record<string, string>, onPick: (v: T) => void) =>
      useSelect
        ? <Select key={key} options={list.map(v => ({ value: v, label: labels[v] ?? v }))} value={value} onSelect={(v: T) => onPick(v)} />
        : <Button key={key} label={`${labels[value] ?? value} ▸`} onPress={() => onPick(cycle(list, value))} />
    return (
      <Box flexDirection="column" gap={1}>
        {catalogWarning && <Text>{catalogWarning}</Text>}

        <Box flexDirection="row" gap={1} flexWrap="wrap">
          <Text bold>프리셋</Text>
          {pickL('preset', withCurrent(['', ...presets], presetNow), presetNow, { '': '(없음)' }, v => v && void (async () => {
            const message = await usePreset($, v)
            await update($, notice, () => message)
          })())}
        </Box>

        <Box flexDirection="column">
          <Text bold>Claude 메인</Text>
          <Box flexDirection="row" gap={1} flexWrap="wrap">
            {pick('main-model', keys('claude'), s.main.model, v => void change($, x => (x.main.model = v, x), 'main'))}
            {pick('main-effort', EFFORTS, s.main.effort, v => void change($, x => (x.main.effort = v, x), 'main'))}
            {toggle('main-fast', s.main.fast, () => void change($, x => (x.main.fast = !x.main.fast, x), 'main'))}
          </Box>
        </Box>

        <Box flexDirection="column">
          <Box flexDirection="row" gap={2}>
            <Text bold>Claude 워커</Text>
            {counter('claude', s.claude.length, MAX_CLAUDE, n => void change($, x => {
              while (x.claude.length < n) x.claude.push({ ...(x.claude.at(-1) ?? { model: preferred('claude', 'sonnet'), effort: 'medium', trait: 'research-main' }) })
              x.claude.length = n
              return x
            }, 'claude'))}
          </Box>
          {s.claude.map((c, i) => (
            <Box flexDirection="row" gap={1} flexWrap="wrap">
              <Text dimColor={!busy.has(i)}>#{i + 1}{busy.has(i) ? ' 사용 중' : ''}</Text>
              {pick(`claude-${i}-model`, keys('claude'), c.model, v => void change($, x => (entryAt(x.claude, i).model = v, x), 'claude'))}
              {pick(`claude-${i}-effort`, EFFORTS, c.effort, v => void change($, x => (entryAt(x.claude, i).effort = v, x), 'claude'))}
              {pickL(`claude-${i}-trait`, TRAITS, c.trait, TRAIT_LABELS, v => void change($, x => (entryAt(x.claude, i).trait = v, x), 'claude'))}
            </Box>
          ))}
        </Box>

        <Box flexDirection="column">
          <Box flexDirection="row" gap={2}>
            <Text bold>GPT 워커</Text>
            {counter('gpt', s.gpt.length, MAX_GPT, n => void change($, x => {
              while (x.gpt.length < n) x.gpt.push({ ...(x.gpt.at(-1) ?? { model: preferred('gpt', 'high'), effort: 'high', fast: false, trait: 'impl-main' }) })
              x.gpt.length = n
              return x
            }, 'gpt'))}
          </Box>
          {s.gpt.map((g, i) => (
            <Box flexDirection="row" gap={1} flexWrap="wrap">
              <Text dimColor>#{i + 1}</Text>
              {pick(`gpt-${i}-model`, keys('gpt'), g.model, v => void change($, x => (entryAt(x.gpt, i).model = v, x), 'gpt'))}
              {pick(`gpt-${i}-effort`, EFFORTS, g.effort, v => void change($, x => (entryAt(x.gpt, i).effort = v, x), 'gpt'))}
              {pickL(`gpt-${i}-trait`, TRAITS, g.trait, TRAIT_LABELS, v => void change($, x => (entryAt(x.gpt, i).trait = v, x), 'gpt'))}
              {toggle(`gpt-${i}-fast`, g.fast, () => void change($, x => { const slot = entryAt(x.gpt, i); slot.fast = !slot.fast; return x }, 'gpt'))}
            </Box>
          ))}
        </Box>

        <Box flexDirection="row" gap={1} flexWrap="wrap">
          <Button key="save-defaults" label="기본값으로 저장" onPress={() => void (async () => {
            const cur = await read($, settings)
            await $.store.set('defaults', workersOnly(cur))
            await update($, notice, () => '새 세션의 워커 설정을 저장했습니다.')
          })()} />
          <Button key="load-defaults" label="기본값 불러오기" onPress={() => void (async () => {
            const saved = ((await $.store.get('defaults')) as Settings | undefined) ?? initialSettings()
            await change($, () => normalizedSettings(saved), 'gpt')
          })()} />
        </Box>
        {msg && <Text dimColor>{msg}</Text>}
      </Box>
    )
  })
}
