use crate::{
    appindex::{AppSession, normalize, project_names},
    random_hex,
    settings::{Settings, valid_session_id},
    timestamp,
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::{Duration, SystemTime},
};

pub const MAX_BODY: usize = 64 * 1024;
pub const MAX_STATE_BYTES: usize = 256 * 1024;
pub const MAX_SESSION_ROWS: usize = 100;
pub const MAX_SESSION_LIST_BYTES: usize = 256 * 1024;
pub const RECENT: Duration = Duration::from_secs(14 * 24 * 60 * 60);

#[derive(Debug, Serialize, Deserialize)]
pub struct State {
    pub session_id: String,
    // The session's project folder, "" for a folderless session; absent in mirrors written before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub label: String,
    pub updated_at: String,
    pub applied_nonce: Option<String>,
    pub apply_error: Option<String>,
    #[serde(deserialize_with = "read_state_settings")]
    pub settings: Settings,
}

fn read_state_settings<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Settings, D::Error> {
    // Earliest mirrors predate the two required inbox fields.
    use crate::settings::{ClaudeSlot, GptSlot, LegacyFields, Main, Mode, Workflow};

    #[derive(Deserialize)]
    struct Mirror {
        #[serde(default = "general")]
        mode: Mode,
        #[serde(default = "revision")]
        workflow: Workflow,
        main: Main,
        claude: Vec<ClaudeSlot>,
        gpt: Vec<GptSlot>,
        #[serde(flatten)]
        _legacy: LegacyFields,
    }

    fn general() -> Mode {
        Mode::General
    }
    fn revision() -> Workflow {
        Workflow::Revision
    }

    let mirror = Mirror::deserialize(d)?;
    Ok(Settings {
        mode: mirror.mode,
        workflow: mirror.workflow,
        main: mirror.main,
        claude: mirror.claude,
        gpt: mirror.gpt,
        _legacy: mirror._legacy,
    })
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Inbox<S = Settings> {
    pub nonce: String,
    pub requested_at: String,
    pub settings: S,
}

#[derive(Debug, Serialize)]
pub struct Detail {
    #[serde(flatten)]
    pub state: State,
    pub pending_nonce: Option<String>,
    pub inbox_nonce: Option<String>,
}

fn rfc3339(at: SystemTime) -> String {
    time::OffsetDateTime::from(at)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

#[derive(Debug, Serialize)]
pub struct Summary {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub codex: bool,
    pub session_id: String,
    pub project: Option<String>,
    pub label: String,
    pub updated_at: String,
    pub applied_nonce: Option<String>,
    pub apply_error: Option<String>,
    pub pending_nonce: Option<String>,
    // false: the mod has not mirrored this session yet, so its settings cannot be read or sent.
    pub has_state: bool,
}

pub struct Store {
    home: Option<PathBuf>,
    root: PathBuf,
    /// T3 Code's state database, for the titles of `t3-<thread>` rows.
    t3_db: Option<PathBuf>,
    writer: Mutex<WriterState>,
}

#[derive(Default)]
struct WriterState {
    sessions: BTreeMap<String, WriteSequence>,
}

#[derive(Default)]
struct WriteSequence {
    issued: u64,
    committed: u64,
}

#[derive(Debug)]
pub(crate) struct Superseded;

impl std::fmt::Display for Superseded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a newer request was committed for this session")
    }
}
impl std::error::Error for Superseded {}

pub(crate) fn ordinary(path: &Path, directory: bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink()
        || (directory && !meta.is_dir())
        || (!directory && !meta.is_file())
    {
        return Err(io::Error::other("expected an ordinary file or directory"));
    }
    Ok(())
}

pub(crate) fn read_bytes(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    ordinary(path, false)?;
    let mut bytes = Vec::new();
    File::open(path)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other(format!("file exceeds {limit} bytes")));
    }
    Ok(bytes)
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    limit: usize,
) -> io::Result<T> {
    Ok(serde_json::from_slice(&read_bytes(path, limit)?)?)
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            home: None,
            t3_db: None,
            writer: Mutex::default(),
        }
    }

    pub(crate) fn with_home(root: PathBuf, home: PathBuf) -> Self {
        Self {
            home: Some(home),
            t3_db: crate::t3index::default_db(),
            ..Self::new(root)
        }
    }

    #[cfg(test)]
    fn with_t3_db(mut self, db: PathBuf) -> Self {
        self.t3_db = Some(db);
        self
    }

    fn models(&self) -> crate::models::Models {
        self.home
            .as_deref()
            .map(crate::models::Models::load)
            .unwrap_or_default()
    }

    fn state_path(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_session_id(id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid session_id",
            ));
        }
        ordinary(&self.root.join("state"), true)?;
        Ok(self.root.join("state").join(format!("{id}.json")))
    }

    fn read_state(&self, id: &str) -> io::Result<State> {
        let mut state: State = read_json(&self.state_path(id)?, MAX_STATE_BYTES)?;
        if state.session_id != id {
            return Err(io::Error::other("state session_id does not match filename"));
        }
        state
            .settings
            .normalize(&self.models(), false)
            .map_err(io::Error::other)?;
        Ok(state)
    }

    fn read_inbox(&self, id: &str) -> io::Result<Option<String>> {
        #[derive(Deserialize)]
        struct Incoming {
            nonce: String,
            #[serde(rename = "requested_at")]
            _requested_at: String,
            settings: Option<Settings>,
            profile_request: Option<serde::de::IgnoredAny>,
        }
        let inbox_dir = self.root.join("inbox");
        match ordinary(&inbox_dir, true) {
            Ok(()) => {
                match read_json::<Incoming>(&inbox_dir.join(format!("{id}.json")), MAX_BODY) {
                    Ok(inbox) if inbox.settings.is_some() => Ok(Some(inbox.nonce)),
                    Ok(inbox) if inbox.profile_request.is_some() => Ok(None),
                    Ok(_) => Err(io::Error::other("expected an inbox request")),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(e),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn detail(&self, id: &str) -> io::Result<Detail> {
        let state = self.read_state(id)?;
        let inbox_nonce = self.read_inbox(id)?;
        let pending_nonce = inbox_nonce
            .as_ref()
            .filter(|nonce| Some(*nonce) != state.applied_nonce.as_ref())
            .cloned();
        Ok(Detail {
            state,
            pending_nonce,
            inbox_nonce,
        })
    }

    pub fn list(&self, now: SystemTime) -> io::Result<Vec<Summary>> {
        self.list_with_skips(now, |_| {})
    }

    pub fn list_with_skips(
        &self,
        now: SystemTime,
        skipped: impl FnMut(&str),
    ) -> io::Result<Vec<Summary>> {
        self.list_sessions(None, now, skipped)
    }

    /// The page's session list. With the app index, every session the app lists (its own title,
    /// folder and last activity) joined with the mirrored settings, then mirrors the app no longer
    /// lists only when the index reads nothing; without it, the mirrors alone. Newest first, capped in rows and bytes.
    pub fn list_sessions(
        &self,
        app: Option<&[AppSession]>,
        now: SystemTime,
        skipped: impl FnMut(&str),
    ) -> io::Result<Vec<Summary>> {
        // A session the app lists keeps its settings however long ago its mirror was written.
        let max_age = if app.is_some_and(|app| !app.is_empty()) {
            None
        } else {
            Some(RECENT)
        };
        let mut mirrors = self.mirrors(now, max_age, skipped)?;
        let mut rows = BTreeMap::new();
        let mut keep_newest = |(modified, summary): (SystemTime, Summary)| {
            rows.insert(
                (Reverse(modified), summary.session_id.clone(), summary.codex),
                summary,
            );
            if rows.len() > MAX_SESSION_ROWS {
                rows.pop_last();
            }
        };
        if let Some(app) = app {
            let names = project_names(app.iter().filter(|s| !s.archived).map(|s| s.cwd.as_str()));
            for session in app {
                let mirror = mirrors.remove(&session.session_id);
                if session.archived {
                    continue;
                }
                // Ordered and dated by the app's own last activity: a mirror is rewritten on a reload too.
                let when = session.last_activity;
                let label = if !session.title.is_empty() {
                    session.title.clone()
                } else {
                    format!(
                        "세션 {}",
                        &session.session_id[..8.min(session.session_id.len())]
                    )
                };
                let project = names
                    .get(&normalize(&session.cwd))
                    .cloned()
                    .unwrap_or_default();
                let summary = match mirror {
                    Some((_, m)) => Summary {
                        project: Some(project),
                        label,
                        updated_at: rfc3339(when),
                        ..m
                    },
                    None => Summary {
                        codex: false,
                        session_id: session.session_id.clone(),
                        project: Some(project),
                        label,
                        updated_at: rfc3339(session.last_activity),
                        applied_nonce: None,
                        apply_error: None,
                        pending_nonce: None,
                        has_state: false,
                    },
                };
                keep_newest((when, summary));
            }
        }
        // Mirrors of sessions the app no longer lists (deleted) cannot be opened, so they are left out;
        // only when the index reads nothing (missing folder, a changed format) do mirrors stand alone.
        if app.is_none_or(|app| app.is_empty()) {
            for (_, (modified, summary)) in mirrors {
                keep_newest((modified, summary));
            }
        }
        if let Some(home) = &self.home {
            // T3's database is read only when a T3 thread file is listed.
            let mut t3 = None;
            crate::template::list_sessions(home, |modified, id| {
                let thread = id.strip_prefix("t3-").map(|thread| {
                    let titles = t3.get_or_insert_with(|| {
                        self.t3_db
                            .as_deref()
                            .map(crate::t3index::threads)
                            .unwrap_or_default()
                    });
                    (thread, titles.get(thread).cloned())
                });
                // A thread archived or deleted in T3 cannot be opened there any more.
                if let Some((_, Some(found))) = &thread
                    && found.gone
                {
                    return;
                }
                keep_newest((
                    modified,
                    Summary {
                        codex: true,
                        session_id: id.into(),
                        project: Some(String::new()),
                        label: match thread {
                            // The title T3 shows for the thread.
                            Some((_, Some(found))) if !found.title.is_empty() => {
                                found.title.clone()
                            }
                            Some((thread, _)) => {
                                format!("T3 thread {}", &thread[..thread.len().min(8)])
                            }
                            None => format!("Codex · {id}"),
                        },
                        updated_at: rfc3339(modified),
                        has_state: true,
                        applied_nonce: None,
                        apply_error: None,
                        pending_nonce: None,
                    },
                ));
            })?;
        }
        // Match the compact JSON array emitted by Reply::json, including escapes,
        // UTF-8, both brackets and the commas between complete summaries.
        let mut bytes = 2;
        let mut result = Vec::with_capacity(rows.len());
        for summary in rows.into_values() {
            bytes += serde_json::to_vec(&summary)?.len() + usize::from(!result.is_empty());
            if bytes > MAX_SESSION_LIST_BYTES {
                break;
            }
            result.push(summary);
        }
        Ok(result)
    }

    // Recent mirror files by session id.
    fn mirrors(
        &self,
        now: SystemTime,
        max_age: Option<Duration>,
        mut skipped: impl FnMut(&str),
    ) -> io::Result<HashMap<String, (SystemTime, Summary)>> {
        let mut rows = HashMap::new();
        let dir = self.root.join("state");
        match ordinary(&dir, true) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(rows),
            result => result?,
        }
        let mut keep = |(modified, summary): (SystemTime, Summary)| {
            rows.insert(summary.session_id.clone(), (modified, summary));
        };
        let mut retry = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !valid_session_id(id) {
                continue;
            }
            match self.recent_summary(id, now, max_age) {
                Ok(Some(row)) => keep(row),
                Ok(None) => (),
                Err(_) => retry.push(id.to_owned()),
            }
        }
        if !retry.is_empty() {
            // One backoff for the entire directory, even with many incomplete files.
            thread::sleep(Duration::from_millis(30));
            for id in retry {
                match self.recent_summary(&id, now, max_age) {
                    Ok(Some(row)) => keep(row),
                    Ok(None) => (),
                    Err(_) => skipped(&format!("{id}.json")),
                }
            }
        }
        Ok(rows)
    }

    fn recent_summary(
        &self,
        id: &str,
        now: SystemTime,
        max_age: Option<Duration>,
    ) -> io::Result<Option<(SystemTime, Summary)>> {
        let meta = fs::symlink_metadata(self.state_path(id)?)?;
        if !meta.is_file() {
            return Ok(None);
        }
        let modified = meta.modified()?;
        if max_age.is_some_and(|max| now.duration_since(modified).unwrap_or_default() > max) {
            return Ok(None);
        }
        let detail = self.detail(id)?;
        let state = detail.state;
        Ok(Some((
            modified,
            Summary {
                codex: false,
                session_id: state.session_id,
                project: state.project,
                label: state.label,
                updated_at: state.updated_at,
                applied_nonce: state.applied_nonce,
                apply_error: state.apply_error,
                pending_nonce: detail.pending_nonce,
                has_state: true,
            },
        )))
    }

    pub fn write(&self, id: &str, mut settings: Settings) -> io::Result<String> {
        settings
            .validate_with(&self.models())
            .map_err(io::Error::other)?;
        self.write_with_rename(
            id,
            &settings,
            |src, dest| fs::rename(src, dest),
            thread::sleep,
        )
    }

    fn write_with_rename(
        &self,
        id: &str,
        settings: &Settings,
        mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
        mut backoff: impl FnMut(Duration),
    ) -> io::Result<String> {
        let check_session = || -> io::Result<()> {
            self.read_state(id)?;
            self.read_inbox(id)?;
            Ok(())
        };
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        check_session()?;
        let sequence = writer.sessions.entry(id.to_owned()).or_default();
        sequence.issued = sequence
            .issued
            .checked_add(1)
            .ok_or_else(|| io::Error::other("write sequence exhausted"))?;
        let ticket = sequence.issued;
        let inbox_dir = self.root.join("inbox");
        fs::create_dir_all(&inbox_dir)?;
        ordinary(&inbox_dir, true)?;
        let nonce = random_hex(16)?;
        let inbox = Inbox {
            nonce: nonce.clone(),
            requested_at: timestamp(),
            settings,
        };
        let bytes = serde_json::to_vec(&inbox)?;
        let target = inbox_dir.join(format!("{id}.json"));
        let temp = inbox_dir.join(format!(".{id}.{nonce}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let result = (|| {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            for attempt in 0..6 {
                match rename(&temp, &target) {
                    Ok(()) => {
                        writer.sessions.get_mut(id).unwrap().committed = ticket;
                        return Ok(nonce.clone());
                    }
                    Err(e) if attempt < 5 && retryable(&e) => {
                        drop(writer);
                        backoff(Duration::from_millis(20 << attempt));
                        writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
                        if writer.sessions[id].committed > ticket {
                            return Err(io::Error::other(Superseded));
                        }
                        check_session()?;
                        ordinary(&inbox_dir, true)?;
                    }
                    Err(e) => return Err(e),
                }
            }
            unreachable!()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

fn retryable(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(5 | 32 | 33 | 170))
    }
    #[cfg(not(windows))]
    {
        matches!(error.raw_os_error(), Some(1 | 13 | 16))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_state_and_inbox_normalize_on_read_and_rewrite() {
        use serde_json::json;

        let root = tempfile::tempdir().unwrap();
        let store = Store::new(root.path().into());
        let legacy = json!({"mode":"ai-review","workflow":"crit","air":{},"research":null,
            "study":42,"study_options":[],"profile_request":{},"main":{"model":"opus",
            "effort":"high","fast":false},"claude":[],"gpt":[]});
        for (dir, file) in [
            (
                "state",
                json!({"session_id":"session-01","label":"test","updated_at":"now",
                "research_options":{},"settings":legacy}),
            ),
            (
                "inbox",
                json!({"nonce":"old","requested_at":"now","settings":legacy}),
            ),
        ] {
            fs::create_dir(root.path().join(dir)).unwrap();
            fs::write(
                root.path().join(dir).join("session-01.json"),
                file.to_string(),
            )
            .unwrap();
        }
        let detail = store.detail("session-01").unwrap();
        assert_eq!(detail.pending_nonce.as_deref(), Some("old"));
        let clean = json!({"mode":"general","workflow":"revision","main":legacy["main"],"claude":[],"gpt":[]});
        assert_eq!(serde_json::to_value(&detail.state.settings).unwrap(), clean);
        store.write("session-01", detail.state.settings).unwrap();
        let inbox: serde_json::Value =
            read_json(&root.path().join("inbox/session-01.json"), MAX_BODY).unwrap();
        assert_eq!(inbox["settings"], clean);
    }

    #[test]
    fn older_retry_yields_only_to_a_committed_same_session_write() {
        let dir = tempfile::tempdir().unwrap();
        let id = "session-01";
        let settings = || {
            Settings::parse(br#"{"mode":"general","workflow":"revision","main":{"model":"opus","effort":"high","fast":false},"claude":[],"gpt":[]}"#).unwrap()
        };
        fs::create_dir(dir.path().join("state")).unwrap();
        fs::write(
            dir.path().join("state/session-01.json"),
            serde_json::to_vec(&serde_json::json!({
                "session_id": id, "label":"test", "updated_at":"now", "settings":settings()
            }))
            .unwrap(),
        )
        .unwrap();
        let store = Store::new(dir.path().to_owned());
        for newer_commits in [true, false] {
            let mut newer_nonce = None;
            let mut first_attempt = true;
            let older = store.write_with_rename(
                id,
                &settings(),
                |source, dest| {
                    if std::mem::take(&mut first_attempt) {
                        Err(io::ErrorKind::PermissionDenied.into())
                    } else {
                        fs::rename(source, dest)
                    }
                },
                |_| {
                    if newer_commits {
                        newer_nonce = Some(store.write(id, settings()).unwrap());
                    } else {
                        let failed = store.write_with_rename(
                            id,
                            &settings(),
                            |_, _| Err(io::Error::other("failed rename")),
                            |_| unreachable!(),
                        );
                        assert!(failed.is_err());
                    }
                },
            );
            let expected = if newer_commits {
                assert!(older.unwrap_err().get_ref().unwrap().is::<Superseded>());
                newer_nonce.unwrap()
            } else {
                older.unwrap()
            };
            assert_eq!(store.detail(id).unwrap().inbox_nonce, Some(expected));
            assert_eq!(fs::read_dir(dir.path().join("inbox")).unwrap().count(), 1);
        }
    }

    #[test]
    fn t3_rows_use_the_thread_title_and_skip_gone_threads() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let sessions = home.join("state/bridge/sessions");
        fs::create_dir_all(&sessions).unwrap();
        for id in [
            "t3-aaaaaaaa-1111",
            "t3-bbbbbbbb-2222",
            "t3-cccccccc-3333",
            "t3-dddddddd-4444",
            "codex-sess-1",
        ] {
            fs::write(sessions.join(format!("{id}.json")), "{}").unwrap();
        }
        let db = dir.path().join("statev2.sqlite");
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT, title TEXT,
                   archived_at TEXT, deleted_at TEXT, updated_at TEXT);
                 INSERT INTO orchestration_v2_projection_threads VALUES
                   ('aaaaaaaa-1111', '  My' || char(10) || char(9) || 'thread
', NULL, NULL, '2'),
                   ('bbbbbbbb-2222', 'Deleted thread', NULL, '2026-12-03', '1'),
                   ('dddddddd-4444', 'Archived', '2026-12-03', NULL, '0');",
            )
            .unwrap();
        drop(connection);
        let labels = |store: &Store| {
            let mut rows: Vec<_> = store
                .list_sessions(Some(&[]), SystemTime::now(), |_| {})
                .unwrap()
                .into_iter()
                .map(|row| (row.session_id, row.label))
                .collect();
            rows.sort();
            rows
        };
        let store = Store::with_home(dir.path().join("state"), home.clone()).with_t3_db(db);
        assert_eq!(
            labels(&store),
            [
                ("codex-sess-1".to_owned(), "Codex · codex-sess-1".to_owned()),
                ("t3-aaaaaaaa-1111".to_owned(), "My thread".to_owned()),
                (
                    "t3-cccccccc-3333".to_owned(),
                    "T3 thread cccccccc".to_owned()
                ),
            ]
        );
        // Without a readable database every T3 file keeps the fallback label.
        let missing = Store::with_home(dir.path().join("state"), home)
            .with_t3_db(dir.path().join("missing.sqlite"));
        assert_eq!(labels(&missing).len(), 5);
        assert!(labels(&missing).contains(&(
            "t3-bbbbbbbb-2222".to_owned(),
            "T3 thread bbbbbbbb".to_owned()
        )));
    }
}
