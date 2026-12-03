//! Observes bridge jobs. The bridge owns all process and job-state transitions.
mod files;
mod judgement;
#[cfg(test)]
mod tests;

use crate::{
    process::{self, Sample},
    Config, Layout,
};
use chrono::Utc;
use files::Inventory;
use judgement::{History, INTERVAL};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

const LOG_CAP: u64 = 4 * 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Task {
    mode: String,
    allowed_files: Vec<String>,
}
#[derive(Deserialize)]
struct Job {
    status: String,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    process_start_time: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    project_root: PathBuf,
    task: Task,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Checkpoint {
    pid: u32,
    birth: u64,
    started: String,
    at: i64,
    offset: u64,
    event_time: Option<SystemTime>,
    quiet: i64,
    processes: Sample,
    files: Inventory,
    files_digest: Option<String>,
    observed_verdicts: std::collections::BTreeMap<String, u64>,
    history: History,
    last_check: Value,
    action: Value,
}

fn modified(path: &Path) -> io::Result<Option<SystemTime>> {
    match fs::metadata(path) {
        Ok(m) => m.modified().map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

struct EventBatch {
    size: u64,
    truncated: bool,
    file_changed: bool,
}
fn read_events(path: &Path, state: &mut Checkpoint, at: i64) -> io::Result<EventBatch> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let truncated = state.offset != 0;
            state.offset = 0;
            return Ok(EventBatch {
                size: 0,
                truncated,
                file_changed: false,
            });
        }
        Err(e) => return Err(e),
    };
    let size = file.metadata()?.len();
    let event_at = chrono::DateTime::<Utc>::from(file.metadata()?.modified()?)
        .timestamp()
        .min(at);
    let truncated = state.offset > size;
    if truncated {
        state.offset = 0;
        state.history = History::default();
    }
    file.seek(SeekFrom::Start(state.offset))?;
    let mut reader = BufReader::new(file.take(size - state.offset));
    let mut line = Vec::new();
    let mut file_changed = false;
    while reader.read_until(b'\n', &mut line)? != 0 {
        if line.last() != Some(&b'\n') {
            break;
        } // Re-read partial writes at the next sample.
        if let Ok(event) = serde_json::from_slice(&line) {
            file_changed |= state.history.event(&event, event_at);
        }
        state.offset += line.len() as u64;
        line.clear();
    }
    Ok(EventBatch {
        size,
        truncated,
        file_changed,
    })
}

fn nonce() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    format!(
        "wd-{}-{}-{}",
        Utc::now().timestamp_micros(),
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    )
}

fn publish(path: &Path, value: &impl Serialize, exclusive: bool) -> io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", nonce()));
    let mut out = File::create_new(&tmp)?;
    let result = (|| {
        serde_json::to_writer(&mut out, value)?;
        out.sync_all()?;
        drop(out);
        if exclusive {
            use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
            let wide = |p: &Path| {
                p.as_os_str()
                    .encode_wide()
                    .chain(Some(0))
                    .collect::<Vec<_>>()
            };
            let from = wide(&tmp);
            let to = wide(path);
            // A same-directory rename without REPLACE_EXISTING publishes once.
            if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        } else {
            fs::rename(&tmp, path)
        }
    })();
    if result.is_err() {
        fs::remove_file(tmp)?;
    }
    result
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Dry,
    Observe,
    Act,
}
impl Mode {
    fn from_config(config: &crate::WatchdogConfig, dry: bool) -> Self {
        if dry {
            Self::Dry
        } else if config.acting() {
            Self::Act
        } else {
            Self::Observe
        }
    }
}

fn compact(inventory: Inventory) -> io::Result<(Inventory, Option<String>)> {
    let bytes = serde_json::to_vec(&inventory)?;
    if bytes.len() > 1_000_000 {
        Ok((
            Inventory::new(),
            Some(format!("{:x}", Sha256::digest(bytes))),
        ))
    } else {
        Ok((inventory, None))
    }
}

fn check(
    dir: &Path,
    job: &Job,
    now: i64,
    current: Sample,
    tcp: bool,
    mode: Mode,
) -> io::Result<Value> {
    let pid = job.pid.ok_or_else(|| io::Error::other("missing PID"))?;
    let birth = current
        .get(&pid)
        .ok_or_else(|| io::Error::other("missing root sample"))?
        .start;
    let started = job
        .started_at
        .as_deref()
        .ok_or_else(|| io::Error::other("missing started_at"))?;
    let checkpoint = dir.join("watchdog.json");
    files::plain(&checkpoint)?;
    let mut s: Checkpoint = crate::read_json(&checkpoint);
    if (s.pid, s.birth, s.started.as_str()) != (pid, birth, started) {
        s = Checkpoint {
            pid,
            birth,
            started: started.to_owned(),
            ..Default::default()
        };
    }
    let gap = now - s.at;
    if s.at != 0 && (0..INTERVAL).contains(&gap) {
        return Ok(json!({"verdict":"ok","sample":"interval not elapsed","elapsed_seconds":gap}));
    }
    let events = dir.join("events.jsonl");
    let previous_offset = s.offset;
    let time = modified(&events)?.max(modified(&dir.join("stderr.log"))?);
    let batch = read_events(&events, &mut s, now)?;
    let size = batch.size;
    let inventory = files::inventory(&job.project_root, &job.task.allowed_files, &s.files)?;
    let (inventory, digest) = compact(inventory)?;
    let disk_changed = digest != s.files_digest || inventory != s.files;
    let changed = disk_changed || batch.file_changed;
    let reset = s.at == 0 || judgement::reset_gap(gap) || batch.truncated;
    let (cpu, io) = if reset {
        (0, 0)
    } else {
        judgement::delta(&s.processes, &current)
    };
    if reset || disk_changed {
        s.history.changed(now);
    }
    let verdict = if reset {
        s.quiet = 0;
        s.history.reset_checks();
        "baseline-reset"
    } else {
        s.quiet = if changed {
            0
        } else if previous_offset != s.offset || time != s.event_time {
            time.map(|t| (now - chrono::DateTime::<Utc>::from(t).timestamp()).clamp(0, gap))
                .unwrap_or(0)
        } else {
            s.quiet + gap
        };
        s.history.judge(
            now,
            s.quiet,
            cpu,
            io,
            tcp,
            job.task.mode == "workspace-write",
        )
    };
    let evidence = json!({"cpu_ticks":cpu,"io_bytes":io,"established_tcp":tcp,"tree_pids":current.len(),
        "quiet_seconds":s.quiet,"file_changed":changed,"events_offset":s.offset,"events_size":size,
        "commands":s.history.command_count,"messages":s.history.messages,"progress_step":s.history.progress,
        "last_error":s.history.error,"judgement":s.history.evidence(now)});
    let mut record = json!({"verdict":verdict,"at":now,"evidence":evidence});
    if mode != Mode::Dry {
        let request = dir.join("supervise.request.json");
        if mode == Mode::Act && matches!(verdict, "stalled" | "looping") && !request.try_exists()? {
            let id = nonce();
            let snapshot =
                files::snapshot(dir, &job.project_root, &job.task.allowed_files, &id, now)?;
            let summary=format!("{verdict}: progress step {}, {} completed commands and {} reasoning/message items since the last change or progress advance. Quiet for {} sampled seconds. Evidence: {}",
                s.history.progress,s.history.command_count,s.history.messages,s.quiet,evidence);
            let action = json!({"nonce":id,"requested_at":Utc::now(),"job_started_at":started,"events_size":size,
                "verdict":verdict,"evidence":evidence,"summary":summary.chars().take(4000).collect::<String>(),
                "snapshot":snapshot});
            let mut action = action;
            if publish_current_request(&events, &request, size, verdict, &mut action)? {
                record["request"] = json!(id);
                s.action = action;
            } else {
                record["skipped"] = json!("event size changed before publication");
            }
        }
        s.at = now;
        s.event_time = time;
        s.files = inventory;
        s.files_digest = digest;
        if mode == Mode::Observe {
            *s.observed_verdicts.entry(verdict.to_owned()).or_default() += 1;
        }
        s.processes = current;
        s.last_check = record.clone();
        publish(&checkpoint, &s, false)?;
    }
    Ok(record)
}

fn publish_current_request(
    events: &Path,
    request: &Path,
    sampled: u64,
    verdict: &str,
    action: &mut Value,
) -> io::Result<bool> {
    let latest = match fs::metadata(events) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    if latest != sampled && !(verdict == "looping" && latest > sampled) {
        return Ok(false);
    }
    action["events_size"] = json!(latest);
    publish(request, action, true)?;
    Ok(true)
}

fn append(log: &Path, record: &Value) -> io::Result<()> {
    let parent = log
        .parent()
        .ok_or_else(|| io::Error::other("missing log directory"))?;
    files::plain(parent)?;
    fs::create_dir_all(parent)?;
    files::plain(log)?;
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    if fs::metadata(log).map(|m| m.len()).unwrap_or(0) + bytes.len() as u64 > LOG_CAP {
        File::create(log)?;
    }
    OpenOptions::new()
        .append(true)
        .create(true)
        .open(log)?
        .write_all(&bytes)
}

fn scan(
    state: &Path,
    log: &Path,
    mode: Mode,
    mut sample: impl FnMut(u32, u64) -> io::Result<(Sample, bool)>,
) -> io::Result<Vec<Value>> {
    let mut rows = Vec::new();
    let entries = match fs::read_dir(state) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(rows),
        Err(e) => return Err(e),
    };
    let now = Utc::now().timestamp();
    for entry in entries {
        let entry = entry?;
        let dir = entry.path();
        if !entry.file_type()?.is_dir()
            || files::plain(&dir).is_err()
            || !dir.join("job.json").is_file()
        {
            continue;
        }
        let mut inspect = || -> io::Result<Option<Value>> {
            if mode == Mode::Act {
                files::gc(&dir, now)?;
            }
            let job: Job = serde_json::from_slice(&fs::read(dir.join("job.json"))?)?;
            if job.status != "running" {
                return Ok(None);
            }
            let pid = job
                .pid
                .ok_or_else(|| io::Error::other("missing process id"))?;
            let birth = job
                .process_start_time
                .as_deref()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| io::Error::other("missing process start time"))?;
            let (tree, tcp) = sample(pid, birth)?;
            check(&dir, &job, now, tree, tcp, mode).map(Some)
        };
        let mut row = match inspect() {
            Ok(Some(v)) => v,
            Ok(None) => continue,
            Err(e) => json!({"verdict":"unobserved","error":e.to_string()}),
        };
        row["job"] = json!(entry.file_name().to_string_lossy());
        row["checked_at"] = json!(now);
        if mode != Mode::Dry {
            append(log, &row)?;
        }
        rows.push(row);
    }
    Ok(rows)
}

pub fn once(layout: &Layout, cfg: &Config, dry: bool) -> io::Result<Vec<Value>> {
    let _lock = if dry {
        None
    } else {
        Some(crate::lock(&layout.harness.join("watchdog.lock"))?)
    };
    let mut connections: Option<HashSet<u32>> = None;
    scan(
        &layout.bridge,
        &layout.harness.join("logs/watchdog.jsonl"),
        Mode::from_config(&cfg.watchdog, dry),
        |pid, birth| {
            let tree = process::tree(pid, birth)?;
            if connections.is_none() {
                connections = Some(process::established()?);
            }
            let tcp = connections
                .as_ref()
                .is_some_and(|owners| tree.keys().any(|pid| owners.contains(pid)));
            Ok((tree, tcp))
        },
    )
}

pub fn status(layout: &Layout, cfg: &Config) -> io::Result<String> {
    let data = match fs::read_to_string(layout.harness.join("logs/watchdog.jsonl")) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut latest = std::collections::BTreeMap::new();
    for row in data
        .lines()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
    {
        if let Some(job) = row["job"].as_str() {
            latest.insert(job.to_owned(), row);
        }
    }

    let mut counts = std::collections::BTreeMap::<String, u64>::new();
    match fs::read_dir(&layout.bridge) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let checkpoint = entry.path().join("watchdog.json");
                if !checkpoint.is_file() {
                    continue;
                }
                let state: Checkpoint = serde_json::from_slice(&fs::read(checkpoint)?)?;
                for (verdict, count) in state.observed_verdicts {
                    *counts.entry(verdict).or_default() += count;
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(serde_json::to_string_pretty(
        &json!({"mode":if cfg.watchdog.acting() {"acting"} else {"observe-only"},
        "observe_until":cfg.watchdog.observe_until,"observed_verdicts":counts,"jobs":latest}),
    )?)
}
