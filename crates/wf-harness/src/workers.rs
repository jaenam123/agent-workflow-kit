//! Reads Codex worker jobs from the bridge state directory, without any model:
//! `wait-jobs` blocks until jobs finish (so a waiting Claude session costs no
//! tokens) and prints worker progress as text in the background task output.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

const OVERDUE_MINUTES: i64 = 5;
const TERMINAL: [&str; 8] = [
    "completed",
    "blocked",
    "failed",
    "cancelled",
    "timed_out",
    "interrupted",
    "stalled",
    "looping",
];
const RECENT: Duration = Duration::from_secs(24 * 3600);

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Progress {
    pub step: u32,
    pub total: u32,
    pub label: String,
    pub percent: u32,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Activity {
    pub commands: u32,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Task {
    pub task_id: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Report {
    pub summary: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Recovery {
    pub pending: bool,
    pub retry_at: Option<DateTime<Utc>>,
    pub requested_at: Option<DateTime<Utc>>,
    pub child_job_id: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct SensitiveAudit {
    pub job_id: String,
    pub sensitive_review_status: String,
    pub sensitive_changes: Vec<String>,
    pub sensitive_review_warning: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub task: Task,
    pub status: String,
    pub profile: Option<String>,
    pub progress: Option<Progress>,
    pub activity: Option<Activity>,
    pub started_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub report: Option<Report>,
    pub recovery: Option<Recovery>,
    pub recovery_of: Option<String>,
    pub sensitive_audit: Option<SensitiveAudit>,
    pub parent_sensitive_audits: Vec<SensitiveAudit>,
    pub final_report: Option<String>,
}

impl Job {
    pub fn is_terminal(&self) -> bool {
        TERMINAL.contains(&self.status.as_str())
    }

    /// One line, e.g. "fix-io 50% (3/4 테스트 실행) · 12분 · 실행 중".
    pub fn line(&self) -> String {
        let minutes = self
            .started_at
            .or(self.created_at)
            .map(|t| {
                (self.finished_at.unwrap_or_else(Utc::now) - t)
                    .num_minutes()
                    .max(0)
            })
            .unwrap_or(0);
        let progress = match &self.progress {
            Some(p) => format!("{}% ({}/{} {})", p.percent, p.step, p.total, p.label),
            None => format!(
                "진행률 미보고 (명령 {}회)",
                self.activity.as_ref().map_or(0, |a| a.commands)
            ),
        };
        let status = match self.status.as_str() {
            "queued" => "대기",
            "running" => "실행 중",
            "completed" => "완료",
            "blocked" => "막힘",
            "failed" => "실패",
            "cancelled" => "취소",
            "timed_out" => "시간 초과",
            "interrupted" => "중단",
            "stalled" => "진행 정체 (stalled)",
            "looping" => "반복 감지 (looping)",
            other => other,
        };
        format!("{} {progress} · {minutes}분 · {status}", self.task.task_id)
    }
}

fn read_job(dir: &Path) -> Option<Job> {
    let text = fs::read_to_string(dir.join("job.json")).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

pub(crate) fn session_busy(state: &Path, session: &str) -> io::Result<bool> {
    let entries = match fs::read_dir(state) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let text = match fs::read_to_string(entry.path().join("job.json")) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let job: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
        let owner = job["session"]
            .as_str()
            .or_else(|| job["task"]["session"].as_str());
        if owner == Some(session)
            && !job["status"]
                .as_str()
                .is_some_and(|s| TERMINAL.contains(&s))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Jobs whose files changed in the last 24 hours, oldest first.
pub fn recent_jobs(state_dir: &Path) -> Vec<Job> {
    let Ok(entries) = fs::read_dir(state_dir) else {
        return Vec::new();
    };
    let mut jobs: Vec<Job> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            fs::metadata(e.path().join("job.json"))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_some_and(|age| age < RECENT)
        })
        .filter_map(|e| read_job(&e.path()))
        .collect();
    jobs.sort_by_key(|j| j.created_at);
    jobs
}

fn audit_lines(state: &Path, job: &Job, visited: &HashSet<String>) -> Vec<String> {
    let mut audits = BTreeMap::new();
    let mut observe = |id: &str, audit: SensitiveAudit| {
        let rank = |status: &str| match status {
            "changed" => 2,
            "incomplete" => 1,
            _ => 0,
        };
        let saved: &mut SensitiveAudit = audits.entry(id.to_owned()).or_default();
        if rank(&audit.sensitive_review_status) >= rank(&saved.sensitive_review_status) {
            saved.sensitive_review_status = audit.sensitive_review_status;
        }
        saved.sensitive_changes.extend(audit.sensitive_changes);
        if audit.sensitive_review_warning.is_some() {
            saved.sensitive_review_warning = audit.sensitive_review_warning;
        }
    };
    for audit in &job.parent_sensitive_audits {
        observe(&audit.job_id, audit.clone());
    }
    let mut pending: Vec<_> = visited.iter().cloned().collect();
    pending.push(job.id.clone());
    let mut seen = HashSet::new();
    while let Some(id) = pending.pop() {
        if !valid_id(&id) || !seen.insert(id.clone()) {
            continue;
        }
        let dir = state.join(&id);
        let record = if id == job.id {
            Some(job.clone())
        } else {
            read_job(&dir)
        };
        if let Some(record) = record {
            pending.extend(record.recovery_of);
            if let Some(exit) = record.sensitive_audit {
                observe(&id, exit);
            }
        }
        if let Ok(receipt) = fs::read(dir.join("sensitive-followup.json")) {
            if let Ok(audit) = serde_json::from_slice(&receipt) {
                observe(&id, audit);
            }
        }
    }
    audits
        .into_iter()
        .map(|(id, mut audit)| {
            audit.sensitive_changes.sort();
            audit.sensitive_changes.dedup();
            let mut line = format!(
                "  sensitive review [{id}]: {}",
                audit.sensitive_review_status
            );
            for path in audit.sensitive_changes.iter().take(8) {
                line.push_str(&format!(" {path:?}"));
            }
            if let Some(warning) = audit.sensitive_review_warning {
                line.push_str(&format!(" ({warning})"));
            }
            line
        })
        .collect()
}

fn summary_lines(
    state: &Path,
    ids: &[String],
    jobs: &[Option<Job>],
    visited: &[HashSet<String>],
    details: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    for ((id, job), seen) in ids.iter().zip(jobs).zip(visited) {
        match job {
            Some(j) => {
                out.push(format!("- {} [{}]", j.line(), j.id));
                if details {
                    out.extend(audit_lines(state, j, seen));
                    if let Some(report) = &j.final_report {
                        out.push(format!("  {report}"));
                    }
                    if let Some(e) = &j.error {
                        out.push(format!(
                            "  오류: {}",
                            e.chars().take(200).collect::<String>()
                        ));
                    }
                    if let Some(r) = &j.report {
                        out.push(format!(
                            "  요약: {}",
                            r.summary.chars().take(300).collect::<String>()
                        ));
                    }
                }
            }
            None => out.push(format!("- {id}: job 파일을 찾을 수 없음")),
        }
    }
    out
}

pub struct WaitOptions {
    /// Exit when all jobs are terminal instead of the first one.
    pub all: bool,
    pub timeout_min: Option<u64>,
    /// Print a progress block to stdout this often while waiting (0 = never).
    pub print_every_min: u64,
    /// Exit with a progress report this often, waking the session (0 = never).
    pub wake_every_min: u64,
}

fn valid_id(id: &str) -> bool {
    crate::valid_component(id)
}

fn request_time(dir: &Path) -> Option<DateTime<Utc>> {
    let action: serde_json::Value = crate::read_json(&dir.join("supervise.request.json"));
    let timestamp = |v: &serde_json::Value| v.as_str().and_then(|s| s.parse().ok());
    timestamp(&action["requested_at"]).or_else(|| {
        let saved: serde_json::Value = crate::read_json(&dir.join("watchdog.json"));
        timestamp(&saved["action"]["requested_at"])
    })
}

fn wait_one(
    state: &Path,
    id: &mut String,
    visited: &mut std::collections::HashSet<String>,
    now: DateTime<Utc>,
    mut announce: impl FnMut(String),
) -> io::Result<(Option<Job>, bool)> {
    loop {
        if !valid_id(id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid job id",
            ));
        }
        let dir = state.join(&*id);
        let Some(mut job) = read_job(&dir) else {
            return Ok((None, false));
        };
        let terminal = job.is_terminal();
        if job.final_report.is_some() {
            return Ok((Some(job), true));
        }
        if let Some(r) = &job.recovery {
            if let Some(child) = &r.child_job_id {
                if !valid_id(child) || visited.contains(child) || child == id {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid recovery chain",
                    ));
                }
                visited.insert(id.clone());
                announce(format!("[wait-jobs] {id} -> {child} (automatic recovery)"));
                *id = child.clone();
                continue;
            }
            if r.pending {
                let due = r
                    .retry_at
                    .or(r.requested_at)
                    .or_else(|| request_time(&dir))
                    .or(job.finished_at)
                    .or_else(|| {
                        fs::metadata(dir.join("job.json"))
                            .ok()?
                            .modified()
                            .ok()
                            .map(Into::into)
                    });
                let overdue =
                    due.is_some_and(|due| now - due > chrono::Duration::minutes(OVERDUE_MINUTES));
                if overdue {
                    announce(format!(
                        "[wait-jobs] {id}: scheduler did not recover the job"
                    ));
                    job.final_report = Some("scheduler did not recover the job".into());
                }
                return Ok((Some(job), overdue));
            }
        }
        return Ok((Some(job), terminal));
    }
}

/// Blocks until any (or all) of the given jobs is terminal, polling the job
/// files every 10 s without any model. Optionally prints progress while
/// waiting, or exits early with a progress report so the session wakes.
pub fn wait_jobs(state_dir: &Path, ids: &[String], opt: &WaitOptions) -> io::Result<String> {
    wait_with_intervals(
        state_dir,
        ids,
        opt,
        Duration::from_secs(120),
        Duration::from_secs(10),
    )
}

fn wait_with_intervals(
    state_dir: &Path,
    ids: &[String],
    opt: &WaitOptions,
    missing_grace: Duration,
    poll: Duration,
) -> io::Result<String> {
    use std::io::Write as _;
    if ids.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no job ids"));
    }
    let started = std::time::Instant::now();
    let minutes = |m: u64| Duration::from_secs(m.saturating_mul(60));
    let mut last_print = started;
    let mut ids = ids.to_vec();
    let mut visited = vec![std::collections::HashSet::new(); ids.len()];
    let mut final_jobs: Vec<Option<Job>> = vec![None; ids.len()];
    let mut missing_since = std::collections::HashMap::new();
    loop {
        let mut jobs = Vec::with_capacity(ids.len());
        let mut done = 0;
        for ((id, seen), cached) in ids.iter_mut().zip(&mut visited).zip(&mut final_jobs) {
            let (job, finalized) = if cached.is_some() {
                (cached.clone(), true)
            } else {
                wait_one(state_dir, id, seen, Utc::now(), |line| println!("{line}"))?
            };
            if job.is_none() {
                let since = missing_since
                    .entry(id.clone())
                    .or_insert_with(std::time::Instant::now);
                if since.elapsed() >= missing_grace {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("[wait-jobs] {id}: 2분 동안 job 파일을 찾을 수 없음"),
                    ));
                }
            } else {
                missing_since.remove(id);
            }
            if finalized && cached.is_none() {
                *cached = job.clone();
            }
            done += usize::from(finalized);
            jobs.push(job);
        }
        let finished = if opt.all { done == ids.len() } else { done > 0 };
        let elapsed = started.elapsed();
        let stamp = chrono::Local::now().format("%H:%M");
        if finished {
            let mut out = vec![format!(
                "[wait-jobs {stamp}] {done}/{}개 작업 종료. worker_result로 결과를 확인하세요.",
                ids.len()
            )];
            out.extend(summary_lines(state_dir, &ids, &jobs, &visited, true));
            return Ok(out.join("\n"));
        }
        if let Some(timeout) = opt.timeout_min.filter(|m| elapsed >= minutes(*m)) {
            let mut out = vec![format!(
                "[wait-jobs {stamp}] {}분 대기 시간 초과. 현재 상태:",
                timeout
            )];
            out.extend(summary_lines(state_dir, &ids, &jobs, &visited, true));
            return Ok(out.join("\n"));
        }
        if opt.wake_every_min > 0 && elapsed >= minutes(opt.wake_every_min) {
            let mut out = vec![format!(
                "[wait-jobs {stamp}] 진행 보고 (작업 계속 실행 중, {done}/{}개 종료). 사용자에게 진행률을 짧게 알리고 같은 명령으로 다시 대기하세요.",
                ids.len()
            )];
            out.extend(summary_lines(state_dir, &ids, &jobs, &visited, false));
            return Ok(out.join("\n"));
        }
        if opt.print_every_min > 0 && last_print.elapsed() >= minutes(opt.print_every_min) {
            let mut out = vec![format!("[진행률 {stamp}]")];
            out.extend(summary_lines(state_dir, &ids, &jobs, &visited, false));
            println!("{}", out.join("\n"));
            let _ = io::stdout().flush();
            last_print = std::time::Instant::now();
        }
        std::thread::sleep(poll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recovery_job(dir: &Path, id: &str, status: &str, recovery: serde_json::Value) {
        let path = dir.join(id);
        fs::create_dir_all(&path).unwrap();
        crate::write_json(
            &path.join("job.json"),
            &serde_json::json!({"id":id,"status":status,"recovery":recovery}),
        )
        .unwrap();
    }

    #[test]
    fn missing_job_errors_after_grace() {
        let tmp = tempfile::tempdir().unwrap();
        let options = WaitOptions {
            all: true,
            timeout_min: Some(65),
            wake_every_min: 0,
            print_every_min: 0,
        };
        let err = wait_with_intervals(
            tmp.path(),
            &["missing".into()],
            &options,
            Duration::ZERO,
            Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(err.to_string().contains("missing"));
    }

    #[test]
    fn wait_follows_chain_to_final_child() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = crate::Layout::new(tmp.path().into()).bridge;
        recovery_job(
            &dir,
            "a",
            "stalled",
            serde_json::json!({"child_job_id":"b"}),
        );
        recovery_job(&dir, "b", "failed", serde_json::json!({"child_job_id":"c"}));
        recovery_job(&dir, "c", "completed", serde_json::Value::Null);
        crate::write_json(
            &dir.join("a/sensitive-followup.json"),
            &serde_json::json!({"sensitive_review_status":"changed","sensitive_changes":[".git/config"]}),
        )
        .unwrap();
        let mut messages = Vec::new();
        let mut id = "a".to_owned();
        let (j, done) = wait_one(&dir, &mut id, &mut Default::default(), Utc::now(), |s| {
            messages.push(s)
        })
        .unwrap();
        assert!(done);
        assert_eq!(id, "c");
        assert_eq!(j.unwrap().id, "c");
        assert_eq!(messages.len(), 2);
        let summary = wait_jobs(
            &dir,
            &["a".into()],
            &WaitOptions {
                all: true,
                timeout_min: Some(0),
                wake_every_min: 0,
                print_every_min: 0,
            },
        )
        .unwrap();
        assert!(summary.contains("1/1"));
        assert!(summary.contains("[c]"));
        assert!(summary.contains("sensitive review [a]: changed \".git/config\""));
    }

    #[test]
    fn wait_pending_and_overdue() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = crate::Layout::new(tmp.path().into()).bridge;
        let now = Utc::now();
        recovery_job(
            &dir,
            "a",
            "looping",
            serde_json::json!({"pending":true,"retry_at":now}),
        );
        let sample =
            |at| wait_one(&dir, &mut "a".into(), &mut Default::default(), at, |_| {}).unwrap();
        assert!(!sample(now + chrono::Duration::minutes(5)).1);
        let (j, done) = sample(now + chrono::Duration::seconds(301));
        assert!(done);
        assert_eq!(
            j.unwrap().final_report.as_deref(),
            Some("scheduler did not recover the job")
        );
        recovery_job(&dir, "a", "stalled", serde_json::json!({"pending":true}));
        crate::write_json(
            &dir.join("a/watchdog.json"),
            &serde_json::json!({"action":{"requested_at":now}}),
        )
        .unwrap();
        assert!(!sample(now).1);
        assert!(sample(now + chrono::Duration::minutes(6)).1);
    }

    #[test]
    fn line_shows_progress_or_activity() {
        let mut j = Job {
            task: Task {
                task_id: "fix".into(),
            },
            status: "running".into(),
            started_at: Some(Utc::now()),
            ..Default::default()
        };
        assert!(j
            .line()
            .starts_with("fix 진행률 미보고 (명령 0회) · 0분 · 실행 중"));
        j.progress = Some(Progress {
            step: 3,
            total: 4,
            label: "test".into(),
            percent: 50,
        });
        assert!(j.line().starts_with("fix 50% (3/4 test)"));
    }
}
