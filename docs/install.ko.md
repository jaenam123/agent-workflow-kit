# 설치 안내 (Windows, T3 Code)

이 키트는 [T3 Code](https://github.com/pingdotgg/t3code)에서 스레드의 메인 에이전트(Claude 또는 Gemini)가 Claude 서브에이전트와 Codex 워커에게 일을 나눠 맡기도록 필요한 것을 한 번에 설치합니다. 설치되는 것은 공통 규칙, 역할 에이전트, 워크플로 스킬, 세션 하네스, 워커 브리지, 워커 패널입니다. 현재는 Windows만 지원합니다.

## 준비물

- Windows 10/11, PowerShell 5.1 이상
- T3 Code 0.1.13 이상
- Node.js 22 이상: 워커 브리지에 필요합니다. 없으면 설치는 진행되지만 브리지 의존성 설치를 건너뜁니다.
- 비공개 저장소에서 받을 때: 접근 권한이 있는 계정으로 로그인한 [GitHub CLI](https://cli.github.com/)(`gh`)
- Rust 툴체인과 Git은 소스에서 빌드할 때(`-FromSource`)만 필요합니다.

## 1. T3 스레드에서 링크로 설치 (권장)

T3 Code 스레드에 저장소 링크를 붙여 넣고 설치를 부탁합니다.

> 이거 설치해 줘: <이 저장소 링크>

에이전트는 README의 [For agents: installing this kit](../README.md#for-agents-installing-this-kit) 절차대로 다음을 실행합니다.

1. 최신 릴리스를 받습니다. github.com에 로그인된 `gh`가 있으면 `gh`로, 없으면 공개 다운로드 주소로 받습니다(비공개 저장소는 `gh` 로그인이 필요합니다).
2. `SHA256SUMS`로 압축 파일을 검증합니다.
3. `-DryRun`으로 바뀔 내용을 보여 줍니다.
4. 설치하고 `wf doctor`로 확인합니다. 종료 코드 3은 설치는 끝났지만 그대로 둔 항목(사용자가 고친 파일, 만들지 못한 시작 메뉴 항목 등)이 있다는 뜻입니다.

설치가 끝나면:

1. T3 Code를 완전히 종료합니다.
2. 시작 메뉴의 **T3 Code (Workflow Kit)** 로 T3를 다시 엽니다.
3. 새 스레드를 엽니다. 첫 프롬프트에 **Worker settings (this session)** 블록이 붙고, `$worker-panel`을 입력하면 오른쪽 브라우저 패널에 그 스레드의 워커 패널이 열립니다.

## 2. 직접 설치

```powershell
.\install.ps1 -Repo <owner>/<repo> -Version latest   # 최신 릴리스, <owner>/<repo>는 이 저장소
.\install.ps1 -FromSource -DryRun                                  # 소스에서, 먼저 미리 보기
.\install.ps1 -FromSource
```

실행 정책 때문에 스크립트가 차단되면 `powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 ...`로 실행하세요. 이 옵션은 그 PowerShell 프로세스에만 적용됩니다. 릴리스 압축 파일은 `SHA256SUMS`와 대조한 뒤에만 풉니다.

## 무엇이 설치되나

`-Tool`을 생략하면 `-Tool t3`로 설치합니다.

- **T3 전용 Claude 프로필** `%USERPROFILE%\.claude-t3`: 규칙, 스킬, 역할 에이전트, 훅, `pipeline_workers` MCP를 여기에 설치합니다. 평소의 `~/.claude`(Claude 데스크톱·CLI)는 건드리지 않습니다. 설치할 때 `CLAUDE_CONFIG_DIR`가 설정되어 있지 않아야 이 경로를 고르고 기록합니다.
- **시작 메뉴 "T3 Code (Workflow Kit)"**: `wf t3 launch`를 실행합니다. 이 실행 방식이어야 T3가 위 프로필을 읽습니다(`CLAUDE_CONFIG_DIR`로 다른 폴더에 설치했다면 그 경로를 `--claude-config-dir`로 넘깁니다). 일반 T3 시작 메뉴로 열면 킷이 로드되지 않습니다. 만들지 않으려면 `-NoT3Shortcut`을 씁니다. 다음 설치 때도 다시 붙여야 합니다.
- **Gemini 메인 지원**: T3의 Antigravity(Gemini) 프로필이 있으면 함께 설치합니다. 프로필은 T3에서 Gemini 스레드를 한 번 열어야 생깁니다. 나중에 추가하려면 `-Tool t3-antigravity`로 다시 실행합니다. Gemini는 스레드의 메인으로만 쓰고, Gemini 워커는 없습니다.
- **Worker panel 프로젝트 액션**: T3 설정 파일 `%T3CODE_HOME%\userdata\settings.json`에 추가합니다. `T3CODE_HOME`을 따로 정하지 않았다면 `%USERPROFILE%\.t3` 아래입니다.
- **개인정보 설정**: T3 원격 측정 끄기 등입니다. [privacy.md](privacy.md)를 보세요.
- **런타임**: `%USERPROFILE%\.wf`. 실행 파일, 브리지, 프리셋, 스레드별 설정이 들어갑니다.

T3의 Codex 스레드에서도 쓰려면 `-Tool codex`를 한 번 더 실행합니다. 그다음 Codex 스레드에서 `/hooks`를 열고 새 훅을 신뢰(trust)합니다.

워커 설정은 스레드마다 따로 저장됩니다(`t3-<스레드 ID>`). 새 스레드는 패널의 **default · 새 T3 스레드 기본값**을 복사해 시작합니다. 메인 모델은 T3의 모델 선택기에서 고릅니다.

T3에서 Claude 공급자에 별도 홈 폴더(`homePath`)를 지정하면 프로필의 사용자 설정을 읽지 않습니다. 그 칸은 비워 두세요.

## 자주 쓰는 옵션

| 옵션 | 뜻 |
|---|---|
| `-Tool t3\|t3code\|t3-antigravity\|codex` | 설치 대상입니다. 기본값 `t3`는 T3 연동, T3 전용 Claude 프로필, 시작 메뉴 항목을 설치하고, 가능하면 Gemini 지원도 함께 설치합니다. |
| `-NoT3Shortcut` | 시작 메뉴 **T3 Code (Workflow Kit)** 를 만들지 않거나, 이미 만든 것을 제거합니다. |
| `-Preset <이름>` | `full`, `standard`, `lite`, `solo-claude`, `solo-gpt` 중 하나입니다. 생략하면 재설치 때 기존 프리셋을 유지합니다. 첫 설치의 기본값은 `standard`입니다. |
| `-DryRun` | 아무것도 바꾸지 않고, 바뀔 내용만 보여 줍니다. |
| `-Uninstall` | 제거합니다. |

구독 등급에 맞는 프리셋 고르기:

- 두 서비스 모두 넉넉하면 `full` 또는 `standard`
- 사용량이 적으면 `lite`
- 한쪽만 쓰면 `solo-claude` 또는 `solo-gpt`

`full` 프리셋만 자동 압축 기준(700,000 토큰)을 지정합니다. 다른 프리셋으로 바꾸면 그 값은 적용되지 않습니다.

## 설치 후 할 일

1. T3 Code를 종료하고 **T3 Code (Workflow Kit)** 로 다시 엽니다.
2. `wf doctor`로 바이너리, 브리지, 훅, MCP, T3 연동, 프리셋, 개인정보 설정 상태를 확인합니다.
3. 새 스레드에서 `$worker-panel`로 패널을 엽니다. 프로젝트 액션 **Worker panel**은 같은 패널을 별도 창으로 엽니다.

## 제거

```powershell
.\install.ps1 -Uninstall -DryRun
.\install.ps1 -Uninstall
```

설치기가 기록한 것만 지웁니다. 설치 후 사용자가 직접 고친 항목은 지우지 않고 경고로 알려 줍니다(종료 코드 3). `wf uninstall --tool t3code`만 실행하면 T3 설정 항목, 시작 메뉴 항목, 개인정보 설정만 지우고 `.claude-t3`의 규칙·스킬·훅·MCP는 남깁니다.

## 주의 사항

- 실행 중인 `%USERPROFILE%\.wf\bin\wf.exe`는 Windows에서 교체할 수 없습니다. 재설치와 제거는 저장소 빌드나 릴리스 폴더의 `wf.exe`로 실행하세요(`install.ps1`은 이미 그렇게 합니다).
- 실행 중인 T3 안에서 설치하면 T3가 자기 설정 파일을 저장하는 순간과 겹칠 수 있습니다. `wf doctor`가 T3 연동을 modified 또는 missing으로 보이면 T3를 닫고 다시 설치하세요.
- 시작 메뉴 항목은 WScript.Shell로 만들기 때문에 시스템 코드 페이지를 거칩니다. 사용자 폴더나 설치 경로에 그 코드 페이지에 없는 문자가 있으면(예: 영어 Windows에서 한글 사용자 이름) 항목을 만들지 못합니다. 이때 설치는 종료 코드 3으로 끝나고 항목은 없으니 `wf t3 launch`로 T3를 여세요.
- 시작 메뉴 항목은 T3가 이미 실행 중이면 T3를 열지 않고, 콘솔 창이 바로 닫힙니다. T3를 먼저 종료하세요.
- 설치기는 바꾸기 전의 설정 파일을 `%USERPROFILE%\.wf\backups`에 보관합니다. 원래 설정 파일에 API 키 같은 비밀이 있었다면 백업에도 들어 있습니다. 보관·삭제 방법은 [docs/README.md](README.md)를 참고하세요.

## 더 보기

- [T3 Code에서 쓰기 (영문)](t3code.md)
- [범용 모드와 워커 패널](workflows.md)
- [개인정보 설정](privacy.md)
- [CLI 상세](README.md)
- [설치 스크립트 상세(영문)](../installer/README.md)
