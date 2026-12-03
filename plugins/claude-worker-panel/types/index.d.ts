export type Effort = 'low' | 'medium' | 'high' | 'xhigh' | 'max'
export type ClaudeModel = string
export type GptModel = string

// The job a worker slot is for: auto (the orchestrator decides), debate attacker/defender, or lead/support in implementation, review and research.
export type Trait = 'auto' | 'debate-attack' | 'debate-defense' | 'impl-main' | 'impl-sub' | 'review-main' | 'review-sub' | 'research-main' | 'research-sub'

export type MainSettings = { model: ClaudeModel; effort: Effort; fast: boolean }
export type ClaudeSlot = { model: ClaudeModel; effort: Effort; trait: Trait }
export type GptSlot = { model: GptModel; effort: Effort; fast: boolean; trait: Trait }
export type Settings = { mode: 'general'; workflow: 'revision'; main: MainSettings; claude: ClaudeSlot[]; gpt: GptSlot[] }

// Keep the panel shape distinct from the host's own Settings type inside its module.
type PanelSettings = Settings

declare global {
  function setTimeout(callback: () => void, delay: number): unknown
}

declare module 'claude-code' {
  interface PluginState {
    'worker-panel': {
      settings: Shaped<PanelSettings>
      // Running subagent id -> Claude slot index, so a reload keeps occupancy.
      agentSlots: Record<string, number>
      notice: string
      // The settings text last attached to a prompt.
      lastSent: string
      // The one-line summary band above the prompt was hidden by the user.
      bandHidden: boolean
      // The last request from the remote settings page that this session applied.
      appliedNonce: string
      // Why the last remote request failed to save (empty when it was saved).
      applyError: string
      // JSON of the main settings last applied successfully ('' when unknown or the last apply failed).
      appliedMain: string
      // The session's first real request, shortened; names the session on the remote settings page.
      topic: string
      // The preset chosen on the panel or in /workers ('' = none; same name as $WF_HOME/panel/preset.json).
      presetName: string
    }
  }
}
