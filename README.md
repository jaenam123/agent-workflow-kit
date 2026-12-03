# Agent Workflow Kit for T3 Code

## 한국어 소개

**T3 Code에서 여러 AI 에이전트를 한 팀처럼 부리는 워크플로 키트입니다.** 스레드의 메인 에이전트(Claude 또는 Gemini)가 작업을 나누고 진행을 관리하며, 결과를 검증해 하나로 합칩니다. 실제 구현·조사·검토는 Claude 서브에이전트와 Codex 워커가 나눠 맡습니다.

어떻게 일하나:

- **역할 분담**: 설계(architect), 조사(researcher), 검토(reviewer), 반박(critic) 역할 에이전트와 구현을 맡는 Codex 워커가 있습니다. 같은 사람이 만든 결과를 혼자 검토하지 않도록, 구현한 자리와 다른 자리가 공격적으로 검토합니다.
- **워커 패널**: 스레드마다 워커 자리 수, 모델, 추론 수준, 특성(구현 메인·서브, 검토 메인·서브, 조사, 토의 공격·방어, 자동)을 정합니다. 메인 에이전트는 이 설정대로 일을 배분합니다.
- **기본 절차**:
  - 토의: 안 제시 → 공격 → 방어 → 판정, 최대 3라운드입니다.
  - 조사: 출처를 단 조사를 다른 자리가 교차 확인합니다.
  - 검토: 두 자리가 서로의 결과를 보지 않고 따로 검토한 뒤 합칩니다.
  - 구현: 구현과 검토를 분리합니다.
- **안전장치**: 데이터·인증·배포·보안 경계를 건드리는 변경은 별도 검토 관문을 거칩니다. 같은 실패가 반복되면 멈추고 보고하는 반복 상한, 진행률 보고 규칙, 토큰 절약 규칙도 들어 있습니다.
- **세션 하네스**: 워커가 끝날 때까지 폴링 없이 기다리고, 오래 입력이 없으면 인수인계 문서를 남깁니다.
- **범용 모드**: 모든 작업에 공통 규칙을 적용합니다. `worker-panel` 스킬로 현재 스레드의 워커 설정을 엽니다.

설치는 T3 스레드에 이 저장소 링크를 붙여 넣고 "설치해 줘"라고 하면 됩니다. 끝나면 T3를 완전히 종료하고, 시작 메뉴의 **T3 Code (Workflow Kit)**으로 다시 실행해 새 스레드를 여세요. Windows 전용입니다. 자세한 한국어 안내는 [docs/install.ko.md](docs/install.ko.md)와 [docs/workflows.md](docs/workflows.md)에 있습니다.

---

Rules, role agents, a session harness and a worker panel for **[T3 Code](https://github.com/pingdotgg/t3code)**. The thread's main agent (Claude or Gemini) orchestrates; Claude subagents and Codex workers do the delegated work, and each thread keeps its own worker settings. Windows only.

> Status: pre-release. Interfaces and file layout may still change. License: [MIT](LICENSE).

한국어 안내: [docs/install.ko.md](docs/install.ko.md)

## Install from a T3 thread

Paste this repository's link into a T3 Code thread and ask the agent to install it, for example:

> Install this: <link to this repository>

The agent follows [For agents: installing this kit](#for-agents-installing-this-kit) below. When it is done:

1. Quit T3 Code completely.
2. Start **T3 Code (Workflow Kit)** from the Start menu. It runs `wf t3 launch`, which starts T3 with the kit's private Claude profile and the privacy switches.
3. Open a new thread. The first prompt receives a **Worker settings (this session)** block. Type `$worker-panel` to open the worker panel in T3's browser panel.

Requirements: Windows 10 or 11, T3 Code 0.1.13 or newer, Node.js 22 or newer, and an account for each model you use. A private repository also needs [GitHub CLI](https://cli.github.com/) signed in to an account with access.

## For agents: installing this kit

If the user also gave you an extension pack (a zip named `agent-workflow-kit-full-*.zip` or a Google Drive link to one), follow [docs/agents/pack-install.md](docs/agents/pack-install.md) instead.

Do this only when the user asked you to install the kit. Run in PowerShell. Report the dry-run summary, any leftovers (exit code 3) and the final `wf doctor` result to the user.

```powershell
$repo = '<owner>/<repo>'   # from the GitHub link the user gave you
if ($repo -cnotmatch '^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$') { throw 'Set $repo to owner/name.' }
$dir = Join-Path ([IO.Path]::GetTempPath()) ('awk-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $dir
# A private repository needs gh signed in to github.com; a public one also works without gh.
$useGh = [bool](Get-Command gh -ErrorAction SilentlyContinue)
if ($useGh) { gh auth status --hostname github.com *> $null; $useGh = $LASTEXITCODE -eq 0 }
$base = "https://github.com/$repo/releases/latest/download"
if ($useGh) {
    gh release download --repo $repo --pattern 'agent-workflow-kit-*-windows-x64.zip' --pattern SHA256SUMS --dir $dir
    if ($LASTEXITCODE -ne 0) { throw 'gh release download failed.' }
} else {
    Invoke-WebRequest -UseBasicParsing "$base/SHA256SUMS" -OutFile "$dir\SHA256SUMS"
}
$hash, $name = (Get-Content "$dir\SHA256SUMS" -TotalCount 1) -split '\s+'
$name = $name.TrimStart('*')
if ($name -cnotmatch '^agent-workflow-kit-v[A-Za-z0-9._+-]*-windows-x64\.zip$') { throw "Unexpected asset name: $name" }
if (!$useGh) { Invoke-WebRequest -UseBasicParsing "$base/$name" -OutFile "$dir\$name" }
if ((Get-FileHash -Algorithm SHA256 -LiteralPath "$dir\$name").Hash -ne $hash) { throw "SHA-256 mismatch for $name." }
Expand-Archive -LiteralPath "$dir\$name" -DestinationPath "$dir\kit"
$installer = Join-Path $dir 'kit\install.ps1'
powershell -NoProfile -ExecutionPolicy Bypass -File $installer -DryRun
if ($LASTEXITCODE -notin 0,3) { throw "Dry run failed with exit code $LASTEXITCODE." }
powershell -NoProfile -ExecutionPolicy Bypass -File $installer
$code = $LASTEXITCODE
if ($code -notin 0,3) { throw "Install failed with exit code $code." }
$wfHome = if ($env:WF_HOME) { $env:WF_HOME } else { Join-Path $env:USERPROFILE '.wf' }
& (Join-Path $wfHome 'bin\wf.exe') doctor
"install exit code: $code"
```

- With no `-Tool`, the installer sets up the T3 layer, the kit's private Claude profile (`~/.claude-t3`) and the **T3 Code (Workflow Kit)** Start-menu entry. It also adds Gemini support when T3's Antigravity (Gemini) profile exists; otherwise it says how to add it later.
- Exit code 3 means the install finished but left an item alone, for example a file the user edited or a Start-menu entry it could not create. Show the listed items to the user.
- The new hooks, skills and MCP server load only in a T3 started from **T3 Code (Workflow Kit)** (or `wf t3 launch`). Tell the user to quit T3 and start it from that entry; the current thread cannot pick them up.
- T3 may write its own settings file while the installer adds the panel action. If `wf doctor` reports the T3 layer as modified or missing, rerun the installer once T3 is closed.

## Manual install

From a release (the archive is checked against `SHA256SUMS` before extraction):

```powershell
.\install.ps1 -Repo <owner>/<repo> -Version latest
```

From a source checkout (needs the Rust toolchain and Git):

```powershell
.\install.ps1 -FromSource -DryRun
.\install.ps1 -FromSource
```

Useful options: `-Tool t3|t3code|t3-antigravity|codex` (default `t3`), `-NoT3Shortcut`, `-Preset <name>`, `-DryRun`, `-Uninstall`. Add `-Tool codex` to also use the kit in T3's Codex threads. If PowerShell blocks scripts, run `powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 ...`. Details: [docs/t3code.md](docs/t3code.md) and [installer/README.md](installer/README.md).

## What you get

- **Rules for both hosts** from one source in `core/`: language and code policy, orchestration and roles, default procedures (debate, research, review, implementation), progress reporting and loop limits, token saving, a high-risk change gate, context and handoff rules. `wf build` renders them into a `CLAUDE.md` block and an `AGENTS.md` block.
- **General mode** uses the common rules for every task. Its `worker-panel` skill opens worker settings for the current thread. [Workflow guide](docs/workflows.md)
- **Role agents** for both hosts: architect, researcher, reviewer, critic.
- **Session harness** (`wf-harness`):
  - session hooks
  - an idle watcher that writes a handoff note without calling a model
  - `wait-jobs`, so a session sleeps until a worker finishes instead of polling
  - a worker watchdog
- **Worker bridge** (`bridge/`): an MCP server `pipeline_workers` that runs Codex workers. It can also run optional read-only Claude workers. Write scopes, sensitive-file audits and review gates are enforced.
- **Worker panel**: a Claude Code mod (`plugins/claude-worker-panel`) plus a local web panel (`worker-panel-web`). Use them to set slots, models and traits per session and apply presets.
- **Presets** in `core/presets`: `full`, `standard`, `lite`, `solo-claude` and `solo-gpt` for smaller subscriptions. A shared model registry lives in `presets/models.toml`.

## Uninstall

```powershell
.\install.ps1 -Uninstall
```

Uninstall removes only what the installer recorded, including the Start-menu entry and the T3 settings it added. Items you edited since are left alone and reported (exit code 3).

## SECURITY/PRIVACY

`wf install --tool t3code` adds two Windows user environment values under `HKCU\Environment`. They cover T3's own analytics on any launch, including the Start menu. `T3CODE_TELEMETRY_ENABLED=false` disables product analytics and `T3CODE_OTEL_SDK_DISABLED=1` disables relay tracing. The installer sends a best-effort Windows environment change notification. Restart T3 completely to pick up the changes.

Run the T3 install with `CLAUDE_CONFIG_DIR` unset to let wf select and record `~/.claude-t3`. In that profile's `settings.json`, the installer adds missing `DISABLE_TELEMETRY`, `DISABLE_ERROR_REPORTING`, `DISABLE_FEEDBACK_COMMAND` and `CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY` values as the string `"1"` under `env`. Disabling Claude telemetry also disables feature-flag fetching. A Start-menu launch of T3 does not set `CLAUDE_CONFIG_DIR`. These four profile settings apply only when T3 runs Claude with the recorded profile. Whether T3 selects it on its own is unverified. Use `wf t3 launch` to select it reliably.

`wf t3 launch` sets all six switches plus `DO_NOT_TRACK=1` and `OTEL_SDK_DISABLED=true` in the launched process and its descendants. The two generic switches are process-local. The bridge shortens home paths in `pipeline_info` and `worker_settings`. Workers accept both home-relative and absolute project paths. `worker_result` and its evidence may contain absolute paths.

Run `wf doctor` to inspect the switches, agent feedback mode and T3 Connect markers. To revert the installed values, run `wf uninstall --tool t3code`, quit T3 and restart it normally. The manifest records added values. Uninstall retains pre-existing values and user edits. To opt out of an individual switch, delete its entry from the private profile or the Windows user environment and launch T3 normally.

**Remaining traffic.** Model requests still go to the selected provider. T3 agent feedback defaults to `off`; check the setting if you previously enabled it. T3 Connect can publish thread titles and activity. Review **Settings → Connections → publish agent activity** in T3. GitHub update checks have no known off switch. Codex workers have their own privacy settings. The supplied audit covered the T3 Code 0.1.13 bundle. The Electron main process, including its updater and crash reporter, remains unverified. The community claim about T3's data collection is also unverified. [한국어 안내 및 설정별 출처](docs/privacy.md)

## Documentation

- [Using the kit in T3 Code](docs/t3code.md)
- [General mode and the worker-panel skill](docs/workflows.md)
- [CLI: build, install, uninstall, doctor](docs/README.md)
- [Security notes and known limits](docs/security.md) · [Privacy settings (한국어)](docs/privacy.md)
- [Harness](crates/wf-harness/README.md) · [Bridge](bridge/README.md) · [Installer](installer/README.md)
- [Content conventions for `core/`](docs/content-conventions.md)

The code still supports the standalone Claude Code and Codex CLIs ([docs/codex.md](docs/codex.md), [docs/plugins.md](docs/plugins.md)), but this distribution documents and tests T3 Code only.

## Development

```powershell
cargo test --workspace
cargo run -p wf -- build
cargo run -p wf -- plugins --check
cargo run -p wf -- install --tool t3code --dry-run
```

Edit content in `core/` only. `dist/` is generated. `marketplace/` and the two marketplace indexes are generated by `wf plugins` and checked in CI.
