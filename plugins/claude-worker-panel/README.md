# claude-worker-panel

A Claude Code **mod** (plugin with a hooks module) that puts a worker-settings panel beside the chat. It is Claude-only: the Codex CLI side of the kit has no panel and uses its own local worker settings.

## What it shows

- **Model choices** come from the Claude and GPT tables in `$WF_HOME/presets/models.toml`. The panel shows each key, and prompt context includes the corresponding model ID. A missing file uses the bundled registry silently. An invalid file uses the bundled registry and adds a warning to the panel and prompt context.
- **Claude main**: model, effort, Fast.
- **Claude worker slots** (0-6): model, effort and trait per slot. Subagent spawns (`architect`, `researcher`, `reviewer`, `critic`, others) take a free slot, matching trait first, then `auto`.
- **GPT (Codex) worker slots** (0-8): model, effort, Fast and trait per slot. The panel writes them to `$WF_HOME/state/bridge/sessions/<session>.json`, where the worker bridge reads them; `worker_submit` takes `session` and `role` (a trait or `auto`).
- **Preset selector**: `full`, `standard`, `lite`, `solo-claude`, `solo-gpt`. It reads `$WF_HOME/presets/*.toml` (aliases resolved through `models.toml` next to them), applies slot counts and models to the session, and writes the choice to `$WF_HOME/panel/preset.json` (the same file `wf preset use` writes). A new session starts from that file; settings saved with "기본값으로 저장" win over it.
- A one-line band above the prompt and the text command `/workers help` (works where the panel is not drawn, e.g. a phone).
- Optional remote settings page support: the session mirrors itself to `$WF_HOME/state/panel/remote/state/<session>.json` and applies requests from `inbox/<session>.json`.

Everything is read relative to `WF_HOME` (default `~/.wf`). Diagnostics go to `$WF_HOME/state/panel/`.

## Enable

Requirements: Claude Code CLI 2.1.287 or newer, or Claude Desktop 2.1.286 or newer.

- Point Claude Code at the folder with `CLAUDE_CODE_PLUGIN_DIRS`, using `;` between folders on Windows and `:` elsewhere, for example `CLAUDE_CODE_PLUGIN_DIRS=C:\path\to\plugins\claude-worker-panel`.
- Or install it from this kit's marketplace (replace `<owner>/<repo>`), then run `/reload-plugins`:

  ```
  /plugin install worker-panel --marketplace <owner>/<repo>
  ```

  Do not combine both routes, or the mod loads twice. See [docs/plugins.md](../../docs/plugins.md).
- `wf install` puts the subagent definitions the slots wrap (`~/.claude/agents/*.md`) in place.

Start a new Claude Code session and run `/workers`.

## Limits

- Claude Code only. Team and Enterprise policy may block user mods; if the panel does not appear, check with your administrator.
- Main model, effort and Fast are applied through the host's config; a surface that refuses them reports it and leaves the model picker to you.
- The panel shows settings and enforces slots on subagent spawns. It does not replace the floor rules in the global rules (approvals, cross review, loop limits).

## Develop

```
claude plugin test .
node --test --test-isolation=none tests/model-parity.mjs
```

The mod tests use `claude-code/testing`. The Node test compares the built-in registry with the shipped `core/presets/models.toml`. Claude Code generates type definitions in `.claude-plugin/types/` (git-ignored).
