# T3 Code 개인정보 설정

`CLAUDE_CONFIG_DIR`가 설정되지 않은 상태에서 `wf install --tool t3code`를 실행하면 설치 프로그램이 `~/.claude-t3`를 선택하고 매니페스트의 `t3_claude_profile`에 기록합니다. Claude 개인정보 설정은 이 경로가 사용자의 기존 Claude 프로필과 분리되어 있음을 확인한 경우에만 추가합니다.

| 설정 | 적용 범위 | 효과 | 출처 |
| --- | --- | --- | --- |
| `T3CODE_TELEMETRY_ENABLED=false` | Windows 사용자 환경, T3 실행 프로세스 | ingest.t3.codes 제품 분석 중지 | T3 Code 0.1.13 번들 감사 |
| `T3CODE_OTEL_SDK_DISABLED=1` | Windows 사용자 환경, T3 실행 프로세스 | Axiom으로 보내는 릴레이 추적 중지 | T3 Code 0.1.13 번들 감사 |
| `OTEL_SDK_DISABLED=true`, `DO_NOT_TRACK=1` | `wf t3 launch`로 시작한 프로세스와 자식 프로세스 | 추적 및 분석 억제. 다른 Claude 세션에 영향을 주는 사용자 환경에는 기록하지 않음 | T3 Code 0.1.13 번들 감사 |
| `DISABLE_TELEMETRY=1` | T3용 Claude 프로필, T3 실행 프로세스 | Claude 원격 측정 및 기능 플래그 조회 중지 | [Claude Code 데이터 사용](https://code.claude.com/docs/en/data-usage) |
| `DISABLE_ERROR_REPORTING=1` | 같은 범위 | Claude 오류 보고 중지 | [Claude Code 데이터 사용](https://code.claude.com/docs/en/data-usage) |
| `DISABLE_FEEDBACK_COMMAND=1` | 같은 범위 | Claude 피드백 명령 비활성화 | [Claude Code 설정](https://code.claude.com/docs/en/settings) |
| `CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY=1` | 같은 범위 | Claude 피드백 설문 비활성화 | [Claude Code 설정](https://code.claude.com/docs/en/settings) |
| `agentFeedback.mode` | T3의 `userdata/settings.json` | 기본값은 `off`. `wf doctor`가 현재 모드를 표시 | T3 Code 0.1.13 번들 감사 |

Windows 사용자 환경(`HKCU\Environment`)에 추가한 변수 두 개는 시작 메뉴를 포함한 모든 실행 방식에서 T3 자체의 제품 분석과 릴레이 추적을 제어합니다. 설치 프로그램은 환경 변경 알림 전송을 시도합니다. T3를 완전히 종료한 뒤 다시 실행하세요.

시작 메뉴에서 T3를 실행하면 `CLAUDE_CONFIG_DIR`가 설정되지 않습니다. 설치 프로그램은 T3용 Claude 프로필의 `settings.json`에 있는 `env` 객체에 변수 네 개를 문자열 `"1"`로 추가합니다. 이 파일의 설정은 T3가 해당 프로필로 Claude를 실행할 때만 적용됩니다. T3가 자체적으로 해당 프로필을 선택하는지는 확인되지 않았습니다. `wf t3 launch`로 실행하면 프로필을 명시적으로 선택하며 자식 프로세스도 실행 환경을 상속합니다.

## 확인과 복원

`wf doctor`는 각 설정의 소유 여부와 현재 상태를 표시합니다. T3 Connect는 `cloud-linked-user-id.bin`과 `cloud-publish-agent-activity.bin`의 존재 여부만 확인합니다. 연결 흔적이 있으면 T3의 **Settings → Connections → publish agent activity**에서 실제 공개 설정을 확인하세요.

`wf uninstall --tool t3code`는 매니페스트에 기록된 설치값 중 현재 값이 일치하는 항목만 제거합니다. 기존 값은 사용자 소유로 유지하며, 사용자가 수정하거나 삭제한 값은 보존합니다. 특정 항목만 해제하려면 T3용 Claude 프로필이나 Windows 사용자 환경 변수에서 해당 키를 삭제한 뒤 T3를 일반 실행하세요.

브리지의 `pipeline_info`와 `worker_settings`는 사용자 홈 경로를 `~`로 표시합니다. 워커 작업을 제출할 때 등록된 프로젝트 이름, 절대 경로 또는 `~/`, `~\`로 시작하는 경로를 사용할 수 있습니다. `worker_result`와 그 안의 실행 증거에는 절대 경로가 포함될 수 있습니다.

## 남는 통신과 검증 범위

모델 요청은 선택한 제공업체의 API로 전송됩니다. T3 에이전트 피드백을 켜 둔 경우 T3에서 직접 끌 수 있습니다. T3 Connect는 스레드 제목과 활동을 게시할 수 있고, api.github.com 업데이트 확인에는 알려진 해제 스위치가 없습니다. Codex 워커의 개인정보 설정은 별도로 관리됩니다.

근거는 제공된 T3 Code 0.1.13 번들 감사와 Claude Code 문서입니다. Electron 메인 프로세스의 업데이터 및 충돌 보고 동작은 검증하지 않았습니다. T3의 데이터 수집에 관한 커뮤니티 주장도 미검증 상태입니다.
