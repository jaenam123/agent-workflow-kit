# Worker settings page

Inside T3 Code, run `worker-panel-web open --t3-thread --print-url --no-browser` to open settings for the current thread. Use `open --session <id>` to select a session explicitly. A **T3 thread** row lets you edit its worker slots. The main model is picked in T3's own model picker, so the page shows no main card for T3 threads or the default template; a saved main value is kept unchanged. Before the first hook or save, the page displays the current default template. Saving writes the thread's own settings file.

Build in this directory with `cargo build --offline --locked`. Run `worker-panel-web open` to start the server if needed and sign in. On Windows this opens an Edge app window, falling back to a Chrome app window and then the default browser. On other platforms the command prints the sign-in URL.

To paste the URL into the Codex desktop side tab, run `worker-panel-web open --print-url --no-browser`. The ticket expires after 60 seconds, works once, and is replaced by the next `open` command. Redeeming the ticket creates a 12-hour session. Manual token logins last 30 days. The server and the cookie enforce both lifetimes. Treat the URL as a temporary password. Use `--print-url` alone to print the URL and open the browser, or `--no-browser` to skip the browser.

For manual login, run `worker-panel-web serve` and visit `http://127.0.0.1:8765`. The first server start creates a random token in `$WF_HOME/state/panel/access.token`. `worker-panel-web token-path` prints the path where `serve` will create the token. `worker-panel-web check` validates the configuration and prints the bind address without starting the server.

`WF_HOME` defaults to `~/.wf`. The server creates `state/panel/config.json` with `bind` and optional `extra_hosts`. Use an explicit loopback or Tailscale IP and port for the bind address. Each extra Host header entry requires an IP or a tailnet DNS name with a port.

Select a mirrored session to edit its main model and worker slots. The page reads `state/panel/remote/state/<session>.json` and sends changes through `state/panel/remote/inbox/<session>.json`. The panel plugin applies each request and acknowledges its nonce.

In **공통 프리셋**, select an installed preset to edit its main provider, model, reasoning effort, and up to six worker slots per provider. At least one worker slot is required. **저장** saves registry aliases in `$WF_HOME/state/panel/preset-overrides.json`. **기본값으로** removes that preset’s override. **프리셋 적용** resolves the saved aliases through `models.toml` and writes the selection to `$WF_HOME/panel/preset.json`. Applying with unsaved edits prompts you to save first. Switching presets prompts you to discard edits. Saving or resetting the active preset also updates the selection when its model aliases resolve. A reset still removes the override if resolution fails and reports the reason. These controls work without an active session.

`GET /api/presets` returns the installed names, current selection, provider alias-to-ID maps under `models`, and each preset’s installed and effective settings under `presets`. A stale override produces a warning and the editor shows the installed defaults. Overrides for removed presets have a warning and null installed and effective settings. Authenticated clients can send `POST /api/presets/models` with `X-WPW: 1`, a JSON content type, and either the five model fields plus `name` or `{"name":"standard","reset":true}`. The response includes `reapplied`. An unreadable override store produces a top-level warning on list and apply. Saving returns HTTP 409. After confirmation, **수정값 전체 초기화** posts `{"reset_all":true}` and atomically replaces the store with an empty object. Apply the desired preset to refresh the active selection. If a file or directory blocks the storage path, repair the layout first.

**AI 사용량** shows remaining usage and reset times in your browser’s local time. The authenticated `GET /api/usage` route selects the newest local reading for each provider, preferring T3 Code on a tie. It looks under `T3CODE_HOME/caches`, `CODEX_HOME/sessions`, and `CLAUDE_CONFIG_DIR/.claude.json`. The respective roots default to `%USERPROFILE%\.t3`, `%USERPROFILE%\.codex`, and `%USERPROFILE%`. Gemini appears as unavailable until the Antigravity cache contains usage windows. T3 refreshes on demand. Its timestamp records the last value change. When T3 reports an unavailable reason, the panel shows the reason alongside any available fallback. The server caches readings for 10 seconds. The visible page refreshes every minute, marks readings older than 30 minutes, and hides percentages after reset.

## Connect a worker bridge

Use the absolute path to `$WF_HOME/bridge/src/server.mjs` for `<server-path>`. For a custom workflow home, pass its absolute path as `WF_HOME` to both clients.

**Claude Code** ([stdio registration](https://code.claude.com/docs/en/mcp))

```sh
claude mcp add --scope user --transport stdio pipeline_workers -- node "<server-path>"
```

**Codex** ([MCP configuration](https://developers.openai.com/codex/mcp/))

Add this table to `~/.codex/config.toml`. Use forward slashes in the absolute path on Windows.

```toml
[mcp_servers.pipeline_workers]
command = "node"
args = ["<server-path>"]
env_vars = ["WF_HOME"]
```

Model choices come from `$WF_HOME/presets/models.toml`. Each dropdown shows the registry key and its provider model ID. A missing file uses the bundled registry silently. An invalid file shows a warning on the page and in `GET /api/models`. Saved model keys that have been removed stay visible in their slots so you can replace them.

Select **default** to edit the worker slots copied into new Codex sessions and used by T3 threads that have no settings file yet. A missing template opens with the harness defaults. The list uses the file’s modification time. Apply writes directly to `$WF_HOME/state/bridge/sessions/<id>.json` and preserves unrelated settings. The default template is also the live settings of session `panel-default`, which Antigravity app/IDE sessions use because they run no hooks; the page says so in Korean next to the template. Saving settings for session `panel-default` is rejected with 400 and a pointer to `/api/sessions/default`.
