import { expect, test } from 'claude-code/testing'
import type { Engine } from 'claude-code/testing'

// Stand-ins for the engine calls the /workers command makes.
function engine(on: any, overrides: Record<string, (...a: any[]) => any> = {}) {
  const base: Record<string, (...a: any[]) => any> = {
    'fs.read': () => ({ deny: 'missing' }),
    'fs.write': () => ({ value: undefined }),
    'store.set': () => ({ value: undefined }),
    'config.set': () => ({ deny: 'not in test' }),
  }
  const hooks = { ...base, ...overrides }
  for (const [event, hook] of Object.entries(hooks)) on(event, hook)
  on('command.register', () => ({ value: { command: 'workers' } }))
  on('ui.open', () => ({ value: { isPlaced: true } }))
  if (!('env.get' in hooks)) on('env.get', (_: any, e: any) => ({ value: e.name === 'USERPROFILE' ? 'C:/test-home' : e.name === 'WF_HOME' ? 'C:/test-home/.wf' : undefined }))
  if (!('store.get' in hooks)) on('store.get', () => ({ value: undefined }))
  on('session.id', () => ({ value: 'test-session-0001' }))
  on('clock.now', () => ({ value: 0 }))
  on('agent.register', () => ({ value: { agent: 'worker-panel:x' } }))
  on('agent.list', () => ({ value: [] }))
}

const run = async ($: Engine, args: string) => (await $.command.run({
  command: 'workers', args, origin: { kind: 'composer' }, presentation: { isFullscreen: false, columns: 80 },
})).text

test('text commands change GPT and Claude settings and report them', async ($, on) => {
  engine(on)
  let text = await run($, '')
  expect(text).not.toContain('경고: models.toml')
  expect(text).toMatch(/GPT 워커 3자리/)

  text = await run($, 'gpt 1 mid max 구현메인 fast')
  expect(text).toMatch(/#1 mid max Fast · 구현 메인/)

  text = await run($, 'gpt 2')
  expect(text).toMatch(/GPT 워커 2자리/)

  text = await run($, 'claude 2 haiku xhigh 공격')
  expect(text).toMatch(/#2 haiku xhigh · 토의 메인 공격/)

  expect(await run($, '건축 크리틱')).toMatch(/모르는 명령/)

  text = await run($, '배치')
  expect(text).toMatch(/Claude 워커 4자리[\s\S]*토의 메인 공격[\s\S]*토의 메인 방어/)
})

test('bad input is refused with the help text and changes nothing', async ($, on) => {
  engine(on)
  let text = await run($, 'gpt 9')
  expect(text).toMatch(/0~8/)
  text = await run($, 'gpt 1 gemini')
  expect(text).toMatch(/쓸 수 없는 값: gemini/)
  text = await run($, 'claude 5 opus')
  expect(text).toMatch(/#5 자리가 없습니다/)
  text = await run($, '')
  expect(text).toMatch(/GPT 워커 3자리/)
})

test('the prompt context carries no machine paths, removed integrations or stale config paths', async ($, on) => {
  engine(on)
  let seen: string[] = []
  on('prompt.submit', (_: any, e: any) => { seen = e.context ?? []; return { text: e.text } })
  expect(await run($, '평가 중요')).toMatch(/모르는 명령/)
  await $.prompt.submit({ text: 'hi' } as any)
  const ctx = seen.join('\n')
  expect(ctx).not.toMatch(/local LLM|GPU|Measurement report|evaluator/i)
  expect(ctx).toMatch(/^Mode: general$/m)
  expect(ctx).not.toMatch(/[A-Za-z]:[\\/]/)
})

// A throwaway $WF_HOME holding presets and the model table, served through fs.read / fs.list.
const PRESET_FILES: Record<string, string> = {
  'presets/models.toml': '[claude]\nopus = "opus"\nsonnet = "sonnet"\nhaiku = "haiku"\n\n[gpt]\nhigh = "model-high"\nmid = "model-mid"\nlow = "model-low"\n',
  'presets/standard.toml': 'main_provider = "claude"\nmain_model = "opus"\nmain_effort = "high"\nclaude_slots = ["sonnet","haiku"]\ngpt_slots = ["mid"]\ndebate_max_rounds = 2\nreviewers = 2\ncritic_policy = "on-disagreement"\nstudy_cross_solve_rate = 0.5\n',
  'presets/solo-gpt.toml': 'main_provider = "gpt"\nmain_model = "high"\nmain_effort = "high"\nclaude_slots = []\ngpt_slots = ["mid","high"]\ndebate_max_rounds = 1\nreviewers = 1\ncritic_policy = "optional"\nstudy_cross_solve_rate = 0.25\n',
  'presets/broken.toml': 'main_provider = "claude"\nmain_model = "opus"\n',
}
const relativePath = (path: string) => path.replace(/\\/g, '/').replace('C:/test-home/.wf/', '')
const presetEngine = (on: any, writes: Record<string, string>, extra: Record<string, (...a: any[]) => any> = {}) => engine(on, {
  'fs.read': (_: any, e: any) => {
    const rel = relativePath(e.path)
    return rel in writes ? { value: writes[rel] } : rel in PRESET_FILES ? { value: PRESET_FILES[rel] } : { deny: 'missing' }
  },
  'fs.write': (_: any, e: any) => {
    const path = relativePath(e.path)
    if (e.ifVersion === 0 && path in writes) return { value: { isSet: false, version: 1 } }
    writes[path] = String(e.text)
    return { value: e.ifVersion === 0 ? { isSet: true, version: 1 } : undefined }
  },
  'fs.rename': (_: any, e: any) => {
    const from = relativePath(e.from)
    const to = relativePath(e.to)
    if (!(from in writes)) return { deny: 'missing source' }
    writes[to] = writes[from]!
    delete writes[from]
    return { value: undefined }
  },
  'fs.remove': (_: any, e: any) => {
    delete writes[relativePath(e.path)]
    return { value: { isDeleted: true, version: 0 } }
  },
  'fs.list': (_: any, e: any) => {
    const prefix = relativePath(e.path + '/')
    const entries = new Map<string, string>()
    for (const file of [...Object.keys(PRESET_FILES), ...Object.keys(writes)]) {
      if (!file.startsWith(prefix)) continue
      const [name, child] = file.slice(prefix.length).split('/')
      entries.set(name!, child ? 'dir' : 'file')
    }
    return { value: [...entries].map(([name, kind]) => ({ name, kind, size: 1, mtimeMs: 0, isLink: false })) }
  },
  ...extra,
})

const overridePath = 'state/panel/preset-overrides.json'
const modelOverride = { main_provider: 'gpt', main_model: 'low', main_effort: 'medium', claude_slots: [], gpt_slots: ['high', 'mid'] }

test('a failed rename leaves the selected preset intact and cleans up the staged file', async ($, on) => {
  const writes: Record<string, string> = { 'panel/preset.json': 'previous selection' }
  let staged = ''
  presetEngine(on, writes, {
    'fs.rename': (_: any, e: any) => { staged = relativePath(e.from); return { deny: 'rename failed' } },
  })
  expect(await run($, 'preset standard')).toContain('프리셋을 저장하지 못했습니다')
  expect(staged).toMatch(/^panel\/preset\.json\.[^/]+\.tmp$/)
  expect(writes).toEqual({ 'panel/preset.json': 'previous selection' })
})

test('/workers applies all five override fields and preserves the installed settings and writer format', async ($, on) => {
  const store = JSON.stringify({ other: null, standard: modelOverride })
  const writes: Record<string, string> = { [overridePath]: store, 'presets/standard.toml': PRESET_FILES['presets/standard.toml']! + 'auto_compact_window = 4096\n' }
  presetEngine(on, writes)
  const text = await run($, 'preset standard')
  expect(text).toMatch(/Claude 워커 0자리, GPT 워커 2자리/)
  expect(text).not.toContain('경고:')
  const expected = { auto_compact_window: 4096, claude_slots: [], critic_policy: 'on-disagreement', debate_max_rounds: 2,
    gpt_slots: ['model-high', 'model-mid'], main_effort: 'medium', main_model: 'model-low', main_provider: 'gpt',
    name: 'standard', reviewers: 2, study_cross_solve_rate: 0.5 }
  expect(writes['panel/preset.json']).toBe(JSON.stringify(expected, null, 2) + '\n')
  expect(writes[overridePath]).toBe(store)
})

for (const [label, store] of Object.entries({
  corrupt: '{',
  stale: JSON.stringify({ standard: { ...modelOverride, gpt_slots: ['sol'] } }),
  unknown: JSON.stringify({ standard: { ...modelOverride, reviewers: 8 } }),
  oversized: JSON.stringify({ standard: { ...modelOverride, claude_slots: Array(7).fill('opus') } }),
})) {
  test(label + ' override warns and applies the whole installed preset', async ($, on) => {
    const writes: Record<string, string> = {}
    presetEngine(on, writes)
    const initial = await run($, 'preset standard')
    expect(initial).not.toContain('설치된 프리셋 값을 사용했습니다')
    const installed = writes['panel/preset.json']
    writes[overridePath] = store
    const text = await run($, 'preset standard')
    expect(text).toMatch(/경고:.*설치된 프리셋 값을 사용했습니다/)
    expect(text).toMatch(/standard 프리셋을 적용했습니다/)
    expect(writes['panel/preset.json']).toBe(installed)
    expect(writes[overridePath]).toBe(store)
  })
}

for (const refused of ['state', 'state/panel', overridePath]) {
  test('refuses a link at ' + refused + ' before reading the override', async ($, on) => {
    let storeReads = 0
    const writes: Record<string, string> = {}
    presetEngine(on, writes, {
      'fs.list': (_: any, e: any) => {
        const prefix = (String(e.path).replace(/\\/g, '/') + '/').replace('C:/test-home/.wf/', '')
        const part = overridePath.slice(prefix.length).split('/')[0]
        const path = prefix + part
        return { value: [{ name: part, kind: path === overridePath ? 'file' : 'dir', size: 1, mtimeMs: 0, isLink: path === refused }] }
      },
      'fs.read': (_: any, e: any) => {
        const path = String(e.path).replace(/\\/g, '/').replace('C:/test-home/.wf/', '')
        if (path === overridePath) { storeReads++; return { value: JSON.stringify({ standard: modelOverride }) } }
        return path in PRESET_FILES ? { value: PRESET_FILES[path] } : { deny: 'missing' }
      },
    })
    expect(await run($, 'preset standard')).toMatch(/경고:.*설치된 프리셋 값을 사용했습니다/)
    expect(storeReads).toBe(0)
    expect(JSON.parse(writes['panel/preset.json']!).main_model).toBe('opus')
  })
}

test('legacy saved defaults load their workers and save only general settings', async ($, on) => {
  const workers = { main: { model:'haiku', effort:'low', fast:false }, claude:[], gpt:[] }
  const legacy = { ...workers, mode:'research', workflow:'code', research:{}, research_options:[] }
  let saved
  engine(on, {
    'store.get': (_: any, e: any) => ({ value: e.key === 'defaults' ? legacy : undefined }),
    'store.set': (_: any, e: any) => { if (e.key === 'defaults') saved = e.value; return { value: undefined } },
  })
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: 'C:/test-home/project', surface: null, isInteractive: false })
  expect(await run($, '')).toContain('Claude 메인: haiku low')
  await run($, 'save')
  expect(saved).toEqual({ ...workers, mode:'general', workflow:'revision' })
})

test('restores legacy session slots and dispatches a custom registry key', async ($, on) => {
  const file = 'state/bridge/sessions/test-session-0001.json'
  const writes: Record<string, string> = {
    'presets/models.toml': '\uFEFF' + PRESET_FILES['presets/models.toml']! + 'Custom = "provider-model[1m]" # custom ID\n',
    [file]: JSON.stringify({
      other: 42, mode: 'study', workflow: 'crit', study: {exam:true},
      claude_slots: [{ model: 'fable', effort: 'high', trait: 'auto' }],
      gpt_slots: [{ model: 'terra', effort: 'max', fast: true, trait: 'impl-main' }],
    }),
  }
  presetEngine(on, writes)
  let context = ''
  on('prompt.submit', (_: any, e: any) => { context = e.context.join('\n'); return { text: e.text } })
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: 'C:/test-home/project', surface: null, isInteractive: false })
  expect(JSON.parse(writes[file]!)).toMatchObject({
    other: 42, mode: 'general', workflow: 'revision', claude_slots: [{ model: 'opus', effort: 'high', trait: 'auto' }],
    gpt_slots: [{ model: 'mid', effort: 'max', fast: true, trait: 'impl-main' }],
  })
  expect(JSON.parse(writes[file]!).study).toBeUndefined()
  await run($, 'gpt 1 Custom high')
  expect(JSON.parse(writes[file]!).gpt_slots[0]).toMatchObject({ model: 'Custom', effort: 'high' })
  await $.prompt.submit({ text: 'test' } as any)
  expect(context).toContain('Custom (provider-model[1m])')
  expect(context).not.toContain('경고: models.toml')
})

for (const [name, line] of [['single quotes', "extra='custom'"], ['unknown table', '[other]']]) {
  test(name + ' in models.toml uses built-in IDs and warns in /workers and prompt context', async ($, on) => {
    presetEngine(on, { 'presets/models.toml': PRESET_FILES['presets/models.toml']! + line })
    let context = ''
    on('prompt.submit', (_: any, e: any) => { context = e.context.join('\n'); return { text: e.text } })
    const summary = await run($, '')
    expect(summary).toContain('경고: models.toml')
    const pane = await $.ui.mount({ plugin: 'worker-panel', component: 'Pane', requestId: 'worker-panel', surface: 'desktop',
      props: { title: '워커 설정', isFocused: false, bodyColumns: 80, placement: 'dock', scroll: { offset: 0, bodyRows: 60 }, view: {} } } as any)
    expect(await pane.find({ type: 'Text', text: /경고: models\.toml/ })).toBeDefined()
    await pane.unmount()
    await $.prompt.submit({ text: 'test' } as any)
    expect(context).toContain('경고: models.toml')
    expect(context).toContain('high (gpt-6.2-astra)')
  })
}

test('legacy preset model names resolve to IDs and configured fable wins', async ($, on) => {
  const writes: Record<string, string> = {
    'presets/standard.toml': PRESET_FILES['presets/standard.toml']!
      .replace('"opus"', '"fable"').replace('["sonnet","haiku"]', '["fable"]').replace('["mid"]', '["astra","sol","terra","luna"]'),
  }
  presetEngine(on, writes)
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await run($, 'preset standard')
  expect(JSON.parse(writes['panel/preset.json']!)).toMatchObject({
    main_model: 'opus', claude_slots: ['opus'], gpt_slots: ['model-high','model-mid','model-mid','model-low'],
  })
  writes['presets/models.toml'] = PRESET_FILES['presets/models.toml']!.replace('[claude]', '[claude]\nfable="custom-fable"')
  await $.session.start({ cwd: 'C:/test-home/project', surface: null, isInteractive: false })
  await run($, 'preset standard')
  expect(JSON.parse(writes['panel/preset.json']!)).toMatchObject({main_model:'custom-fable', claude_slots:['custom-fable']})
})

test('/workers 프리셋 applies a preset to the slots and writes the choice in the shape of wf preset use', async ($, on) => {
  const writes: Record<string, string> = {}
  presetEngine(on, writes)
  let text = await run($, '프리셋 standard')
  expect(text).toMatch(/standard 프리셋을 적용했습니다 \(Claude 워커 2자리, GPT 워커 1자리\)/)
  expect(text).toMatch(/프리셋: standard/)
  expect(text).toMatch(/Claude 메인: opus high/)
  // Each slot keeps the effort and trait it had; only the count and models come from the preset.
  expect(text).toMatch(/#1 sonnet medium · 조사 메인/)
  expect(text).toMatch(/#2 haiku high · 검토 메인/)
  expect(text).toMatch(/#1 mid high · 검토 메인/)
  const file = JSON.parse(writes['panel/preset.json']!)
  expect(Object.keys(file)).toEqual(['claude_slots', 'critic_policy', 'debate_max_rounds', 'gpt_slots', 'main_effort', 'main_model', 'main_provider', 'name', 'reviewers', 'study_cross_solve_rate'])
  expect(file).toMatchObject({ name: 'standard', main_model: 'opus', claude_slots: ['sonnet', 'haiku'], gpt_slots: ['model-mid'], reviewers: 2, study_cross_solve_rate: 0.5 })
  expect(writes['panel/preset.json']!.endsWith('}\n')).toBe(true)
  // The slots are also written for the GPT bridge.
  expect(JSON.parse(writes['state/bridge/sessions/test-session-0001.json']!).gpt_slots[0].model).toBe('mid')

  // A GPT-main preset keeps the Claude main and removes the Claude slots.
  text = await run($, '프리셋 solo-gpt')
  expect(text).toMatch(/Claude 워커 0자리/)
  expect(text).toMatch(/GPT 워커 2자리/)
  expect(text).toMatch(/Claude 메인: opus high/)
  expect(JSON.parse(writes['panel/preset.json']!).main_provider).toBe('gpt')
})

test('a preset that is missing, malformed or named badly is refused and changes nothing', async ($, on) => {
  const writes: Record<string, string> = {}
  presetEngine(on, writes)
  expect(await run($, '프리셋 lite')).toMatch(/프리셋 파일을 읽을 수 없습니다: presets\/lite\.toml/)
  expect(await run($, '프리셋 broken')).toMatch(/프리셋 broken의 내용이 올바르지 않습니다/)
  expect(await run($, '프리셋 ../x')).toMatch(/쓸 수 없는 프리셋 이름/)
  expect(await run($, '프리셋 models')).toMatch(/쓸 수 없는 프리셋 이름/)
  expect(writes['panel/preset.json']).toBeUndefined()
  expect(await run($, '')).toMatch(/GPT 워커 3자리/)
})

test('the pane offers the preset files and a new session starts from the chosen preset unless defaults were saved', async ($, on) => {
  const writes: Record<string, string> = {}
  writes['panel/preset.json'] = JSON.stringify({ name: 'standard', main_provider: 'claude', main_model: 'opus', main_effort: 'high',
    claude_slots: ['sonnet', 'haiku'], gpt_slots: ['model-mid'], debate_max_rounds: 2, reviewers: 2, critic_policy: 'on-disagreement', study_cross_solve_rate: 0.5 })
  presetEngine(on, writes)
  on('session.cwd', () => ({ value: 'C:/proj/studio' }))
  on('clock.sleep', () => ({ deny: 'test over' }))
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: 'C:/proj/studio', surface: 'desktop', isInteractive: true })
  const text = await run($, '')
  expect(text).toMatch(/프리셋: standard/)
  expect(text).toMatch(/Claude 워커 2자리/)
  expect(text).toMatch(/GPT 워커 1자리/)
  const ui = await $.ui.mount({ plugin: 'worker-panel', component: 'Pane', requestId: 'worker-panel', surface: 'desktop',
    props: { title: '워커 설정', isFocused: false, bodyColumns: 80, placement: 'dock', scroll: { offset: 0, bodyRows: 60 }, view: {} } } as any)
  expect(await ui.find({ key: 'preset' })).toBeDefined()
})

test('without WF_HOME every path is under the user home folder', async ($, on) => {
  const paths: string[] = []
  engine(on, {
    'fs.read': (_: any, e: any) => { paths.push(String(e.path).replace(/\\/g, '/')); return { deny: 'missing' } },
    'env.get': (_: any, e: any) => ({ value: e.name === 'USERPROFILE' ? 'C:/other-home' : undefined }),
  })
  await run($, '')
  expect(paths.length).toBeGreaterThan(0)
  expect(paths.every(p => p.startsWith('C:/other-home/.wf/'))).toBe(true)
})

test('a failed main apply is retried by the next request for the same main, and a failed mirror is rewritten', async ($, on) => {
  const req = (nonce: string) => JSON.stringify({ nonce, settings: {
    mode: 'aireview', workflow: 'policy', air: {}, study_options: [], profile_request: {}, main: { model: 'haiku', effort: 'low', fast: false },
    claude: [], gpt: [{ model: 'high', effort: 'high', fast: false, trait: 'impl-main' }] } })
  let inbox = req('n1')
  let configCalls = 0
  let stateWrites = 0
  let failNextStateWrite = true
  const states: string[] = []
  engine(on, {
    'fs.read': (_: any, e: any) => /inbox[\\/]+test-session-0001\.json$/.test(String(e.path)) ? { value: inbox } : { deny: 'missing' },
    'fs.write': (_: any, e: any) => {
      if (/state[\\/]+test-session-0001\.json$/.test(String(e.path))) {
        stateWrites++
        if (failNextStateWrite && states.length > 0) { failNextStateWrite = false; return { deny: 'sharing violation' } }
        states.push(String(e.text))
      }
      return { value: undefined }
    },
    'config.set': () => { configCalls++; return { deny: 'not in test' } },
  })
  on('session.cwd', () => ({ value: 'C:/proj/studio' }))
  let sleeps = 0
  on('clock.sleep', () => {
    sleeps++
    if (sleeps === 2) inbox = req('n2')
    return sleeps <= 3 ? { value: undefined } : { deny: 'test over' }
  })
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: 'C:/proj/studio', surface: 'desktop', isInteractive: true })
  await new Promise<void>(r => setTimeout(r, 80))
  // Both n1 and n2 asked for the same main; the first apply failed, so the second must try again.
  // One apply tries 5 config keys (model, effort|effortLevel, fastMode|fast); only one apply would be 5.
  expect(configCalls).toBeGreaterThan(5)
  const last = JSON.parse(states.at(-1) ?? '{}')
  expect(last.applied_nonce).toBe('n2')
  expect(last.settings).toEqual({mode:'general', workflow:'revision', main:{model:'haiku',effort:'low',fast:false},
    claude:[], gpt:[{model:'high',effort:'high',fast:false,trait:'impl-main'}]})
  expect(String(last.apply_error)).toMatch(/메인/)
  // The write that failed after n1 was retried on a later round.
  expect(stateWrites).toBeGreaterThan(states.length)
})

test('the page label is the first real request, (no app title lookup)', async ($, on) => {
  const writes: string[] = []
  engine(on, {
    'fs.write': (_: any, e: any) => { if (/panel[\\/]+remote[\\/]+state[\\/]/.test(String(e.path))) writes.push(String(e.text)); return { value: undefined } },
  })
  on('session.cwd', () => ({ value: 'C:/work/scratch-2026-11-25-abcd12' }))
  on('session.messages', () => ({ value: [] }))
  on('clock.sleep', () => ({ deny: 'test over' }))
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  on('prompt.submit', (_: any, e: any) => ({ text: e.text }))
  await $.session.start({ cwd: 'C:/work/scratch-2026-11-25-abcd12', surface: 'desktop', isInteractive: true })
  expect(JSON.parse(writes.at(-1)!).label).toBe('세션 test-ses')
  await $.prompt.submit({ text: '<system-reminder>ignore me</system-reminder>\n도시계획 보고서 3장 그림 다시 그려줘 그리고 표도 정리해 주면 좋겠다 길게 길게' } as any)
  await new Promise<void>(r => setTimeout(r, 20))
  expect(JSON.parse(writes.at(-1)!).label).toBe('도시계획 보고서 3장 그림 다시 그려줘 그리고 표도 정리해 주면 좋겠다 …')
})

test('a headless session without a surface writes no state file', async ($, on) => {
  const writes: string[] = []
  engine(on, {
    'fs.write': (_: any, e: any) => { if (/panel[\\/]+remote[\\/]+state[\\/]/.test(String(e.path))) writes.push(String(e.path)); return { value: undefined } },
  })
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: 'C:/work/project', surface: null, isInteractive: false })
  await run($, 'gpt 1')
  expect(writes.length).toBe(0)
})

test('a remote request from the settings page is applied once and mirrored', async ($, on) => {
  const inbox = JSON.stringify({ nonce: 'n1', settings: {
    mode: 'arch', workflow: 'crit', main: { model: 'opus', effort: 'high', fast: false },
    claude: [{ model: 'haiku', effort: 'xhigh', trait: 'debate-attack' }],
    gpt: [{ model: 'low', effort: 'max', fast: true, trait: 'impl-main' }] } })
  engine(on, {
    'fs.read': (_: any, e: any) => /inbox[\\/]+test-session-0001\.json$/.test(String(e.path)) ? { value: inbox } : { deny: 'missing' },
  })
  on('session.cwd', () => ({ value: 'C:/proj/studio' }))
  let sleeps = 0
  on('clock.sleep', () => (++sleeps === 1 ? { value: undefined } : { deny: 'test over' }))
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: 'C:/proj/studio', surface: 'desktop', isInteractive: true })
  await new Promise<void>(r => setTimeout(r, 50))
  const text = await run($, '')
  expect(text).toMatch(/#1 low max Fast · 구현 메인/)
})

test('a desktop app session (SDK-hosted, isInteractive false) joins the page at its first attach, with its project', async ($, on) => {
  const writes: string[] = []
  engine(on, {
    'fs.write': (_: any, e: any) => { if (/panel[\\/]+remote[\\/]+state[\\/]/.test(String(e.path))) writes.push(String(e.text)); return { value: undefined } },
  })
  on('session.cwd', () => ({ value: 'C:/work/Desktop/demo-studio' }))
  on('session.messages', () => ({ value: [] }))
  on('session.surfaces', () => ({ value: [] }))
  on('ui.panes', () => ({ value: [] }))
  on('clock.sleep', () => ({ deny: 'test over' }))
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  on('session.attach', (_: any, e: any) => ({ clientId: e.clientId }))
  await $.session.start({ cwd: 'C:/work/Desktop/demo-studio', surface: null, isInteractive: false })
  expect(writes.length).toBe(0)
  await $.session.attach({ surface: 'desktop', clientId: 'desktop-1' } as any)
  const state = JSON.parse(writes.at(-1)!)
  expect(state.project).toBe('demo-studio')
  expect(state.label).toBe('demo-studio')
  expect(Object.keys(state.settings).sort()).toEqual(['claude', 'gpt', 'main', 'mode', 'workflow'])
  const count = writes.length
  await $.session.attach({ surface: 'desktop', clientId: 'desktop-1' } as any)
  expect(writes.length).toBe(count)
})

test('after a reload an already drawn SDK session mirrors at start; scratch folders have no project', async ($, on) => {
  const writes: string[] = []
  engine(on, {
    'fs.write': (_: any, e: any) => { if (/panel[\\/]+remote[\\/]+state[\\/]/.test(String(e.path))) writes.push(String(e.text)); return { value: undefined } },
  })
  on('session.cwd', () => ({ value: 'C:/work/scratch-2026-11-25-abcd12' }))
  on('session.messages', () => ({ value: [] }))
  on('session.surfaces', () => ({ value: ['desktop'] }))
  on('clock.sleep', () => ({ deny: 'test over' }))
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  await $.session.start({ cwd: 'C:/work/scratch-2026-11-25-abcd12', surface: null, isInteractive: false })
  const state = JSON.parse(writes.at(-1)!)
  expect(state.project).toBe('')
  expect(state.label).toBe('세션 test-ses')
})

test('attaches arriving together start one poll loop, and an attach that cannot read the folder is retried', async ($, on) => {
  let sleeps = 0
  let cwdFails = 1
  engine(on)
  on('session.cwd', () => (cwdFails-- > 0 ? { deny: 'not bound yet' } : { value: 'C:/work/Desktop/p' }))
  on('session.messages', () => ({ value: [] }))
  on('session.surfaces', () => ({ value: [] }))
  on('ui.panes', () => ({ value: [] }))
  on('clock.sleep', () => { sleeps += 1; return { deny: 'test over' } })
  on('session.start', (_: any, e: any) => ({ cwd: e.cwd }))
  on('session.attach', (_: any, e: any) => ({ clientId: e.clientId }))
  await $.session.start({ cwd: 'C:/work/Desktop/p', surface: null, isInteractive: false })
  await $.session.attach({ surface: 'desktop', clientId: 'desktop-1' } as any)
  await new Promise<void>(r => setTimeout(r, 20))
  expect(sleeps).toBe(0)
  await Promise.all([1, 2, 3].map(i => $.session.attach({ surface: 'desktop', clientId: `desktop-${i}` } as any)))
  await new Promise<void>(r => setTimeout(r, 20))
  expect(sleeps).toBe(1)
})
