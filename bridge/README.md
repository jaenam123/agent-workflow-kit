# Worker bridge

`pipeline_workers` runs bounded jobs through the user's logged-in Codex CLI. Install Node 22 or later, make `codex` available on PATH, and run `npm install` in the installed bridge directory. An optional backend runs read-only jobs through Claude Code.

## Register the bridge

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

## Configuration and scheduling

`WF_HOME` defaults to `~/.wf`. All bridge options are optional in `$WF_HOME/config.toml`. Registered names authorize their configured directories. The default `allowed_roots = []` disables unregistered absolute project paths. To enable them, list a parent folder containing your projects. Relative paths resolve against `WF_HOME`.

The bridge rejects a drive root, your home directory, and roots that contain or fall inside protected directories. These include `WF_HOME`, `~/.wf`, `~/.claude`, `~/.codex`, `~/.agents`, `~/.cargo`, `~/.rustup`, `~/scoop`, `~/.local/bin`, both Windows application-data directories (including the npm bin directory), and the user and all-users Startup folders. Both PowerShell profile folders are protected under Documents, the redirected Documents Known Folder and any localized Documents name under `~/OneDrive*/`. Write validation refreshes the Known Folder lookup after ten minutes. A fallback to `~/Documents` emits a warning on stderr and in the bridge scheduler log. The bridge checks existing links and junctions and applies the same protected-root checks to registered projects on write jobs.

```toml
[bridge]
backend = "codex"
allowed_roots = [] # To enable absolute project paths, use ["~/projects"].
allow_sensitive_files = false
claude_workers = false

[bridge.projects]
sample = "~/projects/sample"

```

Edit `$WF_HOME/presets/models.toml` to select model IDs. The `[gpt]` table defaults to the keys `high`, `mid` and `low`. The `[claude]` table defaults to `opus`, `sonnet` and `haiku`. Both tables accept additional keys. Each entry takes the form `key = "model-id"`. Submit a key in `worker_submit.model` or use it in a session slot. Jobs record the resolved ID in `effective.model`. The bridge picks up file edits on subsequent submissions and when scheduling queued jobs. A missing file selects the built-in defaults. An unreadable or invalid file also produces a warning. An unknown key produces an error listing valid choices.

Older sessions and submitters can still use `astra` for `high`, `sol` or `terra` for `mid`, and `luna` for `low`. Claude accepts `fable` for `opus`. An explicit registry key takes precedence over its historical meaning. Setting `[bridge.models]` replaces the GPT catalog for that bridge. Legacy pool counts can be configured with four {high, xhigh} entries in `bridge.pools.levels`. Profiles accept an optional `service_tier` of `fast` or `flex`. Set `bridge.codex_entry` for an explicit Codex JavaScript entry point and `bridge.windows_sandbox` to select `elevated` or `unelevated`.

Call `worker_settings` to read the worker panel before delegating. Pass the prompt's session ID when available, or call it with `{}`. It reads the named session, then `$WF_HOME/state/bridge/sessions/default.json`, then the harness's built-in settings. A malformed session or default file produces an error. The result includes the effective session key, source, mode and workflow, main model, validated slot lists, warnings and the compact CLI context block. `active_preset` records only the last applied preset name. It is null when the preset record is missing or unreadable.

Call `pipeline_info` to inspect projects and capacity. Pass the effective session key from `worker_settings` to `worker_submit`, including `"default"` for a desktop thread without a session ID. Submissions using `"default"` share the template's capacity and pick up settings page edits when queued jobs are scheduled. Session `panel-default` (matched case-insensitively and normalized to that spelling for caches and FIFOs) is an explicit live alias of the same template for hosts without hooks (Antigravity app/IDE): it is read at every drain and never copied, a missing template resolves to the built-in template (one `mid / high / auto` GPT slot), which is never cached as last good settings, and it is always a panel session, so jobs must pass `role` once its slots carry traits. The harness never writes `panel-default.json` and the panel rejects saving it. In T3 Code, `worker_settings`, `worker_submit`, and `pipeline_info` use the thread identified by `T3CODE_THREAD_ID` when `session` is omitted. An explicit session takes precedence. Outside T3 Code, omitting the submit session retains legacy unlimited scheduling with a warning. Matching slots queue in FIFO order by session, model and role. Overlapping declared write paths serialize across sessions. A repeated project/task ID with identical input returns the original job.

After upgrading to bridge 0.6.0, restart all connected bridge clients and the resident scheduler before submitting work. Scheduler protocol 3 rejects older peers. The `wf-harness` scheduler control commands also require a protocol 3 client. Existing saved jobs remain readable.

`worker_result` exposes the report, command evidence and artifact hashes in `$WF_HOME/state/bridge/<job-id>/` for orchestrator review. Run `npm run scheduler` for a resident scheduler that survives client disconnects.

## Read-only Claude workers

Set `claude_workers = true` under `[bridge]` in `$WF_HOME/config.toml`, restart the bridge and any resident scheduler, and make a logged-in `claude` executable available on the scheduler's PATH. Workers use your own Claude Code login. The bridge strips inherited `ANTHROPIC_*` variables, including your API key, along with `CLAUDE_CODE_*`, `CLAUDECODE` and `OTEL_*`. You are responsible for complying with your plan's terms.

Pass `family: "claude"` and `mode: "read-only"` to `worker_submit`. The default family is `"gpt"`. For example, a session with `"claude_slots": [{"model":"sonnet","effort":"high","trait":"review-main"}]` can take a Claude job with `role: "review-main"`. The bridge also accepts a `claude` slot array. Each family has its own queue capacity and trait matching. An empty Claude slot array pauses that family's jobs. Without a session, a Claude job uses its requested model or the `sonnet` key when available, then the first configured key.

The bridge sends the task on stdin and starts Claude with user settings, hooks and slash commands disabled, strict MCP configuration, and session persistence disabled. It refuses a project containing `.claude/settings.json`, `.claude/settings.local.json` or `.mcp.json` at submission and again before spawn. The `claude_workers_allow_project_settings = true` override is dangerous. A CLI version that ignores setting-source restrictions could load repository-controlled settings.

Put the optional backend settings in the top-level `[claude]` table of `$WF_HOME/config.toml` and restart the bridge and scheduler after changing them.

```toml
[claude]
claude_workers_allow_project_settings = false
claude_fetch_domains = []
# claude_max_budget_usd = 0.50
```

Claude gets Read, Grep and Glob. The bridge denies Read access to known credential directories, workflow state and dotenv files. Read can still reach other files your account can read. Only enable Claude workers for trusted repositories. Setting `network: true` grants WebSearch, whose queries can leak repository contents. WebFetch requires a configured domain, for example `claude_fetch_domains = ["docs.example.org"]`. The default list is empty. The optional `claude_max_budget_usd` sets a positive per-job dollar limit.

Claude jobs use the same deadlines, cancellation and sensitive-file audit as write jobs. The bridge retains the final CLI JSON in `events.jsonl` and records reported usage on the job. Permission denials block the job with `blocked_reason` set to `permission_denied`. Denied tool details appear in `report.unresolved_issues`. Claude slots use effort for matching only. Write mode and thread resume are available only for Codex jobs.

## Write scope and review

The CLI sandbox enforces the project boundary and gives workers OS-level write access beyond the individual paths in `allowed_files`. At submission and launch, the bridge checks declared and expected paths. They must be relative and free of `..`. By default it rejects the `.claude`, `.codex`, `.agents`, `.git`, `.github`, `.vscode`, `.idea`, `.cargo`, `.husky`, `.yarn`, `.devcontainer`, `.cursor` and `.gemini` trees. Protected filenames include `.mcp.json`, `CLAUDE.md`, `AGENTS.md`, `CLAUDE.local.md`, `.envrc`, `.npmrc`, `.yarnrc`, `.yarnrc.yml`, `.gitmodules`, `.gitattributes`, `.windsurfrules`, `GEMINI.md` and `.pre-commit-config.yaml`. These names match at any depth, ignoring case. Enabling `[bridge] allow_sensitive_files = true` in the trusted scheduler configuration allows jobs to explicitly name these paths. Changes can affect code that runs outside the worker sandbox.

The post-job audit compares SHA-256 snapshots, including undeclared sensitive files. Git coverage includes `config`, `config.worktree`, `HEAD`, `hooks/**`, `info/**`, `worktrees/*/config`, and config files and hooks under nested submodule paths in `modules/`. Discovery skips ordinary `node_modules/` and `target/` trees. Inside sensitive directories those names remain in scope. Changes to ordinary `Cargo.toml`, `build.rs`, `package.json`, `Makefile` and `conftest.py` appear in `review_hint_files`.

Results preserve `execution_status`. A confirmed sensitive change reports `changed`. Missing coverage without a confirmed change reports `incomplete`, with the reason in `sensitive_review_warning`. Both outcomes block completion and automatic recovery. See `sensitive_changes` for paths and `sensitive_change_details` for additions, modifications and removals. An absence in a partial snapshot is labelled `possibly_added` or `possibly_removed`. Oversize files, unreadable files and links retain comparable metadata, error codes or target fingerprints. Each sensitive category has its own budget of 2,000 files, 50 MiB and 100,000 entries. Review hints are hashed last with a separate budget.

Sensitive blocks record `recovery_skipped: "sensitive_review"`. For existing recovery chains, child results include `parent_sensitive_audits` and incorporate known parent findings in the final review status. The harness also lists those findings in the final `wait-jobs` summary.

The audit detects changes after the worker exits and cannot prevent a write. A surviving grandchild process could write later. The first `worker_result` read at least 60 seconds after the job ends rechecks a stale exit audit and retains both observations. Writes after that check and changes reverted between snapshots can escape detection. Windows alternate data streams are not hashed. Concurrent edits can appear in multiple jobs' results.

The scheduler compares declared paths lexically when serializing overlapping writes. Junctions or Windows 8.3 aliases within one project can make different paths refer to the same file. The bridge rechecks the physical working directory immediately before spawn, but another process can still replace it between that check and process creation.
