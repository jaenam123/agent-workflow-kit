export type Provider = 'claude' | 'gpt'
export type Catalog = Record<Provider, Record<string, string>>

// Migration data also records the bundled ID for each original GPT tier.
// Two historical keys share the middle tier; only one supplies its default ID.
const legacy: Record<Provider, Record<string, { key: string; defaultId?: string }>> = {
  claude: { fable: { key: 'opus' } },
  gpt: {
    astra: { key: 'high', defaultId: 'gpt-6.2-astra' },
    sol: { key: 'mid', defaultId: 'gpt-6.2-sol' },
    terra: { key: 'mid' },
    luna: { key: 'low', defaultId: 'gpt-6-luna' },
  },
}

export const builtin: Catalog = {
  claude: { opus: 'opus', sonnet: 'sonnet', haiku: 'haiku' },
  gpt: Object.fromEntries(Object.values(legacy.gpt).filter(row => row.defaultId).map(row => [row.key, row.defaultId!])),
}

export function modelKey(table: Catalog, provider: Provider, value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined
  if (Object.hasOwn(table[provider], value)) return value
  const alias = Object.hasOwn(legacy[provider], value) && legacy[provider][value]?.key
  return alias && Object.hasOwn(table[provider], alias) ? alias : undefined
}

// The registry accepts only two flat tables and literal, unescaped model IDs.
export function parseCatalog(text: string): Catalog {
  const tables: Record<string, Record<string, string>> = Object.create(null)
  let table: Record<string, string> | undefined
  for (const raw of text.replace(/^\uFEFF/, '').split(/\r?\n/)) {
    const line = raw.replace(/^[ \t]+|[ \t]+$/g, '')
    if (!line || line.startsWith('#')) continue
    const section = /^\[(claude|gpt)\]$/.exec(line)
    if (section) {
      if (Object.hasOwn(tables, section[1]!)) throw Error('duplicate model table')
      table = tables[section[1]!] = Object.create(null)
      continue
    }
    const pair = /^([A-Za-z0-9_-]+)[ \t]*=[ \t]*"([A-Za-z0-9][A-Za-z0-9._:\[\]-]*)"[ \t]*(?:#[\s\S]*)?$/.exec(line)
    if (!table || !pair) throw Error('invalid model entry')
    const key = pair[1]!
    if (Object.hasOwn(table, key)) throw Error('duplicate model key')
    table[key] = pair[2]!
  }
  if (!tables.claude || !tables.gpt) throw Error('missing model table')
  return { claude: tables.claude, gpt: tables.gpt }
}
