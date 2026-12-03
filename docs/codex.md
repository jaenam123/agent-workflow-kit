# Codex에서 워커 사용하기

Codex CLI에서는 프롬프트 훅이 `Worker settings (this session)` 블록을 전달합니다. Codex 데스크톱 앱은 사용자 훅을 실행하지 않으므로 연결된 `pipeline_workers`의 읽기 전용 MCP 도구 `worker_settings`로 같은 형식의 블록을 읽습니다. 데스크톱 앱에서는 `Stop` 훅의 유휴 핸드오프 메모 작성과 `SessionStart` 훅의 메모 전달도 작동하지 않습니다.

## 설치와 훅 신뢰

스킬을 Codex 마켓플레이스로 설치하려면 [플러그인 설치 안내](plugins.md#codex)를 따릅니다. 이 경우 런타임 설치 시 `wf install --tool codex --content plugin`을 사용합니다.

저장소 루트에서 다음 명령을 실행합니다. `wf install`은 Codex 규칙, 워커 패널 스킬, 에이전트와 범용 모드·프리셋을 설치합니다. 기본 에이전트 경로는 `~/.codex/agents/`이고 스킬 경로는 `~/.agents/skills/`입니다. `CODEX_HOME`을 지정하면 Codex 설정과 에이전트 위치가 바뀝니다.

```powershell
cargo build --release -p wf -p wf-harness -p worker-panel-web
.\target\release\wf.exe build
.\target\release\wf.exe install --target codex
```

1. `wf-harness.exe`와 `worker-panel-web.exe`를 워크플로 홈의 `bin`에 두고 Codex를 시작할 셸의 `PATH`에 이 폴더를 추가합니다. 워크플로 홈의 기본값은 `~/.wf`입니다. 다른 위치를 쓰면 훅, 패널, 브리지가 같은 `WF_HOME`을 받도록 설정하고 그 위치에 범용 모드와 프리셋을 준비합니다.
2. `dist/codex/hooks.json`의 세 이벤트를 Codex 설정 폴더(기본 `%USERPROFILE%\.codex`)의 `hooks.json`에 직접 병합합니다. 같은 이벤트에 기존 훅이 있으면 그 배열에 새 항목을 추가합니다. 생성된 명령에는 모두 `--host codex`가 붙습니다.
3. Codex를 다시 열고 `/hooks`에서 실행 파일과 명령을 확인한 뒤 신뢰합니다. 명령을 변경하면 다시 신뢰합니다.

## 브리지 연결

브리지는 Node.js 22 이상과 로그인된 워커 CLI를 사용합니다. 저장소의 `bridge/`를 워크플로 홈의 `bridge/`에 배치하고 그 폴더에서 `npm ci`로 의존성을 설치합니다. `dist/codex/config.toml`의 `[mcp_servers.pipeline_workers]` 항목을 Codex 설정 폴더의 `config.toml`에 직접 병합합니다. 이후 버전의 설치기가 훅과 MCP 등록 병합을 자동화할 예정입니다.

`<WF_HOME>`은 워크플로 홈의 절대경로로 바꿔야 하는 자리표시자입니다. 기본 서버 파일은 `%USERPROFILE%\.wf\bridge\src\server.mjs`입니다. 아래 PowerShell 명령이 출력한 전체 경로를 `args`의 `<WF_HOME>/bridge/src/server.mjs` 대신 넣습니다. 생성된 `env_vars` 항목은 Codex 환경에 설정된 `WF_HOME`을 브리지에 전달합니다.

```powershell
$wfRoot = if ($env:WF_HOME) { $env:WF_HOME } else { Join-Path $env:USERPROFILE '.wf' }
(Resolve-Path (Join-Path $wfRoot 'bridge/src/server.mjs')).Path.Replace('\', '/')
```

워크플로 홈의 `config.toml`에서 `[bridge.projects]`에 작업할 프로젝트 이름과 경로를 등록합니다. Codex를 다시 시작한 뒤 `/mcp`에서 `pipeline_workers`를 확인하고 `pipeline_info`로 등록된 프로젝트를 확인합니다.

## 워커 설정과 세션 ID

`worker-panel-web serve`를 실행하고 기본 주소 `http://127.0.0.1:8765`를 엽니다. 인증 토큰 위치는 `worker-panel-web token-path`로 확인합니다. 설정 페이지에서 기본 워커 자리를 저장하면 `$WF_HOME/state/bridge/sessions/default.json`이 새 세션의 템플릿이 됩니다.

CLI에서 처음 프롬프트를 보내면 훅이 Codex가 전달한 세션 ID로 같은 폴더의 `<session_id>.json`을 만듭니다. 템플릿이 없으면 메인 `high`, Claude 자리 0개, GPT 자리 1개(`mid / high / auto`)로 시작합니다. 기존 CLI 세션은 자기 파일을 계속 읽습니다.

CLI 블록은 첫 프롬프트에 전달됩니다. 세션 JSON이나 `$WF_HOME/presets/models.toml`의 내용이 바뀌거나 세션이 재개·압축·초기화되면 다음 프롬프트에 다시 전달됩니다.

워커에 위임하기 전에 `worker_settings`를 호출합니다. 프롬프트에 세션 ID가 있으면 `{"session":"<세션 ID>"}`, 없으면 `{}`를 전달합니다. 브리지는 해당 세션 파일, 설정 페이지에서 편집하는 `default.json`, 내장 기본값 순으로 읽습니다. 반환된 `session`을 `worker_submit`에 넣고 `role`에 필요한 특성을 지정합니다. ID가 없는 앱 스레드는 모두 `session: "default"`로 제출하며 기본 자리를 공유합니다. 설정 페이지에서 기본 자리를 바꾸면 다음 조회와 대기 중인 기본 세션 작업에 반영됩니다. `pipeline_info`에도 같은 키를 전달해 자리 수와 가용 모델을 확인할 수 있습니다.

기존 클라이언트가 `worker_submit`에서 `session`을 생략하면 경고가 반환되며 세션별 동시 실행 제한 없이 작업을 예약합니다. `worker_settings`의 `active_preset`은 마지막으로 적용한 프리셋 이름입니다.

브리지 0.6.0으로 업그레이드한 뒤에는 작업을 제출하기 전에 연결된 모든 브리지 클라이언트와 상주 스케줄러를 재시작하세요. 스케줄러 프로토콜 3은 이전 프로토콜 연결을 거부하므로 `wf-harness`의 스케줄러 제어 명령도 프로토콜 3을 지원하는 버전이 필요합니다. 기존에 저장된 작업은 계속 읽을 수 있습니다.

- Codex 서브에이전트는 `architect`(설계), `researcher`(조사), `reviewer`(검토), `critic`(반박)입니다. 역할 정의는 `~/.codex/agents/<role>.toml`에 설치됩니다.
- 브리지 워커는 요청한 특성, 같은 계열의 특성, `auto` 순으로 자리를 찾습니다. 적합한 자리가 없으면 사용자에게 추가를 요청합니다. 구현 결과는 다른 자리가 검토합니다.
- Claude 워커는 선택 기능입니다. 읽기 전용 작업을 맡기려면 Claude CLI 로그인, 세션의 Claude 자리, 워크플로 홈의 `config.toml`에 `[bridge]` 아래 `claude_workers = true`가 필요합니다. 제출할 때 `family`를 `claude`로 지정합니다.

## 문제 해결

| 증상 | 확인할 곳 |
|---|---|
| CLI의 첫 프롬프트에서 블록이 전달되지 않음 | `Get-Command wf-harness.exe`, `/hooks`의 신뢰 상태, `hook prompt --host codex` 등록을 확인합니다. `WF_WORKER` 또는 `CODEX_PIPELINE_WORKER`가 켜진 워커 세션은 훅을 건너뜁니다. |
| 다음 프롬프트에 블록이 없음 | 같은 세션에서 설정이 그대로면 정상입니다. 세션 JSON 구문 오류는 `$WF_HOME/state/harness/harness.log`와 훅의 표준 오류에서 확인합니다. 모델 TOML이 잘못되면 블록에 경고가 표시되고 기본 모델 목록이 적용됩니다. |
| 브리지가 연결되지 않음 | Codex가 실행되는 환경에서 `node --version`과 서버의 절대경로, 설치된 의존성, `/mcp`의 상태를 확인합니다. |
| 작업이 대기하거나 자리가 맞지 않음 | `pipeline_info`에 블록의 세션 키를 넣어 모델·특성과 자리 수, 경고를 확인합니다. 이미 세션 파일이 있는 CLI에서는 기본 템플릿 수정이 새 세션에 적용됩니다. |
