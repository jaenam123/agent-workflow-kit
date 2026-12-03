# wf-harness

Windows session hooks, bridge job waiting and watchdog inspection. Build with `cargo build --release --offline` in this crate. Put `wf-harness.exe` in `$WF_HOME/bin` and add that directory to the PATH inherited by both clients. Restart clients after changing PATH. `WF_HOME` defaults to `~/.wf`.

## Register the hooks

Use Claude Code 2.1.139 or later for exec-form `args` and Codex CLI 0.170.0 or later for `commandWindows`. Update the registrations and the installed `wf-harness` binary together. If an upgrade changes a Codex command, review and trust it again in `/hooks` before relying on session handoffs.

Run `wf build`, then `wf install --tool both` to register the absolute path to the installed harness. For manual registration with the harness on PATH, merge `dist/claude/settings.json` into Claude Code's `~/.claude/settings.json` or `dist/codex/hooks.json` into Codex's `~/.codex/hooks.json`. In Codex open **`/hooks`** and trust the commands after registration or upgrade.

Claude Code executes the harness directly with the arguments in `args`.

```json
{
  "hooks": {
    "SessionStart": [
      { "hooks": [{ "type": "command", "command": "wf-harness.exe", "args": ["hook", "session-start"] }] }
    ],
    "UserPromptSubmit": [
      { "hooks": [{ "type": "command", "command": "wf-harness.exe", "args": ["hook", "prompt"] }] }
    ],
    "Stop": [
      { "hooks": [{ "type": "command", "command": "wf-harness.exe", "args": ["hook", "stop"] }] }
    ]
  }
}
```

Codex uses `commandWindows` for PowerShell and `command` for POSIX shells. Its `UserPromptSubmit` entry uses the following handler. `SessionStart` and `Stop` use `session-start` and `stop` with the same `--host codex` arguments.

```json
{
  "type": "command",
  "command": "'wf-harness.exe' hook prompt --host codex",
  "commandWindows": "& 'wf-harness.exe' hook prompt --host codex"
}
```

* **UserPromptSubmit** marks the session active, cancels its previous idle watcher and clears its own unconsumed handoff. For Claude (the default host), with `worker_suffix = true`, a trailing worker set such as `C1_GPT2_1` updates `state/bridge/sessions/<session>.json`. Panel slot fields are preserved.
* **Codex UserPromptSubmit** initializes a missing session file from its sibling `default.json`, or uses the built-in general-mode configuration. It emits the session ID, mode, applicable workflow, subagents and worker settings as additional context. A per-session digest suppresses repeats until the session JSON or model registry changes. A Codex SessionStart with source `resume`, `compact` or `clear` causes the next prompt to emit the settings again. Template edits apply to future sessions. See [the Codex guide](../../docs/codex.md). Session `panel-default` (any case) is reserved: the bridge reads it live from `default.json`, so a prompt for that ID logs a line, returns `{}` and never creates or updates `panel-default.json`.
* **Antigravity** registers `SessionStart`, `PreInvocation` and `Stop` as `hook session-start|prompt|stop --host antigravity` (the `antigravity/hooks.json` snippet from `wf build`, merged into `~/.gemini/config/hooks.json`; the Antigravity app and IDE do not run plugin hooks). PreInvocation is the prompt event: it runs before every model call, does the same bookkeeping, and injects the same worker-settings block as Codex (listing Antigravity subagents) only when the per-session digest changes. It writes its log line only when `invocationNum` is 1 or `lastUserInput` differs from the stored digest. Context is returned as `{"injectSteps":[{"systemMessage":{"systemMessage":"…","metadata":{"source":"agent-workflow-kit"}}}]}`, otherwise `{}`. SessionStart has no `source` field, so every Antigravity SessionStart is treated as a fresh start and delivers the newest Antigravity handoff for the project. It also clears the session's settings digest, because it fires on resume too and earlier injected steps may have been compacted away, so the next PreInvocation re-injects the block. Stop always returns `{}` and does nothing while `continuationActive` is true. Each handoff records the host that wrote it. Antigravity sessions receive and drain only Antigravity handoffs; Claude and Codex sessions keep sharing theirs, including older records without a host, and never see Antigravity notes. The idle watcher also reads Antigravity brain logs (`transcript.jsonl`, one step per line with `step_index` and `source`): context size is `input_tokens + cache_read_tokens` of the last step that reports `input_tokens` (output excluded, as for Claude), the user message is the last `USER_EXPLICIT`/`USER_INPUT` content and the assistant message is the last nonempty `MODEL` content, which stands in for the missing `last_assistant_message`. Thinking, tool arguments and system steps are ignored. Antigravity tool calls carry no IDs, so pending tool calls are not detected. This format was observed in local Antigravity CLI transcripts (November 2026), not taken from official documentation. If it differs, the watcher finds no token count and saves no handoff (fails closed).
* **Stop** records the active session, project, transcript path, generation and wall-clock time, starts a detached idle watcher and returns `{}` immediately in both hosts. A newer Stop supersedes the previous watcher. A wake more than ten minutes late skips the handoff, as does an active bridge job for the same session. Background `wait-jobs` can wake that session itself.
* **SessionStart** on resume discards the session's own note. All fresh sessions in the same working directory share handoff notes. The first fresh startup consumes the newest note from the last 24 hours and discards older notes for that project. In `hookSpecificOutput.additionalContext`, the hook labels the excerpt as untrusted transcript data, encloses it in start and end markers and escapes angle brackets inside it.

Stored assistant replies and handoff excerpts are capped at 4,000 Unicode characters each. Handoff notes keep the last 1,500 characters of each user and assistant message separately. Attended hooks prune notes older than 24 hours across project state files, checking up to 500 files per invocation and rotating through larger collections. Worker and unattended hooks return before accessing state. A pruning error logs a warning and the hook continues. On Windows, failure to clear a stdio handle's inheritance flag logs a warning and returns `{}` before saving Stop state or spawning a watcher. The watcher requests `CREATE_BREAKAWAY_FROM_JOB`. If the host refuses breakaway, it starts with null stdio in the host Job object, where a kill-on-close policy can terminate it.

The watcher requires a known context size at or above `min_context_tokens`. It skips handoffs when token usage is missing. It checks for a final question, an outstanding tool call or background task, or a pending or in-progress item in the latest structured Claude TodoWrite or Codex update_plan list. With sufficient context it also saves a note for an empty, visibly incomplete or unreadable reply. A declarative reply with unfinished work mentioned only in prose can be missed. An ordinary closing question can trigger a note. The note contains transcript excerpts and pending IDs. No model is called.

The commands read one JSON object on stdin. Both hosts can send `session_id`, `cwd` and `transcript_path`. The parser also accepts `sessionId`, `thread_id`, `threadId`, `conversation_id` or `conversationId` for the session, `working_directory` or `workingDirectory` for the project, and `rollout_path` or `transcriptPath` for the transcript. An empty `cwd` falls back to the first nonempty `workspacePaths` entry. Prompt uses `prompt`; Antigravity's `lastUserInput` and `invocationNum` only limit logging. SessionStart accepts an absent `source`, `startup`, `fresh` or `new` for fresh sessions. Stop accepts optional `last_assistant_message` and `stop_hook_active` (or `stopHookActive`, `continuationActive`). Harness state and handoff excerpts live under `$WF_HOME/state/harness`. Decisions and errors go to `harness.log` there, rotating at 1 MiB with one `.old` copy. If a hook receives invalid arguments or encounters a runtime error, the harness writes the diagnostic to stderr, prints `{}` and exits 0 so Claude, Codex or Antigravity can continue. Usage errors in other commands exit 2. Claude unattended runs skip all hooks. Either `WF_WORKER` or `CODEX_PIPELINE_WORKER` also disables hooks when its value is nonempty, except for `0`, `false` and `no` (case-insensitive).

## T3 Code threads

When `T3CODE_THREAD_ID` is set, every host (`claude`, `codex` and `antigravity`) keys the settings block by the thread session `t3-<thread id>`. The block is emitted at session start and when the settings change, and Stop, idle and handoff are skipped. Antigravity still receives the block as `injectSteps`. T3 drives Claude through the Agent SDK, so Claude reports `CLAUDE_CODE_SESSION_ATTENDED=0` even for the interactive thread; under T3 only `CLAUDE_CODE_ENTRYPOINT=sdk-cli` counts as unattended.

## Configuration and commands

Optional `$WF_HOME/config.toml` settings, shown with their defaults:

```toml
[harness]
idle_seconds = 3300
min_context_tokens = 40000
worker_suffix = false

[harness.watchdog]
act = false
```

The harness clamps `idle_seconds` to 60–7200 seconds and reports adjustments on stderr. Only builds with debug assertions honor the test idle-time overrides.

* `wf-harness wait-jobs <job_id>... [--all]` polls `$WF_HOME/state/bridge/<job_id>/job.json` every ten seconds and prints progress every five minutes. By default it returns at the first terminal job. `--all` waits for every ID. It follows bridge recovery chains. The default timeout is 65 minutes. An ID whose job file is still missing after two minutes produces a nonzero exit. Optional limits are `--timeout-min`, `--print-every-min` and `--wake-every-min`.
* `wf-harness jobs` lists jobs updated within 24 hours. `config` prints effective settings and the Claude CLI found on PATH, if installed.
* `wf-harness scheduler status|drain|restart` contacts the bridge's authenticated Windows pipe. For drain/restart, `--force` previews affected jobs and `--force --yes` confirms.
* `wf-harness watchdog once [--dry-run]` samples running jobs. Invoke periodically for consecutive observations. The default records observations. Dry-run writes nothing. Setting `act = true` permits recovery requests to the bridge. Optional `observe_until` is a quoted RFC 3339 timestamp delaying action. `watchdog status` shows verdicts and counts. `proc-start <pid>` reports the process birth time used by the bridge.

