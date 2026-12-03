//! Read-only view of the desktop app's own session index,
//! `<app data>/claude_*/claude-code-sessions/<account>/<org>/local_*.json`: the title, folder and
//! last activity the app itself shows for every Code session. The mirror files written by the mod
//! only hold settings; they go stale (a renamed or moved session keeps its old label) and exist
//! only for sessions that ran the mod since it last changed, so the page lists sessions from here.

use crate::settings::valid_session_id;
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// The app's files are a few tens of KiB; anything far larger is not one of them.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_FILES: usize = 5000;
const MAX_DEPTH: usize = 3;
// Titles are names in a list; anything longer is cut so one session cannot fill the list's byte cap.
const MAX_TITLE_CHARS: usize = 200;
// An activity time this far past now is not a time the app wrote (another unit, a corrupt file).
const MAX_FUTURE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, PartialEq)]
pub struct AppSession {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub last_activity: SystemTime,
    pub archived: bool,
}

// Unknown fields are ignored: the format is the app's, and it grows.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    cli_session_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    is_archived: Option<bool>,
    #[serde(default)]
    last_activity_at: Option<f64>,
    #[serde(default)]
    created_at: Option<f64>,
}

type Cached = (SystemTime, u64, Option<AppSession>);

pub struct AppIndex {
    root: PathBuf,
    // Parsed files by path, reused while their mtime and size are unchanged.
    cache: Mutex<HashMap<PathBuf, Cached>>,
}

impl AppIndex {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            cache: Mutex::default(),
        }
    }

    /// Every session the app lists that was active within `recent`, archived ones included (marked)
    /// so their mirrors can be dropped too.
    /// A missing or unreadable app folder gives an empty list, never an error.
    pub fn recent(&self, now: SystemTime, recent: Duration) -> Vec<AppSession> {
        let mut files = Vec::new();
        for root in self.session_roots() {
            walk(&root, MAX_DEPTH, &mut files);
        }
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen = HashMap::with_capacity(files.len());
        let mut found = Vec::new();
        for (path, modified, len) in files {
            let session = match cache.remove(&path) {
                Some((m, l, parsed)) if m == modified && l == len => Some(parsed),
                // A file that could not be read (held open, being scanned) is tried again next time.
                _ => parse(&path).ok(),
            };
            let Some(session) = session else { continue };
            if let Some(s) = &session {
                let fresh = now
                    .duration_since(s.last_activity)
                    .is_ok_and(|age| age <= recent);
                let near_future = s
                    .last_activity
                    .duration_since(now)
                    .is_ok_and(|ahead| ahead <= MAX_FUTURE);
                if fresh || near_future {
                    found.push(s.clone());
                }
            }
            seen.insert(path, (modified, len, session));
        }
        // Files that disappeared drop out of the cache.
        *cache = seen;
        // One session can appear under two files after a move; keep the newest.
        found.sort_by_key(|a| std::cmp::Reverse(a.last_activity));
        let mut ids = std::collections::HashSet::new();
        found.retain(|s| ids.insert(s.session_id.clone()));
        found
    }

    fn session_roots(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("claude_"))
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path().join("claude-code-sessions"))
            .collect()
    }
}

// Real directories only (no links), bounded depth and file count.
fn walk(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, SystemTime, u64)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_FILES {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if meta.is_dir() && depth > 0 {
            walk(&entry.path(), depth - 1, out);
        } else if meta.is_file()
            && name.starts_with("local_")
            && name.ends_with(".json")
            && meta.len() <= MAX_FILE_BYTES
            && let Ok(modified) = meta.modified()
        {
            out.push((entry.path(), modified, meta.len()));
        }
    }
}

// Err: the file could not be read now (not cached). Ok(None): read, but not a usable session (cached).
fn parse(path: &Path) -> std::io::Result<Option<AppSession>> {
    let mut bytes = Vec::new();
    // The size was checked when listed; the read is bounded too, in case the file grew since.
    fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Ok(None);
    }
    let Ok(row) = serde_json::from_slice::<Row>(&bytes) else {
        return Ok(None);
    };
    Ok(session(row))
}

fn session(row: Row) -> Option<AppSession> {
    let session_id = row.cli_session_id.filter(|id| valid_session_id(id))?;
    let millis = row.last_activity_at.or(row.created_at)?;
    if !(millis.is_finite() && millis >= 0.0 && millis < u64::MAX as f64) {
        return None;
    }
    // Checked, so no value can overflow; far-future values are refused here and in recent().
    let last_activity = UNIX_EPOCH.checked_add(Duration::from_millis(millis as u64))?;
    if last_activity
        .duration_since(SystemTime::now())
        .is_ok_and(|ahead| ahead > MAX_FUTURE)
    {
        return None;
    }
    Some(AppSession {
        session_id,
        title: row
            .title
            .unwrap_or_default()
            .trim()
            .chars()
            .take(MAX_TITLE_CHARS)
            .collect(),
        cwd: row.cwd.unwrap_or_default(),
        last_activity,
        archived: row.is_archived.unwrap_or(false),
    })
}

fn components(cwd: &str) -> Vec<&str> {
    cwd.split(['\\', '/']).filter(|c| !c.is_empty()).collect()
}

/// The folder a session works in, by name; "" for the app's per-session scratch folders.
pub fn project_name(cwd: &str) -> String {
    let parts = components(cwd);
    let Some(last) = parts.last() else {
        return String::new();
    };
    let scratch = parts
        .iter()
        .any(|c| c.eq_ignore_ascii_case("scratch-workspaces"))
        || last.starts_with("scratch-")
        || last.starts_with("spare-");
    if scratch {
        String::new()
    } else {
        (*last).to_owned()
    }
}

/// Display names for a set of folders: the folder's name, plus its parent's where two
/// different folders share a name.
pub fn project_names<'a>(cwds: impl IntoIterator<Item = &'a str>) -> HashMap<String, String> {
    // Windows folders compare case-insensitively: one folder, one name (its first spelling seen).
    let mut folders: HashMap<String, (String, String)> = HashMap::new();
    for cwd in cwds {
        folders
            .entry(normalize(cwd))
            .or_insert_with(|| (project_name(cwd), cwd.to_owned()));
    }
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for (name, _) in folders.values() {
        *by_name.entry(name.to_lowercase()).or_default() += 1;
    }
    folders
        .into_iter()
        .map(|(key, (name, cwd))| {
            let shown = if name.is_empty() || by_name[&name.to_lowercase()] == 1 {
                name
            } else {
                let parts = components(&cwd);
                match parts.len().checked_sub(2).and_then(|i| parts.get(i)) {
                    Some(parent) => format!("{name} ({parent})"),
                    None => name,
                }
            };
            (key, shown)
        })
        .collect()
}

pub fn normalize(cwd: &str) -> String {
    components(cwd).join("\\").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_names_hide_scratch_and_disambiguate_same_names() {
        assert_eq!(project_name(r"examples/demo"), "demo");
        assert_eq!(
            project_name(r"examples/scratch-workspaces/a/b/scratch-example"),
            ""
        );
        assert_eq!(project_name(""), "");
        let names = project_names([
            r"examples\a\app",
            r"examples\b\app",
            r"examples\A\APP\",
            r"samples\solo",
        ]);
        assert_eq!(names[&normalize(r"examples\a\app")], "app (a)");
        assert_eq!(names[&normalize(r"examples\b\app")], "app (b)");
        assert_eq!(names[&normalize(r"samples\solo")], "solo");
    }

    #[test]
    fn reads_recent_unarchived_sessions_and_skips_bad_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let sessions = dir.path().join("claude_abc/claude-code-sessions/acct/org");
        fs::create_dir_all(&sessions).unwrap();
        let now = SystemTime::now();
        let ms = |ago: u64| now.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64 - ago * 1000;
        let write = |name: &str, body: String| fs::write(sessions.join(name), body).unwrap();
        write(
            "local_1.json",
            format!(
                r#"{{"cliSessionId":"aaaaaaaa-1","title":" demo 자료 ","cwd":"samples/demo","isArchived":false,"lastActivityAt":{},"extra":{{"n":1}}}}"#,
                ms(60)
            ),
        );
        write(
            "local_2.json",
            format!(
                r#"{{"cliSessionId":"bbbbbbbb-2","title":"old","cwd":"examples\\x","lastActivityAt":{}}}"#,
                ms(30 * 86400)
            ),
        );
        write(
            "local_3.json",
            format!(
                r#"{{"cliSessionId":"cccccccc-3","title":"archived","isArchived":true,"lastActivityAt":{}}}"#,
                ms(10)
            ),
        );
        write("local_4.json", "{not json".into());
        write(
            "local_5.json",
            r#"{"cliSessionId":"../evil","lastActivityAt":1}"#.into(),
        );
        write(
            "other.json",
            format!(
                r#"{{"cliSessionId":"dddddddd-4","lastActivityAt":{}}}"#,
                ms(1)
            ),
        );
        // Created only, never active yet.
        write(
            "local_6.json",
            format!(r#"{{"cliSessionId":"eeeeeeee-6","createdAt":{}}}"#, ms(5)),
        );
        let index = AppIndex::new(dir.path().into());
        let found = index.recent(now, Duration::from_secs(14 * 86400));
        let ids: Vec<_> = found.iter().map(|s| s.session_id.as_str()).collect();
        assert_eq!(ids, ["eeeeeeee-6", "cccccccc-3", "aaaaaaaa-1"]);
        assert!(found[1].archived && !found[2].archived);
        assert_eq!(found[2].title, "demo 자료");
        assert_eq!(project_name(&found[2].cwd), "demo");
        // Cached files are re-read when they change.
        write(
            "local_1.json",
            format!(
                r#"{{"cliSessionId":"aaaaaaaa-1","title":"새 제목 바뀜","cwd":"samples/demo","lastActivityAt":{}}}"#,
                ms(2)
            ),
        );
        let again = index.recent(now, Duration::from_secs(14 * 86400));
        assert_eq!(again[0].title, "새 제목 바뀜");
        assert!(
            AppIndex::new(dir.path().join("missing"))
                .recent(now, Duration::from_secs(1))
                .is_empty()
        );
        // Timestamps in another unit or corrupt ones are dropped, never a panic; long titles are cut.
        for (name, at) in [
            ("local_7.json", "1.8e15"),
            ("local_8.json", "1e300"),
            ("local_9.json", "-5"),
        ] {
            write(
                name,
                format!(r#"{{"cliSessionId":"ffffffff-7","lastActivityAt":{at}}}"#),
            );
        }
        write(
            "local_10.json",
            format!(
                r#"{{"cliSessionId":"gggggggg-10","title":"{}","lastActivityAt":{}}}"#,
                "가".repeat(5000),
                ms(1)
            ),
        );
        let found = index.recent(now, Duration::from_secs(14 * 86400));
        assert!(found.iter().all(|s| s.session_id != "ffffffff-7"));
        let long = found
            .iter()
            .find(|s| s.session_id == "gggggggg-10")
            .unwrap();
        assert_eq!(long.title.chars().count(), MAX_TITLE_CHARS);
    }
}
