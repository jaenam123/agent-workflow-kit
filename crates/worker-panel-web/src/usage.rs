use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::{self, File, Metadata, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const JSON_LIMIT: u64 = 32 * 1024 * 1024;
const TAIL_LIMIT: u64 = 1024 * 1024;
const RETRY_DELAY: Duration = Duration::from_millis(100);
const GEMINI_NOTE: &str = "Antigravity는 남은 사용량을 PC에 저장하지 않습니다";

pub struct UsageRoots {
    pub t3: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    pub claude: Option<PathBuf>,
}

impl UsageRoots {
    pub(crate) fn from_env() -> Self {
        Self::resolve(|key| std::env::var_os(key))
    }

    fn resolve(get: impl Fn(&str) -> Option<OsString>) -> Self {
        let path = |key| get(key).filter(|s| !s.is_empty()).map(PathBuf::from);
        let profile = path("USERPROFILE");
        Self {
            t3: path("T3CODE_HOME").or_else(|| profile.as_ref().map(|p| p.join(".t3"))),
            codex: path("CODEX_HOME").or_else(|| profile.as_ref().map(|p| p.join(".codex"))),
            claude: path("CLAUDE_CONFIG_DIR").or(profile),
        }
    }
}

pub(crate) struct UsageCache {
    roots: UsageRoots,
    cached: Mutex<Option<(Instant, Arc<Usage>)>>,
}

impl UsageCache {
    pub(crate) fn new(roots: UsageRoots) -> Self {
        Self {
            roots,
            cached: Mutex::new(None),
        }
    }

    pub(crate) fn get(&self) -> Arc<Usage> {
        let mut cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((when, response)) = &*cached
            && when.elapsed() < Duration::from_secs(10)
        {
            return Arc::clone(response);
        }
        let response = Arc::new(collect(&self.roots, OffsetDateTime::now_utc()));
        *cached = Some((Instant::now(), Arc::clone(&response)));
        response
    }
}

#[derive(Serialize)]
pub(crate) struct Usage {
    providers: [Provider; 3],
    generated_at: String,
}

#[derive(Serialize)]
struct Provider {
    id: &'static str,
    name: &'static str,
    available: bool,
    source: Option<&'static str>,
    as_of: Option<String>,
    stale: bool,
    windows: Vec<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'static str>,
}

#[derive(Serialize)]
struct Window {
    id: String,
    kind: &'static str,
    label: String,
    used_percent: f64,
    remaining_percent: f64,
    resets_at: String,
    window_minutes: Option<u64>,
    expired: bool,
}

struct Snapshot {
    source: &'static str,
    at: OffsetDateTime,
    windows: Vec<Window>,
}

impl Snapshot {
    fn new(source: &'static str, at: OffsetDateTime, windows: Vec<Window>) -> Option<Self> {
        (!windows.is_empty() && at.year() >= 0 && at.year() <= 9999).then_some(Self {
            source,
            at,
            windows,
        })
    }
}

fn collect(roots: &UsageRoots, now: OffsetDateTime) -> Usage {
    let provider = |id, name, filename, fallback: Option<Snapshot>, empty_note: &'static str| {
        let limits = roots
            .t3
            .as_ref()
            .and_then(|p| read_json::<T3Cache>(&p.join("caches").join(filename)))
            .and_then(|cache| cache.usage_limits);
        let (t3, note) = match limits {
            Some(T3Limits {
                unavailable: Some(unavailable),
                ..
            }) => (
                None,
                Some(match unavailable.reason.as_str() {
                    "probeFailed" => "probeFailed",
                    "unsupported" => "unsupported",
                    "notSignedIn" => "notSignedIn",
                    _ => "unknown",
                }),
            ),
            Some(limits) => (t3_snapshot(limits, now), None),
            None => (None, None),
        };
        // max_by_key returns the last equal item, so a tie selects T3.
        let selected = fallback.into_iter().chain(t3).max_by_key(|s| s.at);
        Provider {
            id,
            name,
            available: selected.is_some(),
            source: selected.as_ref().map(|s| s.source),
            as_of: selected.as_ref().and_then(|s| s.at.format(&Rfc3339).ok()),
            stale: selected
                .as_ref()
                .is_some_and(|s| now - s.at > time::Duration::minutes(30)),
            note: note.or(selected.is_none().then_some(empty_note)),
            windows: selected.map(|s| s.windows).unwrap_or_default(),
        }
    };
    let unavailable = "로컬 사용량 기록을 읽을 수 없습니다.";
    Usage {
        providers: [
            provider(
                "chatgpt",
                "ChatGPT (Codex)",
                "codex.json",
                roots
                    .codex
                    .as_ref()
                    .and_then(|p| rollouts(&p.join("sessions"), now)),
                unavailable,
            ),
            provider(
                "claude",
                "Claude",
                "claudeAgent.json",
                roots
                    .claude
                    .as_ref()
                    .and_then(|p| claude_snapshot(&p.join(".claude.json"), now)),
                unavailable,
            ),
            provider("gemini", "Gemini", "antigravity.json", None, GEMINI_NOTE),
        ],
        generated_at: now.format(&Rfc3339).expect("representable current time"),
    }
}

fn plain(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

fn plain_directory(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    // Check from the root down before using a path that could cross a junction.
    if let Some(parent) = path.parent()
        && !plain_directory(parent)
    {
        return false;
    }
    #[cfg(windows)]
    if path.parent().is_none() {
        use std::path::{Component, Prefix};
        use windows_sys::Win32::{
            Storage::FileSystem::GetDriveTypeW,
            System::WindowsProgramming::{
                DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE,
            },
        };
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return false;
        };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
            return false;
        };
        let drive = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: drive is a NUL-terminated UTF-16 drive root for the duration of the call.
        let kind = unsafe { GetDriveTypeW(drive.as_ptr()) };
        if !matches!(
            kind,
            DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK | DRIVE_CDROM
        ) {
            return false;
        }
    }
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && plain(&m))
}

fn regular_file(path: &Path) -> Option<File> {
    if !plain_directory(path.parent()?) {
        return None;
    }
    let regular = |m: &Metadata| m.is_file() && plain(m);
    if !regular(&fs::symlink_metadata(path).ok()?) {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    regular(&file.metadata().ok()?).then_some(file)
}

// Deserialization skips unknown keys, including account details and credit balances.
fn parse_record<T: DeserializeOwned>(bytes: &[u8]) -> serde_json::Result<T> {
    // Serde structs also accept positional arrays. Only named JSON records are sources.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(serde::de::Error::custom("expected an object"));
    }
    serde_json::from_slice(bytes)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    retry_parse(|| {
        let file = regular_file(path)?;
        let len = file.metadata().ok()?.len();
        if len > JSON_LIMIT {
            return None;
        }
        let mut bytes = Vec::new();
        (&file).take(JSON_LIMIT).read_to_end(&mut bytes).ok()?;
        if file.metadata().ok()?.len() > JSON_LIMIT {
            return None;
        }
        drop(file);
        Some(parse_record(&bytes))
    })
}

fn retry_parse<T>(mut read: impl FnMut() -> Option<serde_json::Result<T>>) -> Option<T> {
    match read()? {
        Ok(value) => Some(value),
        Err(_) => {
            std::thread::sleep(RETRY_DELAY);
            read()?.ok()
        }
    }
}

fn iso(value: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value, &Rfc3339).ok()
}

struct WindowType<'a> {
    id: &'a str,
    kind: &'a str,
    suffix: Option<&'a str>,
    minutes: Option<u64>,
}

impl WindowType<'_> {
    fn window(self, used: f64, reset: OffsetDateTime, now: OffsetDateTime) -> Option<Window> {
        let (kind, label) = match (self.kind, self.minutes) {
            ("session", _) | (_, Some(300)) => ("session", "5시간"),
            ("weekly", _) | (_, Some(10080)) => ("weekly", "주간"),
            _ => ("other", "기타"),
        };
        let suffix: String = self
            .suffix
            .unwrap_or_default()
            .trim()
            .chars()
            // escape_debug also escapes printable ASCII quotes and backslashes.
            .filter(|c| c.is_ascii_graphic() || c.escape_debug().count() == 1)
            .take(40)
            .collect();
        let label = match suffix.trim() {
            "" => label.to_owned(),
            suffix => format!("{label} · {suffix}"),
        };
        let used_percent = used.clamp(0., 100.);
        Some(Window {
            id: self.id.into(),
            kind,
            label,
            used_percent,
            remaining_percent: 100. - used_percent,
            resets_at: reset.format(&Rfc3339).ok()?,
            window_minutes: self.minutes,
            expired: reset <= now,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3Cache {
    usage_limits: Option<T3Limits>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3Limits {
    checked_at: Option<String>,
    unavailable: Option<T3Unavailable>,
    #[serde(default)]
    windows: Vec<T3Window>,
}
#[derive(Deserialize)]
struct T3Unavailable {
    reason: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3Window {
    kind: String,
    label: Option<String>,
    used_percent: Option<f64>,
    resets_at: Option<String>,
    window_duration_mins: Option<u64>,
}

fn t3_snapshot(limits: T3Limits, now: OffsetDateTime) -> Option<Snapshot> {
    let windows = limits
        .windows
        .into_iter()
        .enumerate()
        .filter_map(|(index, w)| {
            WindowType {
                id: &format!("t3-{index}"),
                kind: &w.kind,
                minutes: w.window_duration_mins,
                suffix: w
                    .label
                    .as_deref()
                    .and_then(|s| s.split_once('·'))
                    .map(|(_, suffix)| suffix),
            }
            .window(w.used_percent?, iso(w.resets_at.as_deref()?)?, now)
        })
        .take(8)
        .collect();
    Snapshot::new("t3", iso(limits.checked_at.as_deref()?)?, windows)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeCache {
    cached_usage_utilization: Option<ClaudeUsage>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeUsage {
    fetched_at_ms: i64,
    utilization: ClaudeWindows,
}
#[derive(Deserialize)]
struct ClaudeWindows {
    five_hour: Option<ClaudeWindow>,
    seven_day: Option<ClaudeWindow>,
    seven_day_opus: Option<ClaudeWindow>,
    seven_day_sonnet: Option<ClaudeWindow>,
}
#[derive(Deserialize)]
struct ClaudeWindow {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

fn claude_snapshot(path: &Path, now: OffsetDateTime) -> Option<Snapshot> {
    let usage = read_json::<ClaudeCache>(path)?.cached_usage_utilization?;
    let at = OffsetDateTime::from_unix_timestamp_nanos(i128::from(usage.fetched_at_ms) * 1_000_000)
        .ok()?;
    let w = usage.utilization;
    let windows = [
        ("five_hour", 300, None, w.five_hour),
        ("seven_day", 10080, None, w.seven_day),
        ("seven_day_opus", 10080, Some("Opus"), w.seven_day_opus),
        (
            "seven_day_sonnet",
            10080,
            Some("Sonnet"),
            w.seven_day_sonnet,
        ),
    ]
    .into_iter()
    .filter_map(|(id, minutes, suffix, value)| {
        let value = value?;
        WindowType {
            id,
            kind: "",
            minutes: Some(minutes),
            suffix,
        }
        .window(value.utilization?, iso(value.resets_at.as_deref()?)?, now)
    })
    .collect();
    Snapshot::new("claude-cache", at, windows)
}

// Fixed-width YYYY/MM/DD names sort chronologically. Stop descending as soon as two dates are found.
fn dated_dirs(parent: &Path, digits: usize, max: u32) -> Vec<(u32, PathBuf)> {
    if !plain_directory(parent) {
        return vec![];
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return vec![];
    };
    let mut result: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if name.len() != digits || !name.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let n = name.parse().ok()?;
            let meta = fs::symlink_metadata(entry.path()).ok()?;
            ((1..=max).contains(&n) && meta.is_dir() && plain(&meta)).then(|| (n, entry.path()))
        })
        .collect();
    result.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
    result
}

fn newest_days(sessions: &Path) -> Vec<PathBuf> {
    let mut days = Vec::new();
    for (year, y) in dated_dirs(sessions, 4, 9999) {
        for (month, m) in dated_dirs(&y, 2, 12) {
            let month = time::Month::try_from(month as u8).expect("validated month");
            for (_, d) in dated_dirs(&m, 2, u32::from(month.length(year as i32))) {
                days.push(d);
                if days.len() == 2 {
                    return days;
                }
            }
        }
    }
    days
}

fn rollouts(sessions: &Path, now: OffsetDateTime) -> Option<Snapshot> {
    let mut newest = BTreeSet::new();
    for day in newest_days(sessions) {
        if !plain_directory(&day) {
            continue;
        }
        let Ok(entries) = fs::read_dir(day) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name
                .to_str()
                .is_some_and(|s| s.starts_with("rollout-") && s.ends_with(".jsonl"))
            {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_file()
                && plain(&meta)
                && let Ok(mtime) = meta.modified()
            {
                newest.insert((mtime, path));
                if newest.len() > 5 {
                    newest.pop_first();
                }
            }
        }
    }
    newest
        .into_iter()
        .filter_map(|(_, path)| rollout_snapshot(&path, now))
        .max_by_key(|s| s.at)
}

#[derive(Deserialize)]
struct RolloutLine {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    payload: Option<RolloutPayload>,
}
#[derive(Deserialize)]
struct RolloutPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    rate_limits: Option<RolloutLimits>,
}
#[derive(Deserialize)]
struct RolloutLimits {
    primary: Option<RolloutWindow>,
    secondary: Option<RolloutWindow>,
}
#[derive(Deserialize)]
struct RolloutWindow {
    used_percent: Option<f64>,
    window_minutes: Option<u64>,
    resets_at: Option<i64>,
}

impl RolloutLine {
    fn snapshot(self, now: OffsetDateTime) -> Option<Snapshot> {
        let payload = self.payload?;
        if self.kind != "event_msg" || payload.kind.as_deref() != Some("token_count") {
            return None;
        }
        let limits = payload.rate_limits?;
        let windows = [("primary", limits.primary), ("secondary", limits.secondary)]
            .into_iter()
            .filter_map(|(id, w)| {
                let w = w?;
                WindowType {
                    id,
                    kind: "",
                    minutes: w.window_minutes,
                    suffix: None,
                }
                .window(
                    w.used_percent?,
                    OffsetDateTime::from_unix_timestamp(w.resets_at?).ok()?,
                    now,
                )
            })
            .collect();
        Snapshot::new("codex-rollout", iso(self.timestamp.as_deref()?)?, windows)
    }
}

fn rollout_snapshot(path: &Path, now: OffsetDateTime) -> Option<Snapshot> {
    for attempt in 0..2 {
        let mut file = regular_file(path)?;
        let start = file.metadata().ok()?.len().saturating_sub(TAIL_LIMIT);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut bytes = Vec::new();
        file.take(TAIL_LIMIT).read_to_end(&mut bytes).ok()?;
        let mut lines = bytes.split(|&b| b == b'\n');
        // A tail starting mid-file has no verified line boundary until its first newline.
        if start > 0 {
            lines.next();
        }
        let mut malformed = false;
        for line in lines
            .rev()
            .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
        {
            match parse_record::<RolloutLine>(line) {
                Ok(event) => {
                    if let Some(snapshot) = event.snapshot(now) {
                        return Some(snapshot);
                    }
                }
                Err(_) => malformed = true,
            }
        }
        if !malformed || attempt == 1 {
            break;
        }
        std::thread::sleep(RETRY_DELAY);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{fs::FileTimes, io::Write, time::SystemTime};
    use tempfile::tempdir;

    const AS_OF: &str = "2026-12-03T13:37:57.180Z";
    const RESET: &str = "2026-12-10T10:25:57Z";
    const PRIVATE: &str = "private-fixture-value";

    fn roots(root: &Path) -> UsageRoots {
        UsageRoots::resolve(|key| (key == "USERPROFILE").then(|| root.as_os_str().to_owned()))
    }

    fn write(path: &Path, data: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn cache(at: &str) -> Value {
        json!({"account":{"email":PRIVATE}, "usageLimits":{
            "checkedAt":at, "resetCredits":{"balance":PRIVATE},
            "windows":[{"id":"seven_day_fable","kind":"weekly","label":"Weekly · Fable",
                "usedPercent":4,"resetsAt":RESET,"windowDurationMins":10080}]
        }})
    }

    fn token(at: &str, used: f64) -> Value {
        json!({"type":"event_msg","timestamp":at,"payload":{"type":"token_count","rate_limits":{
            "primary":{"used_percent":used,"window_minutes":300,"resets_at":iso(RESET).unwrap().unix_timestamp()},
            "secondary":{"used_percent":101,"window_minutes":10080,"resets_at":0},
            "credits":{"remaining":PRIVATE},"plan_type":PRIVATE
        }}})
    }

    fn claude(at: OffsetDateTime) -> Value {
        let weekly = json!({"utilization":32.5,"resets_at":RESET});
        json!({"oauthAccount":{"emailAddress":PRIVATE},"cachedUsageUtilization":{
            "fetchedAtMs":(at.unix_timestamp_nanos()/1_000_000) as i64,
            "utilization":{"five_hour":{"utilization":-4,"resets_at":AS_OF},"seven_day":weekly,
                "seven_day_opus":weekly,"seven_day_sonnet":null,"unknown_limit":PRIVATE}
        }})
    }

    #[test]
    fn roots_use_independent_overrides_and_profile_defaults() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let defaults = roots(root);
        assert_eq!(defaults.t3, Some(root.join(".t3")));
        assert_eq!(defaults.codex, Some(root.join(".codex")));
        assert_eq!(defaults.claude.as_deref(), Some(root));
        let overrides = UsageRoots::resolve(|key| Some(root.join(key).into_os_string()));
        assert_eq!(overrides.t3, Some(root.join("T3CODE_HOME")));
        assert_eq!(overrides.codex, Some(root.join("CODEX_HOME")));
        assert_eq!(overrides.claude, Some(root.join("CLAUDE_CONFIG_DIR")));
        let missing = UsageRoots::resolve(|_| None);
        assert!(missing.t3.is_none() && missing.codex.is_none() && missing.claude.is_none());
    }

    #[test]
    fn projects_only_usage_fields_from_all_sources() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let now =
            iso(AS_OF).unwrap() + time::Duration::minutes(30) + time::Duration::milliseconds(1);
        write(
            &root.join(".t3/caches/antigravity.json"),
            cache(AS_OF).to_string(),
        );
        write(
            &root.join(".claude.json"),
            claude(iso(AS_OF).unwrap()).to_string(),
        );
        let path = root.join(".codex/sessions/2026/12/03/rollout-first.jsonl");
        let mut unrelated = token(RESET, 83.);
        unrelated["payload"]["type"] = json!("unrelated");
        write(
            &path,
            format!(
                "{}\n{}\n{}\n{}",
                token(AS_OF, 80.),
                token(AS_OF, 4.),
                unrelated,
                r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":null}}"#
            ),
        );
        let response = collect(&roots(root), now);
        let [gpt, claude, gemini] = &response.providers;
        assert_eq!(gpt.source, Some("codex-rollout"));
        assert_eq!(gpt.windows[0].remaining_percent, 96.);
        assert_eq!(gpt.windows[0].label, "5시간");
        assert_eq!(gpt.windows[1].used_percent, 100.);
        assert!(gpt.windows[1].expired && !gpt.windows[0].expired);
        assert_eq!(claude.source, Some("claude-cache"));
        assert_eq!(claude.windows.len(), 3);
        assert_eq!(claude.windows[0].remaining_percent, 100.);
        assert_eq!(claude.windows[2].label, "주간 · Opus");
        assert_eq!(claude.windows[2].remaining_percent, 67.5);
        assert_eq!(gemini.source, Some("t3"));
        assert_eq!(gemini.windows[0].label, "주간 · Fable");
        assert!(response.providers.iter().all(|p| p.stale && p.available));
        let serialized = serde_json::to_string(&response).unwrap();
        for sensitive in [
            PRIVATE,
            "credits",
            "resetCredits",
            "plan_type",
            "account",
            "oauthAccount",
            "email",
            "unknown_limit",
        ] {
            assert!(!serialized.contains(sensitive), "{sensitive}");
        }
    }

    #[test]
    fn freshest_valid_snapshot_wins_and_ties_prefer_t3() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let at = iso(AS_OF).unwrap();
        write(&root.join(".claude.json"), claude(at).to_string());
        write(
            &root.join(".codex/sessions/2026/12/03/rollout-1.jsonl"),
            token(AS_OF, 2.).to_string(),
        );
        write(
            &root.join(".t3/caches/antigravity.json"),
            r#"{"account":{},"usageLimits":null}"#,
        );
        let roots = roots(root);
        for (stamp, t3_wins) in [
            ("2026-12-03T13:37:57Z", false),
            (AS_OF, true),
            (RESET, true),
        ] {
            for name in ["codex.json", "claudeAgent.json"] {
                write(
                    &root.join(".t3/caches").join(name),
                    cache(stamp).to_string(),
                );
            }
            let [gpt, claude, gemini] = collect(&roots, at + time::Duration::minutes(30)).providers;
            assert_eq!(
                gpt.source,
                Some(if t3_wins { "t3" } else { "codex-rollout" })
            );
            assert_eq!(
                claude.source,
                Some(if t3_wins { "t3" } else { "claude-cache" })
            );
            assert!(!gpt.stale && !claude.stale);
            assert!(!gemini.available && gemini.windows.is_empty());
            assert_eq!(gemini.note, Some(GEMINI_NOTE));
        }
        write(
            &root.join(".t3/caches/codex.json"),
            cache("invalid date").to_string(),
        );
        assert_eq!(
            collect(&roots, at).providers[0].source,
            Some("codex-rollout")
        );
    }

    #[test]
    fn t3_unavailable_explains_the_reason_and_uses_any_valid_fallback() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let at = iso(AS_OF).unwrap();
        for (file, reason) in [
            ("claudeAgent.json", "probeFailed"),
            ("antigravity.json", "unsupported"),
        ] {
            write(
                &root.join(".t3/caches").join(file),
                json!({"usageLimits":{
                    "checkedAt":RESET,"windows":[],"unavailable":{"reason":reason}
                }})
                .to_string(),
            );
        }
        write(
            &root.join(".t3/caches/t3-write-staging/codex.json"),
            cache(RESET).to_string(),
        );
        write(&root.join(".claude.json"), claude(at).to_string());
        let [gpt, claude, gemini] = collect(&roots(root), at).providers;
        assert!(!gpt.available && !gemini.available);
        assert!(claude.available);
        assert_eq!(claude.source, Some("claude-cache"));
        assert_eq!(claude.note, Some("probeFailed"));
        assert_eq!(gemini.note, Some("unsupported"));
        for (reason, code) in [("notSignedIn", "notSignedIn"), (PRIVATE, "unknown")] {
            write(
                &root.join(".t3/caches/codex.json"),
                json!({"usageLimits":{"unavailable":{"reason":reason}}}).to_string(),
            );
            assert_eq!(collect(&roots(root), at).providers[0].note, Some(code));
        }
    }

    #[test]
    fn t3_limits_valid_windows_and_projects_only_printable_label_characters() {
        let dir = tempdir().unwrap();
        let mut input = cache(AS_OF);
        let mut window = input["usageLimits"]["windows"][0].clone();
        window["id"] = json!(PRIVATE);
        window["label"] = json!(format!("Weekly · 가\n\u{202e}🙂{}", "한".repeat(45)));
        let mut windows = vec![window; 11];
        windows[0]["resetsAt"] = json!("invalid");
        windows[2]["label"] = json!("Weekly · \u{7f}\u{200b}");
        input["usageLimits"]["windows"] = json!(windows);
        write(&dir.path().join(".t3/caches/codex.json"), input.to_string());
        let usage = collect(&roots(dir.path()), iso(AS_OF).unwrap());
        let windows = &usage.providers[0].windows;
        assert_eq!(windows.len(), 8);
        assert_eq!(windows[0].label, format!("주간 · 가🙂{}", "한".repeat(38)));
        assert_eq!(windows[1].label, "주간");
        assert_eq!(windows[7].id, "t3-8");
        assert!(!serde_json::to_string(&usage).unwrap().contains(PRIVATE));
    }

    #[test]
    fn malformed_json_retries_once_then_fails_locally_or_recovers() {
        assert!(
            parse_record::<T3Cache>(json!([cache(AS_OF)["usageLimits"]]).to_string().as_bytes())
                .is_err()
        );
        for malformed in ["{", "not json"] {
            let mut calls = 0;
            let outcome = retry_parse(|| {
                calls += 1;
                Some(serde_json::from_str::<Value>(malformed))
            });
            assert_eq!(calls, 2);
            assert!(outcome.is_none());
        }
        let mut samples = ["{", "{}"].into_iter();
        assert_eq!(
            retry_parse(|| Some(serde_json::from_str::<Value>(samples.next()?))),
            Some(json!({}))
        );
        let dir = tempdir().unwrap();
        write(
            &dir.path().join(".t3/caches/codex.json"),
            r#"{"usageLimits":{"#,
        );
        write(
            &dir.path().join(".claude.json"),
            claude(iso(AS_OF).unwrap()).to_string(),
        );
        let [gpt, claude, _] = collect(&roots(dir.path()), iso(AS_OF).unwrap()).providers;
        assert!(!gpt.available && gpt.note.is_some());
        assert!(claude.available);
    }

    #[test]
    fn newest_two_dates_and_five_mtimes_bound_rollout_search() {
        let dir = tempdir().unwrap();
        let sessions = dir.path();
        let now = iso(AS_OF).unwrap();
        let add = |day: &str, name, stamp, mtime: u64| {
            let path = sessions.join(day).join(format!("rollout-{name}.jsonl"));
            write(&path, token(stamp, mtime as f64).to_string());
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(
                    FileTimes::new()
                        .set_modified(SystemTime::now() - Duration::from_secs(100 - mtime)),
                )
                .unwrap();
        };
        add("2025/12/30", 0, RESET, 99); // Third day, regardless of file mtime.
        add("2025/12/31", 1, RESET, 1); // Sixth most recently modified.
        add("2025/12/31", 2, AS_OF, 2); // Freshest qualifying event among the five.
        for n in 3..=6 {
            add("2026/01/01", n, "2025-12-31T00:00:00Z", n);
        }
        assert_eq!(rollouts(sessions, now).unwrap().windows[0].used_percent, 2.);
    }

    #[test]
    fn bounded_reads_skip_old_rollout_bytes_and_oversized_claude_config() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("rollout-tail.jsonl");
        let now = iso(AS_OF).unwrap();
        let mut file = File::create(&path).unwrap();
        writeln!(file, "{}", token(AS_OF, 10.)).unwrap();
        file.write_all(&vec![b'x'; TAIL_LIMIT as usize]).unwrap();
        writeln!(file, "\n{{}}").unwrap();
        assert!(rollout_snapshot(&path, now).is_none());
        writeln!(file, "{}", token(RESET, 20.)).unwrap();
        assert_eq!(
            rollout_snapshot(&path, now).unwrap().windows[0].used_percent,
            20.
        );
        let path = dir.path().join(".claude.json");
        let mut file = File::create(&path).unwrap();
        write!(file, "{}", claude(now)).unwrap();
        let padding = vec![b' '; 1024 * 1024];
        for _ in 0..32 {
            file.write_all(&padding).unwrap();
        }
        assert!(claude_snapshot(&path, now).is_none());
        assert!(regular_file(dir.path()).is_none());
    }

    #[test]
    fn cache_expires_after_ten_seconds() {
        let dir = tempdir().unwrap();
        let cache_store = UsageCache::new(roots(dir.path()));
        let initial = cache_store.get();
        write(
            &dir.path().join(".t3/caches/codex.json"),
            cache(AS_OF).to_string(),
        );
        assert!(Arc::ptr_eq(&initial, &cache_store.get()));
        cache_store.cached.lock().unwrap().as_mut().unwrap().0 -= Duration::from_secs(10);
        assert!(cache_store.get().providers[0].available);
    }
}
