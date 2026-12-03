# Content conventions for `core/`

Everything under `core/` is the single, orchestrator-neutral source. `wf build` renders it for Claude Code (`dist/claude`) and OpenAI Codex CLI (`dist/codex`). Workflow text is written in Korean; code, file names and frontmatter keys stay in English.

## Layout

| Path | What | Installed to |
|---|---|---|
| `core/rules/NN-name.md` | Global rule fragments, concatenated in name order | block in `~/.claude/CLAUDE.md` / `~/.codex/AGENTS.md` |
| `core/modes/general/skills/worker-panel/SKILL.md` | Worker-panel skill (frontmatter: `name`, `description` only) | `~/.claude/skills/` / `~/.agents/skills/` |
| `core/modes/general/house-rules.md` | General mode rules shared by both tools | `~/.wf/modes/general/` |
| `core/roles.toml` | Subagent roles (`architect`, `researcher`, `reviewer`, `critic`) and `[terms]` | `~/.claude/agents/<id>.md` / `~/.codex/agents/<id>.toml` |

## Paths inside text

Refer to installed locations, never to a personal machine:
- general mode rules: `~/.wf/modes/general/house-rules.md`
- helper binaries: `~/.wf/bin/<tool>` (e.g. `~/.wf/bin/wf-harness wait-jobs`)
- when a helper binary may be missing, say what to do instead (e.g. if `wf-harness` is not installed, check status at most every 5 minutes instead of polling)
- never an absolute path from a personal machine (a user profile folder or a data drive), a user name, a real project or course name.

## Terms (`[terms]` in `core/roles.toml`)

Only rule fragments and skills may use `{{key}}`; mode data files must not (they are shared by both tools). Unknown keys fail the build.

| Key | Claude Code | Codex CLI |
|---|---|---|
| `{{main}}` | 메인(Claude) 세션 | 메인(Codex) 세션 |
| `{{rules_file}}` | `~/.claude/CLAUDE.md` | `~/.codex/AGENTS.md` |
| `{{cross_worker}}` | GPT(Codex) 워커(`worker_submit`) | Claude 워커(`worker_submit`, 선택 기능) |
| `{{panel}}` | 워커 패널(`/workers`) | 로컬 워커 설정 |

Subagent names are the same in both tools: `architect`, `researcher`, `reviewer`, `critic`. Write them literally.

Where a mechanism differs between the tools and no term fits (e.g. how to wait in the background, which settings to check), write both briefly, labelled `Claude Code:` and `Codex:`.

## Removed from the public version

- Third-party evaluator integrations that are not part of this kit: remove every mention.
- Local LLMs: no local judgment model or its tools, no local-model experiment tooling, GPU locks, local model lists or VRAM. Where a step asked a local model for advice, the main session decides; keep the decision record if the step had one.
- 5-hour usage pinger.
- "DOT review via the ChatGPT app" becomes "external review packet": write `review/external-<task_id>.md` (diff, context, questions) for a reviewer outside the pipeline; the change stays unapplied until the answer comes back.
- Fixed model names in workflow text ("Opus", "Astra"): say the role or tier instead (상위 모델 / 기본 모델); presets decide the actual models.
- Dated anecdotes ("added after the 2026-11-26 session…"): keep the rule, drop the story.

## Floor rules (never removable by presets)

User approval steps, attack/cross review, independent review of one's own changes, the high-risk change gate and loop limits.

## Runtime layout (tools and state)

| Path | What |
|---|---|
| `~/.wf/bin/` | `wf`, `wf-harness`, `worker-panel-web` |
| `~/.wf/config.toml` | Optional harness and bridge settings |
| `~/.wf/state/<component>/` | Runtime state, logs and locks (`harness`, `bridge`, `panel`) |
| `~/.wf/state/bridge/sessions/<session>.json` | per-session worker slots written by the panel, read by the bridge and harness |
| `~/.wf/bridge/` | the worker bridge MCP server (Node) |
| `~/.wf/plugins/claude-worker-panel/` | the Claude Code worker-panel mod (Claude only) |

Every tool takes its root from `WF_HOME` (default `~/.wf`) so tests can use a temporary directory. No tool may hard-code a user name, a drive letter or a machine path.
