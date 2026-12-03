# Antigravity 워크플로 규칙

T3 Code 안에서 실행 중이면(셸 환경 변수 `T3CODE_THREAD_ID`가 있으면) 세션 ID는 `t3-<스레드 ID>`다. 훅이 이 세션의 `Worker settings (this session)` 블록을 전달하고, `pipeline_info`·`worker_settings`·`worker_submit`에서 `session`을 생략해도 브리지가 이 스레드 세션을 쓴다. T3 Code에서는 `panel-default`를 쓰지 않는다.

T3 Code 밖의 Antigravity 앱과 IDE에서는 훅이 실행되지 않는다. `Worker settings (this session)` 블록이 전달되지 않았으면 세션 ID로 `panel-default`를 쓴다. 작업 전에 `pipeline_info`를 `session: "panel-default"`로 호출해 자리를 확인하고, `worker_submit`에도 `session: "panel-default"`와 맡길 일의 특성(`role`)을 넣는다. 이 세션은 워커 설정 웹페이지(`worker-panel-web`)의 기본 설정을 그대로 따르므로, 사용자가 웹페이지에서 바꾼 내용이 다음 제출부터 바로 적용된다. 블록이 전달된 CLI 세션은 블록의 세션 ID를 쓴다.

사용자가 선택지를 골라야 할 때는 Antigravity의 `ask_question` 도구를 사용한다.
