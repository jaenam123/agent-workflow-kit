import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { builtin, parseCatalog } from '../hooks/models.ts'

test('the mod fallback matches every key and ID in core/presets/models.toml', () => {
  const source = readFileSync(new URL('../../../core/presets/models.toml', import.meta.url), 'utf8')
  const installed = parseCatalog(source)
  for (const provider of ['claude', 'gpt']) {
    assert.deepEqual({ ...installed[provider] }, builtin[provider])
  }
})
