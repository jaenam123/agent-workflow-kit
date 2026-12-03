use super::*;
use crate::process::Counters;
use std::collections::HashMap;
use std::time::Duration;

fn proc_sample(cpu: u64, io: u64) -> Sample {
    HashMap::from([(
        7,
        Counters {
            start: 200,
            cpu,
            io,
        },
    )])
}
fn cmd(h: &mut History, command: &str, code: i64, first: &str, at: i64) {
    h.event(
        &json!({"type":"item.completed","item":{"type":"command_execution","command":command,
        "exit_code":code,"aggregated_output":format!("{first}\nrest")}}),
        at,
    );
}
fn job(root: &Path) -> Job {
    Job {
        status: "running".into(),
        pid: Some(7),
        process_start_time: Some("200".into()),
        started_at: Some("start-string".into()),
        project_root: root.into(),
        task: Task {
            mode: "workspace-write".into(),
            allowed_files: vec!["artifact.txt".into()],
        },
    }
}

#[test]
fn long_build_and_model_wait_are_not_stalled() {
    for (cpu, io, tcp) in [(50_000_000, 0, false), (0, 5_000_000, false), (0, 0, true)] {
        let mut h = History::default();
        for i in 2..12 {
            assert_eq!(h.judge(i * 600, i * 600, cpu, io, tcp, true), "ok");
        }
    }
}
#[test]
fn probe_exemption_includes_shell_wrappers_and_git() {
    let mut h = History::default();
    for c in [
        r#""shell directory\powershell.exe" -Command "rg missing src""#,
        "grep missing",
        "bash -lc 'rg missing src'",
        "Get-Content a",
        "cat a",
        "ls",
        "dir",
        "git status",
        "git diff",
        "git log",
    ] {
        for _ in 0..4 {
            cmd(&mut h, c, 1, "missing", 1200);
        }
    }
    for t in [1200, 1800] {
        assert_eq!(h.judge(t, 0, 0, 0, false, false), "ok");
    }
}
#[test]
fn same_command_normalization_and_two_consecutive_checks() {
    let mut h = History::default();
    for c in ["cargo   build", "cargo build", "  cargo build "] {
        cmd(&mut h, c, 0, "", 1200);
    }
    assert_eq!(h.judge(1200, 0, 0, 0, false, true), "ok");
    assert_eq!(h.judge(1800, 0, 0, 0, false, true), "looping");
    h.event(
        &json!({"type":"item.completed","item":{"type":"file_change"}}),
        1900,
    );
    assert_eq!(h.judge(2400, 0, 0, 0, false, true), "ok");
}
#[test]
fn only_consecutive_matching_failures_count() {
    // Plain repeated probe commands cannot satisfy the first looping rule.
    let mut h = History::default();
    for (code, out) in [(2, "a"), (2, "a"), (2, "b"), (3, "a"), (2, "a")] {
        cmd(&mut h, "rg term", code, out, 1200);
    }
    for t in [1200, 1800] {
        assert_eq!(h.judge(t, 0, 0, 0, false, false), "ok");
    }
    for (code, out) in [(2, "a"), (0, "pass"), (1, "no matches"), (2, "a")] {
        cmd(&mut h, "rg term", code, out, 1900);
    }
    assert_eq!(h.judge(2000, 0, 0, 0, false, false), "ok");
    assert_eq!(h.judge(2600, 0, 0, 0, false, false), "looping");
    assert_eq!(h.judge(4000, 0, 0, 0, false, false), "ok");
}
#[test]
fn volume_is_write_only_and_progress_resets_it() {
    for messages in [false, true] {
        for write in [false, true] {
            let mut h = History::default();
            for i in 0..if messages { 60 } else { 100 } {
                if messages {
                    h.event(
                        &json!({"type":"item.completed","item":{"type":"reasoning"}}),
                        i,
                    );
                } else {
                    cmd(&mut h, &format!("command {i}"), 0, "", i);
                }
            }
            assert_eq!(h.judge(3599, 0, 0, 0, false, write), "ok");
            assert_eq!(h.judge(3600, 0, 0, 0, false, write), "ok");
            assert_eq!(
                h.judge(4200, 0, 0, 0, false, write),
                if write { "looping" } else { "ok" }
            );
            h.event(&json!({"type":"item.completed","item":{"type":"agent_message","text":"PROGRESS 2/4: tests"}}),4300);
            assert_eq!(h.judge(4800, 0, 0, 0, false, write), "ok");
        }
    }
}
#[test]
fn reconnect_and_subsequent_completion() {
    let mut h = History::default();
    h.event(&json!({"type":"error","message":"Reconnecting... 5/5"}), 1);
    for t in [1800, 2400] {
        assert_eq!(h.judge(t, t, 0, 0, false, true), "ok");
    }
    h.event(&json!({"type":"turn.completed"}), 2500);
    assert!(h.error.is_none());
    assert_eq!(h.judge(3800, 1200, 0, 0, false, true), "ok");
    assert_eq!(h.judge(4400, 1800, 0, 0, false, true), "stalled");
}
#[test]
fn per_pid_positive_delta_with_exit_and_reuse() {
    let mut before = proc_sample(100, 100);
    before.insert(
        8,
        Counters {
            start: 1,
            cpu: 1_000_000,
            io: 2_000_000,
        },
    );
    before.insert(
        9,
        Counters {
            start: 2,
            cpu: 300,
            io: 400,
        },
    );
    let mut after = proc_sample(130, 90);
    after.insert(
        9,
        Counters {
            start: 3,
            cpu: 10,
            io: 5,
        },
    );
    after.insert(
        10,
        Counters {
            start: 4,
            cpu: 1,
            io: 2,
        },
    );
    assert_eq!(judgement::delta(&before, &after), (41, 7));
}

#[test]
fn sleep_resets_baseline_and_request_is_published_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("job");
    let root = tmp.path().join("project");
    fs::create_dir(&dir).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(root.join("artifact.txt"), "original").unwrap();
    let j = job(&root);
    let step =
        |at| check(&dir, &j, at, proc_sample(1, 2), false, Mode::Act).unwrap()["verdict"].clone();
    for (at, want) in [
        (100, "baseline-reset"),
        (700, "ok"),
        (1300, "ok"),
        (4000, "baseline-reset"),
        (4600, "ok"),
        (5200, "ok"),
        (5201, "ok"),
    ] {
        assert_eq!(step(at), want);
    }
    let path = dir.join("supervise.request.json");
    let checkpoint = fs::read(dir.join("watchdog.json")).unwrap();
    let preview = check(&dir, &j, 5800, proc_sample(1, 2), false, Mode::Dry).unwrap();
    assert_eq!(preview["verdict"], "stalled");
    assert!(!path.exists() && !dir.join("snapshots").exists());
    assert_eq!(fs::read(dir.join("watchdog.json")).unwrap(), checkpoint);
    assert_eq!(step(5800), "stalled");
    let req: Value = crate::read_json(&path);
    for key in [
        "nonce",
        "requested_at",
        "job_started_at",
        "events_size",
        "verdict",
        "evidence",
        "summary",
        "snapshot",
    ] {
        assert!(req.get(key).is_some(), "{key}");
    }
    assert_eq!(req["job_started_at"], "start-string");
    assert_eq!(req["events_size"], 0);
    assert!(req["summary"].as_str().unwrap().chars().count() <= 4000);
    assert_eq!(
        fs::read_to_string(Path::new(req["snapshot"].as_str().unwrap()).join("file-0")).unwrap(),
        "original"
    );
    assert_eq!(step(6400), "stalled");
    assert_eq!(crate::read_json::<Value>(&path), req);
    assert_eq!(
        fs::read_to_string(root.join("artifact.txt")).unwrap(),
        "original"
    );
    assert!(publish(&path, &json!({"wrong":true}), true).is_err());
    assert_eq!(crate::read_json::<Value>(&path), req);
    assert!(fs::read_dir(&dir).unwrap().all(|e| !e
        .unwrap()
        .path()
        .extension()
        .is_some_and(|s| s == "tmp")));
}

#[test]
fn snapshot_rejects_escape_and_gc_only_removes_expired_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let dir = tmp.path().join("job");
    let outside = tmp.path().join("outside");
    for p in [&root, &dir, &outside] {
        fs::create_dir(p).unwrap();
    }
    fs::write(outside.join("private"), "outside").unwrap();
    fs::write(root.join("allowed"), "inside").unwrap();
    // Directory junctions do not require symlink privilege.
    let status = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(root.join("junction"))
        .arg(&outside)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    File::create(root.join("large"))
        .unwrap()
        .set_len(50_000_001)
        .unwrap();
    let names = [
        "allowed",
        "junction/private",
        "../outside/private",
        "junction",
        "missing",
        "large",
    ];
    let allowed = names.map(String::from);
    let past = files::snapshot(&dir, &root, &allowed, "wd-old", 100).unwrap();
    let current = files::snapshot(&dir, &root, &[], "wd-new", 200).unwrap();
    let manifest: Value = crate::read_json(&past.join("manifest.json"));
    assert_eq!(manifest["files"][0]["stored"], "file-0");
    for i in 1..names.len() {
        assert!(manifest["files"][i]["skipped"].is_string());
    }
    let unexpected = dir.join("snapshots/keep");
    fs::create_dir(&unexpected).unwrap();
    files::gc(&dir, 100 + 7 * 86400).unwrap();
    assert!(!past.exists());
    assert!(current.exists());
    assert!(unexpected.exists());
    assert_eq!(
        fs::read_to_string(outside.join("private")).unwrap(),
        "outside"
    );
}

#[test]
fn dry_run_reads_running_job_without_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let dir = tmp.path().join("job");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&dir).unwrap();
    let data = json!({"status":"running","pid":7,"process_start_time":"200","started_at":"exact","project_root":root,
        "task":{"allowed_files":[],"mode":"read-only"}});
    fs::write(dir.join("job.json"), serde_json::to_vec(&data).unwrap()).unwrap();
    let log = tmp.path().join("logs/watchdog.jsonl");
    let rows = scan(tmp.path(), &log, Mode::Dry, |_, _| {
        Ok((proc_sample(1, 2), false))
    })
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["verdict"], "baseline-reset");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert!(!log.parent().unwrap().exists());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn partial_event_is_read_once_and_shell_edits_reset_volume() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    let root = tmp.path().join("project");
    fs::create_dir(&dir).unwrap();
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    let mut j = job(&root);
    j.task.allowed_files = vec!["sub".into()];
    let step = |at| check(&dir, &j, at, proc_sample(1, 2), false, Mode::Act).unwrap();
    step(100);
    let event = dir.join("events.jsonl");
    fs::write(&event,br#"{"type":"item.completed","item":{"type":"command_execution","command":"build","exit_code":0}}"#).unwrap();
    let r = step(700);
    assert_eq!(r["evidence"]["events_offset"], 0);
    OpenOptions::new()
        .append(true)
        .open(&event)
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    assert_eq!(step(1300)["evidence"]["commands"], 1);
    assert_eq!(step(1900)["evidence"]["commands"], 1);
    fs::write(root.join("sub/shell-made"), "content").unwrap();
    let r = step(2500);
    assert_eq!(r["evidence"]["commands"], 0);
    assert_eq!(r["evidence"]["file_changed"], true);
}

#[test]
fn observe_only_counts_stalls_and_uses_log_mtime() {
    let tmp = tempfile::tempdir().unwrap();
    let j = job(tmp.path());
    let mode = Mode::from_config(&Config::default().watchdog, false);
    let step = |t| check(tmp.path(), &j, t, proc_sample(0, 0), false, mode).unwrap();
    step(1000);
    let log = File::create(tmp.path().join("stderr.log")).unwrap();
    log.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1400))
        .unwrap();
    assert_eq!(step(1600)["evidence"]["quiet_seconds"], 200);
    for t in [2200, 2800, 3400] {
        step(t);
    }
    let cp: Checkpoint = crate::read_json(&tmp.path().join("watchdog.json"));
    assert_eq!(cp.observed_verdicts["stalled"], 1);
    assert!(!tmp.path().join("snapshots").exists());
    assert!(!tmp.path().join("supervise.request.json").exists());
}
#[test]
fn compound_probes_and_read_only_repeat_limit() {
    for probe in [
        r#"pwsh -Command "Get-Content a | Select-String 'a;b' | Measure-Object""#,
        r#"cmd /c "type a && findstr test a || git show HEAD""#,
        "git status; Get-Item a | Format-List | Out-String",
        "cat a | head | tail | wc",
        "ls | Sort-Object | Select-Object",
        "Get-ChildItem; Test-Path a",
    ] {
        let mut h = History::default();
        for _ in 0..6 {
            cmd(&mut h, probe, 1, "", 1);
        }
        for t in [10, 610] {
            assert_eq!(h.judge(t, 0, 0, 0, false, true), "ok", "{probe}");
        }
    }
    let mut h = History::default();
    for _ in 0..4 {
        cmd(&mut h, "rg x; build", 0, "", 1);
    }
    for t in [10, 610] {
        assert_eq!(h.judge(t, 0, 0, 0, false, false), "ok");
    }
    cmd(&mut h, "rg x; build", 0, "", 620);
    assert_eq!(h.judge(700, 0, 0, 0, false, false), "ok");
    assert_eq!(h.judge(1300, 0, 0, 0, false, false), "looping");
}

#[test]
fn request_rechecks_event_size_after_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let events = tmp.path().join("events.jsonl");
    let request = tmp.path().join("supervise.request.json");
    fs::write(&events, "grew").unwrap();
    let mut action = json!({"events_size":1});
    assert!(!publish_current_request(&events, &request, 1, "stalled", &mut action).unwrap());
    assert!(!request.exists());
    assert!(publish_current_request(&events, &request, 1, "looping", &mut action).unwrap());
    assert_eq!(crate::read_json::<Value>(&request)["events_size"], 4);
}
