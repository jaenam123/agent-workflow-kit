## 토큰 급증 점검

짧은 시간에 토큰·사용량이 비정상적으로 빨리 줄면(사용자가 말하거나 사용량 조회에서 보이면) 작업을 더 진행하기 전에 다중 에이전트 호출이 의도치 않게 켜졌는지 먼저 확인하고 결과를 보고한다.

- 설정 — Claude Code: 사용자 `settings.json`과 프로젝트 `.claude/settings*.json`의 `ultracode`, `workflowSizeGuideline`(unrestricted·large), `workflowKeywordTriggerEnabled`, `teammateMode`, `env`의 `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS`. Codex: `~/.codex/config.toml`의 에이전트·멀티 에이전트 설정(`agents.max_concurrent_threads_per_session` 등).
- 프롬프트 — Claude Code: 사용자 메시지·스킬·훅 출력에 "ultracode" 같은 다중 에이전트 실행 키워드가 섞여 워크플로가 켜졌는지.
- 실행 중인 것 — Claude Code: 실행 중인 워크플로, 백그라운드 서브에이전트, 연결된 세션, 예약 작업·CronList·`/loop`(`/loop`는 Claude Code 전용). Codex: 실행 중인 서브에이전트, `codex exec` 워커, 브리지가 자식 프로세스로 띄운 `claude -p` 워커. 공통: 워커 목록(`worker_list`)의 실행 중인 워커, 하네스 재기상 반복.
- 패턴(공통): 같은 에이전트·워커의 반복 재시도, 워커 상태 반복 폴링, 큰 파일·컨텍스트 반복 재독.
- 원인이 보이면 멈추거나 끄기 전에 무엇을 발견했는지 사용자에게 알리고 확인을 받는다.
