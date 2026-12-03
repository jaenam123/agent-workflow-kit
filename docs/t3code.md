# Using the kit in T3 Code

[T3 Code](https://github.com/pingdotgg/t3code) is a desktop app that runs Claude Code, Codex and Antigravity (Gemini) as agents. It has no plugin API, but it does three things the kit builds on:

- It loads Claude, Codex and Antigravity configuration from their profile directories.
- It has a built-in browser panel that agents can open (`preview_open`).
- It tells each agent which thread it runs in (`T3CODE_THREAD_ID`).

## Install

The quickest way is to paste the repository link into a T3 thread and ask the agent to install it; see the [README](../README.md#install-from-a-t3-thread). By hand:

```powershell
.\install.ps1 -Repo <owner>/<repo> -Version latest   # latest release of this repository
.\install.ps1 -FromSource                                          # from a source checkout
```

With no `-Tool`, the installer uses `-Tool t3`. Preview with `-DryRun`. Then quit T3 Code and start it again from **T3 Code (Workflow Kit)** in the Start menu.

| Piece | Where | Notes |
|---|---|---|
| Rules, skills, role agents, hooks, `pipeline_workers` MCP for Claude | The kit's private Claude profile, `%USERPROFILE%\.claude-t3`, recorded in the manifest | Run the install with `CLAUDE_CONFIG_DIR` unset so wf selects and records it. Your normal `~/.claude` is not touched. |
| **T3 Code (Workflow Kit)** Start-menu entry | Current user's Start menu | Runs `wf t3 launch`. Skip it with `-NoT3Shortcut`. |
| Gemini support (`-Tool t3-antigravity`) | Rules and skills under `~/.gemini`; hooks and MCP in T3's private Antigravity profile | Added by `-Tool t3` when that profile exists. T3 creates it the first time you open a Gemini thread; then rerun with `-Tool t3-antigravity`. `wf t3 locate-antigravity` prints the profile without writing anything. |
| **Worker panel** project action | `%T3CODE_HOME%\userdata\settings.json` (default `%USERPROFILE%\.t3`), key `defaultProjectScripts`, id `wf-worker-panel` | Shows up in every project without its own action list and opens the panel in a separate window. |
| Privacy switches | `HKCU\Environment` and the private Claude profile | See [SECURITY/PRIVACY](../README.md#securityprivacy) and [privacy.md](privacy.md). |
| Runtime | `%USERPROFILE%\.wf` | Binaries, bridge, presets, per-thread settings. |

Codex threads are optional: add `-Tool codex` to install the rules, hooks and MCP server into `~/.codex`. Then open `/hooks` in a Codex thread and trust the new hooks.

### Why T3 has to start through `wf t3 launch`

T3's Claude driver loads user-level settings (hooks, skills, MCP, agents) from the Claude profile of the process that started T3. A T3 started from its own Start-menu entry uses `~/.claude` and does not see the kit's private profile. `wf t3 launch` (and the **T3 Code (Workflow Kit)** entry) starts T3 with `CLAUDE_CONFIG_DIR` pointing at the kit's Claude profile (`~/.claude-t3`, or the directory you installed into, which the entry passes with `--claude-config-dir`), removes session variables a parent Claude or worker process would otherwise leak into T3, and sets the privacy switches for that process tree. It refuses to start while T3 is already running; quit T3 first.

Do not give T3's Claude provider instance a custom home directory (`homePath`). With one set, T3 stops loading the profile's user settings.

## Per-thread worker settings

T3 Code sets `T3CODE_THREAD_ID` for every agent process. The kit turns it into a session id `t3-<thread id>` (long or unusual ids are hashed) and keeps the thread's settings in `%USERPROFILE%\.wf\state\bridge\sessions\t3-<id>.json`. The first hook run in a thread copies the panel's default template (shown in the panel as **default · 새 T3 스레드 기본값**).

- The hooks add a **Worker settings (this session)** block at session start, and again when the settings change or a new agent session starts in the thread.
- `pipeline_workers` tools (`worker_settings`, `worker_submit`, `pipeline_info`) use the thread's session when the agent omits `session`.
- The thread's main model is whatever you pick in T3's model picker. The kit does not change it; the block says so instead of naming a panel model.
- Workers are Codex (GPT) and, if enabled in the bridge, read-only Claude workers. There are no Gemini workers; Gemini can only be a thread's main agent.
- Idle handoff notes are off in T3 threads. Nested `claude -p` runs started from a thread do not run the kit's hooks.

## Opening the panel inside T3 Code

Type `$worker-panel` in the composer (Claude or Gemini thread). The agent runs

```powershell
& "$env:USERPROFILE\.wf\bin\worker-panel-web.exe" open --t3-thread --print-url --no-browser
```

and opens the printed one-time link with T3's `preview_open` tool. The panel appears in the thread's browser panel with that thread selected. The link works once, only on this PC, and expires after 60 seconds. Thread rows show T3's thread titles, read-only from T3's local database; archived and deleted threads are hidden.

The panel also has per-preset recommended models and an **AI 사용량** view that reads remaining usage from T3, Codex and Claude local caches. It sends nothing over the network.

## Uninstall

```powershell
.\install.ps1 -Uninstall                 # everything the installer recorded
wf uninstall --tool t3code               # only the T3 settings action, the Start-menu entry and the privacy values
wf uninstall --tool t3-antigravity       # only Gemini support
```

## Known limits

- Windows only.
- `wf uninstall --tool t3code` keeps the rules, skills, hooks and MCP entries in the kit's Claude profile; `.\install.ps1 -Uninstall` removes everything the installer recorded.
- The Start-menu entry refuses to start T3 while T3 is already running, and its console window closes at once. Quit T3 first.
- Every T3 install recreates the Start-menu entry unless you pass `-NoT3Shortcut` again.
- T3 Code is in beta. The settings key (`defaultProjectScripts`), the terminal shell order, the Antigravity profile layout and `T3CODE_THREAD_ID` were read from the T3 Code 0.1.13 app bundle. A later T3 release may change them.
- The panel action runs in T3's integrated terminal, which is PowerShell by default. With Git Bash as T3's terminal, use `$worker-panel` instead.
- Installing from inside a running T3: T3 can save its own settings file while the installer adds the panel action. If `wf doctor` reports the T3 layer as modified or missing, rerun the installer with T3 closed.
- Start-menu entries are written with WScript.Shell, which goes through the system ANSI code page. A user-profile or install path with characters outside that code page (for example a Korean user name on an English Windows) makes the entry fail. The install then finishes with exit code 3 and no entry; start T3 with `wf t3 launch` instead.
- Not yet checked in a live T3 Codex thread: whether Codex passes `T3CODE_THREAD_ID` to hook processes. If it does not, Codex threads get no settings block, though the bridge tools still pick the thread's session.
- The hooks keep one small state file per agent session under `%USERPROFILE%\.wf\state\harness\sessions`. Nothing prunes them yet.
