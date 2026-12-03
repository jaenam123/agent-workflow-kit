---
name: worker-panel
description: Open worker settings for the current thread (워커 패널 열기) when the user requests the worker panel, worker settings or /workers. In T3 Code, open the panel on the right to configure slots, models and traits. Elsewhere, open it in a separate window.
---

# 워커 패널 열기

사용자가 워커 패널(워커 설정)을 열어 달라고 할 때 쓴다. 패널은 로컬 웹 서버(`worker-panel-web`)이고, 한 번만 쓰는 로그인 링크로 연다.

## T3 Code 안에서

1. 환경 변수 `T3CODE_THREAD_ID`가 있는지 확인한다(PowerShell: `$env:T3CODE_THREAD_ID`, Bash: `echo "$T3CODE_THREAD_ID"`). 없으면 아래 "그 밖의 곳"으로 간다.
2. 이 스레드 전용 링크를 만든다. 서버가 꺼져 있으면 이 명령이 켠다. `WF_HOME`이 비어 있으면 `%USERPROFILE%\.wf`를 쓴다.
   - PowerShell: `$wf = if ($env:WF_HOME) { $env:WF_HOME } else { "$env:USERPROFILE\.wf" }; & "$wf\bin\worker-panel-web.exe" open --t3-thread --print-url --no-browser`
   - Bash: `"${WF_HOME:-$USERPROFILE/.wf}/bin/worker-panel-web.exe" open --t3-thread --print-url --no-browser`
   첫 줄이 `http://127.0.0.1:<port>/open?ticket=...&session=t3-...` 링크다.
3. T3 Code의 `preview_open` 도구로 그 링크를 바로 연다. 링크는 이 PC에서만 열리고, 한 번만 쓰이며, 60초 안에 만료된다. 도구 출력에 남는 것은 피할 수 없지만 사용자 답변이나 파일에는 옮겨 적지 않는다.
4. 사용자에게 오른쪽 패널에서 이 스레드(`T3 thread …`)의 설정을 바꾸고 저장하면 된다고 한 줄로 알린다. 저장한 설정은 다음 프롬프트부터 "Worker settings (this session)" 블록으로 들어오고, 브리지 도구(`worker_submit` 등)는 `session`을 생략하면 이 스레드 설정을 쓴다.

`preview_open`이 실패하거나 패널이 비어 보이면, 2번 명령을 `--t3-thread`만 남기고 `--print-url --no-browser` 없이 실행해 별도 창으로 연다.

## 그 밖의 곳

2번과 같은 경로로 `worker-panel-web.exe open`을 실행하면 패널이 별도 창으로 열린다. Claude 데스크톱 앱에서는 `/workers` 명령도 쓸 수 있다.

## 하지 않는 것

- 패널 토큰 파일이나 로그인 링크를 대화, 파일, 커밋에 남기지 않는다.
- 사용자 대신 설정을 바꾸지 않는다. 바꿀 값을 사용자가 채팅으로 정해 주면 패널에서 직접 저장하도록 안내한다.
