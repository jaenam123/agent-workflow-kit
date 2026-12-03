use crate::{models::Models, settings::Effort};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const OVERRIDES: &str = "state/panel/preset-overrides.json";
const SELECTED: &str = "panel/preset.json";
type Overrides = BTreeMap<String, Value>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub name: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Preset {
    main_provider: String,
    main_model: String,
    main_effort: Effort,
    claude_slots: Vec<String>,
    gpt_slots: Vec<String>,
    debate_max_rounds: u32,
    reviewers: u32,
    critic_policy: CriticPolicy,
    study_cross_solve_rate: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_compact_window: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum CriticPolicy {
    Always,
    OnDisagreement,
    Optional,
}

fn invalid(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}

impl Preset {
    fn validate(&self) -> io::Result<()> {
        if self.reviewers == 0 {
            return Err(invalid("reviewers must be at least 1"));
        }
        if !(1..=3).contains(&self.debate_max_rounds) {
            return Err(invalid("debate_max_rounds must be between 1 and 3"));
        }
        if self.claude_slots.is_empty() && self.gpt_slots.is_empty() {
            return Err(invalid("cross review requires a worker slot"));
        }
        if !matches!(self.main_provider.as_str(), "claude" | "gpt") {
            return Err(invalid("unknown main_provider"));
        }
        if !(0.0..=1.0).contains(&self.study_cross_solve_rate) {
            return Err(invalid("study_cross_solve_rate must be between 0 and 1"));
        }
        Ok(())
    }

    fn load(path: &Path) -> io::Result<Self> {
        let preset: Self = read(path)?;
        preset.validate()?;
        Ok(preset)
    }
}

#[derive(Deserialize)]
struct SavedPreset {
    name: String,
    #[serde(flatten)]
    preset: Preset,
}

fn valid(name: &str) -> bool {
    !name.eq_ignore_ascii_case("models")
        && !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn installed_files(home: &Path) -> io::Result<BTreeMap<String, PathBuf>> {
    let mut files = BTreeMap::new();
    match fs::read_dir(home.join("presets")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        entries => {
            for entry in entries? {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_file()
                    && path.extension().is_some_and(|e| e == "toml")
                    && let Some(name) = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .filter(|s| valid(s))
                {
                    files.insert(name.to_owned(), path);
                }
            }
        }
    }
    Ok(files)
}

fn installed(home: &Path, name: &str) -> io::Result<Preset> {
    if !valid(name) {
        return Err(invalid("invalid preset name"));
    }
    let files = installed_files(home)?;
    Preset::load(
        files
            .get(name)
            .ok_or_else(|| invalid("preset is not installed"))?,
    )
}

// Check the panel-owned directories as well as the final file before following a path.
fn directory(path: &Path, create: bool) -> io::Result<()> {
    if create {
        match fs::create_dir(path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            result => result?,
        }
    }
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(io::Error::other("expected a panel directory"));
    }
    Ok(())
}

fn state_directory(home: &Path, create: bool) -> io::Result<()> {
    directory(&home.join("state"), create)?;
    directory(&home.join("state/panel"), create)
}

fn ordinary(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    ordinary(path)?;
    serde_json::from_slice(&fs::read(path)?).map_err(invalid)
}

fn read_overrides(home: &Path) -> io::Result<Overrides> {
    match state_directory(home, false).and_then(|()| read_json(&home.join(OVERRIDES))) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Overrides::new()),
        result => result,
    }
}

fn store_warning(e: &io::Error) -> String {
    format!("프리셋 수정값을 읽을 수 없습니다. 전체 초기화로 저장소를 복구할 수 있습니다. ({e})")
}

fn usable_overrides(home: &Path) -> (Overrides, Option<String>) {
    match read_overrides(home) {
        Ok(mut entries) => {
            let count = entries.len();
            entries.retain(|name, _| valid(name));
            let warning = (entries.len() != count)
                .then(|| "이름이 잘못된 프리셋 수정값을 건너뛰었습니다.".into());
            (entries, warning)
        }
        Err(e) => (Overrides::new(), Some(store_warning(&e))),
    }
}

fn selected(home: &Path) -> io::Result<Option<String>> {
    match directory(&home.join("panel"), false)
        .and_then(|()| read_json::<SavedPreset>(&home.join(SELECTED)))
    {
        Ok(saved) => {
            if !valid(&saved.name) {
                return Err(invalid("invalid saved preset name"));
            }
            saved.preset.validate()?;
            Ok(Some(saved.name))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn read<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    ordinary(path)?;
    toml::from_str(&fs::read_to_string(path)?).map_err(invalid)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelOverride {
    main_provider: String,
    main_model: String,
    main_effort: Effort,
    claude_slots: Vec<String>,
    gpt_slots: Vec<String>,
}

fn merge(installed: &Preset, fields: ModelOverride, models: &Models) -> io::Result<Preset> {
    let preset = Preset {
        main_provider: fields.main_provider,
        main_model: fields.main_model,
        main_effort: fields.main_effort,
        claude_slots: fields.claude_slots,
        gpt_slots: fields.gpt_slots,
        ..installed.clone()
    };
    preset.validate()?;
    for (provider, slots, choices) in [
        ("claude", &preset.claude_slots, &models.claude),
        ("gpt", &preset.gpt_slots, &models.gpt),
    ] {
        if slots.len() > 6 {
            return Err(invalid(format!("{provider} allows at most 6 worker slots")));
        }
        let main = (provider == preset.main_provider).then_some(&preset.main_model);
        for alias in slots.iter().chain(main) {
            if !choices.contains_key(alias) {
                return Err(invalid(format!("unknown {provider} model alias: {alias}")));
            }
        }
    }
    Ok(preset)
}

fn effective(
    installed: &Preset,
    entry: Option<&Value>,
    models: &Models,
) -> (Preset, Option<String>) {
    if let Some(entry) = entry {
        let merged = crate::settings::check_object(entry, "override", &["main_effort"])
            .map_err(invalid)
            .and_then(|()| serde_json::from_value(entry.clone()).map_err(invalid))
            .and_then(|fields| merge(installed, fields, models));
        match merged {
            Ok(preset) => return (preset, None),
            Err(e) => {
                return (
                    installed.clone(),
                    Some(format!(
                        "저장된 수정값 대신 설치 기본값을 사용합니다. ({e})"
                    )),
                );
            }
        }
    }
    (installed.clone(), None)
}

pub fn list(home: &Path) -> io::Result<Value> {
    let files = installed_files(home)?;
    let names: Vec<_> = files.keys().collect();
    let models = Models::load(home);
    let (mut overrides, warning) = usable_overrides(home);
    let mut presets = BTreeMap::new();
    for (name, path) in &files {
        let installed = Preset::load(path)?;
        let entry = overrides.remove(name);
        let (effective, warning) = effective(&installed, entry.as_ref(), &models);
        let mut details = json!({"installed": installed, "effective": effective,
            "overridden": entry.is_some() && warning.is_none()});
        if let Some(warning) = warning {
            details["warning"] = json!(warning);
        }
        presets.insert(name.clone(), details);
    }
    for name in overrides.into_keys() {
        presets.insert(
            name,
            json!({"installed":null,"effective":null,"overridden":false,
            "warning":"preset is no longer installed"}),
        );
    }
    Ok(
        json!({"names":names,"selected":selected(home)?,"presets":presets,"models":models,"warning":warning}),
    )
}

impl Preset {
    fn resolved(mut self, name: &str, models: &Models) -> io::Result<Value> {
        let resolve = |provider: &str, alias: &str| -> io::Result<String> {
            let key = models.key(provider, alias).map_err(invalid)?;
            let table = if provider == "claude" {
                &models.claude
            } else {
                &models.gpt
            };
            Ok(table[key].clone())
        };
        self.main_model = resolve(&self.main_provider, &self.main_model)?;
        for (provider, slots) in [
            ("claude", &mut self.claude_slots),
            ("gpt", &mut self.gpt_slots),
        ] {
            for slot in slots {
                *slot = resolve(provider, slot)?;
            }
        }
        let mut value = serde_json::to_value(self)?;
        value["name"] = json!(name);
        value.sort_all_objects();
        Ok(value)
    }
}

fn check_destination(path: &Path) -> io::Result<()> {
    match ordinary(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn writer_lock(home: &Path) -> io::Result<fs::File> {
    // Applying an installed preset must also work when state/panel is unreadable.
    directory(&home.join("panel"), true)?;
    let path = home.join("panel/preset-overrides.lock");
    check_destination(&path)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

fn stage(path: &Path, value: &impl Serialize) -> io::Result<tempfile::NamedTempFile> {
    check_destination(path)?;
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().expect("panel file has a parent"))?;
    serde_json::to_writer_pretty(&mut temp, value)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    Ok(temp)
}

impl Selection {
    pub fn apply(&self, home: &Path) -> io::Result<Value> {
        let installed = installed(home, &self.name)?;
        let _lock = writer_lock(home)?;
        let models = Models::load(home);
        let (overrides, store_warning) = usable_overrides(home);
        let (preset, entry_warning) = effective(&installed, overrides.get(&self.name), &models);
        let mut value = preset.resolved(&self.name, &models)?;
        let dest = home.join(SELECTED);
        stage(&dest, &value)?.persist(dest)?;
        let warnings: Vec<_> = store_warning.into_iter().chain(entry_warning).collect();
        if !warnings.is_empty() {
            value["warning"] = json!(warnings.join(" "));
        }
        Ok(value)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    name: Option<String>,
    reset: Option<bool>,
    reset_all: Option<bool>,
    main_provider: Option<String>,
    main_model: Option<String>,
    main_effort: Option<Effort>,
    claude_slots: Option<Vec<String>>,
    gpt_slots: Option<Vec<String>>,
}

fn selection_change(
    home: &Path,
    name: &str,
    preset: Preset,
    models: &Models,
    reset: bool,
) -> io::Result<(Option<Value>, Option<String>)> {
    if selected(home)?.as_deref() != Some(name) {
        return Ok((None, None));
    }
    match preset.resolved(name, models) {
        Ok(value) if reset && read_json::<Value>(&home.join(SELECTED))? == value => {
            Ok((None, None))
        }
        Ok(value) => Ok((Some(value), None)),
        Err(e) if reset => Ok((
            None,
            Some(format!(
                "설치 기본값의 모델을 찾을 수 없어 다시 적용하지 못했습니다. ({e})"
            )),
        )),
        Err(e) => Err(e),
    }
}

fn editable_overrides(home: &Path) -> io::Result<Overrides> {
    read_overrides(home).map_err(|e| io::Error::new(io::ErrorKind::ResourceBusy, store_warning(&e)))
}

pub(crate) fn update(home: &Path, bytes: &[u8]) -> io::Result<Value> {
    let shape: Value = serde_json::from_slice(bytes).map_err(invalid)?;
    let object = shape
        .as_object()
        .ok_or_else(|| invalid("expected an object"))?;
    let request: Save = serde_json::from_slice(bytes).map_err(invalid)?;
    let path = home.join(OVERRIDES);
    if object.contains_key("reset_all") {
        if request.reset_all != Some(true) || object.len() != 1 {
            return Err(invalid("reset_all requires only reset_all: true"));
        }
        let _lock = writer_lock(home)?;
        state_directory(home, true)?;
        stage(&path, &Overrides::new())?.persist(path)?;
        return Ok(json!({"reset_all":true,"reapplied":false}));
    }
    let name = request.name.ok_or_else(|| invalid("missing preset name"))?;
    let installed = installed(home, &name)?;
    let models = Models::load(home);
    let reset = object.contains_key("reset");
    if reset {
        if request.reset != Some(true) || object.len() != 2 {
            return Err(invalid("reset requires only name and reset: true"));
        }
        // An untouched installation does not even need a lock file for a no-op.
        if !editable_overrides(home)?.contains_key(&name) {
            let (change, warning) =
                selection_change(home, &name, installed.clone(), &models, true)?;
            if change.is_none() {
                return Ok(json!({"name":name,"reapplied":false,"warning":warning}));
            }
        }
    }
    let _lock = writer_lock(home)?;
    let old = editable_overrides(home)?;
    let mut overrides = old.clone();
    let preset = if reset {
        overrides.remove(&name);
        installed
    } else {
        crate::settings::check_object(&shape, "override", &["main_effort"]).map_err(invalid)?;
        let fields = ModelOverride {
            main_provider: request
                .main_provider
                .ok_or_else(|| invalid("missing main_provider"))?,
            main_model: request
                .main_model
                .ok_or_else(|| invalid("missing main_model"))?,
            main_effort: request
                .main_effort
                .ok_or_else(|| invalid("missing main_effort"))?,
            claude_slots: request
                .claude_slots
                .ok_or_else(|| invalid("missing claude_slots"))?,
            gpt_slots: request
                .gpt_slots
                .ok_or_else(|| invalid("missing gpt_slots"))?,
        };
        let entry = serde_json::to_value(&fields)?;
        let preset = merge(&installed, fields, &models)?;
        overrides.insert(name.clone(), entry);
        preset
    };
    let (change, warning) = selection_change(home, &name, preset, &models, reset)?;
    let reapply = change.is_some();
    let selection_path = home.join(SELECTED);
    let selection = change.map(|v| stage(&selection_path, &v)).transpose()?;
    let store_changed = overrides != old;
    if store_changed {
        state_directory(home, true)?;
        stage(&path, &overrides)?.persist(&path)?;
    }
    if let Some(selection) = selection {
        persist_selection(
            selection,
            &selection_path,
            &path,
            store_changed.then_some(&old),
        )?;
    }
    Ok(json!({"name":name,"reapplied":reapply,"warning":warning}))
}

fn persist_selection(
    selection: tempfile::NamedTempFile,
    selection_path: &Path,
    store: &Path,
    previous: Option<&Overrides>,
) -> io::Result<()> {
    if let Err(e) = selection.persist(selection_path) {
        if let Some(old) = previous
            && let Err(rollback) = stage(store, old).and_then(|t| Ok(t.persist(store)?))
        {
            return Err(io::Error::other(format!(
                "selection write failed: {e}. Override rollback failed: {rollback}"
            )));
        }
        return Err(e.error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STANDARD: &str = include_str!("../../../core/presets/standard.toml");

    fn home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("presets");
        fs::create_dir(&dir).unwrap();
        for name in ["standard", "another"] {
            fs::write(dir.join(format!("{name}.toml")), STANDARD).unwrap();
        }
        home
    }

    fn edit() -> Value {
        json!({"name":"standard","main_provider":"gpt","main_model":"low","main_effort":"low",
            "claude_slots":[],"gpt_slots":["mid","mid"]})
    }

    fn submit(home: &Path, request: &Value) -> io::Result<Value> {
        update(home, &serde_json::to_vec(request).unwrap())
    }

    #[test]
    fn failed_selection_commit_restores_previous_store_or_reports_both_failures() {
        let tmp = home();
        let store = tmp.path().join("overrides.json");
        let destination = tmp.path().join("occupied");
        fs::create_dir(&destination).unwrap();
        let previous = Overrides::from([("standard".into(), json!({"main_model":"previous"}))]);
        fs::write(&store, "{}").unwrap();
        let commit = || {
            let selection = tempfile::NamedTempFile::new_in(tmp.path()).unwrap();
            persist_selection(selection, &destination, &store, Some(&previous)).unwrap_err()
        };
        commit();
        assert_eq!(read_json::<Overrides>(&store).unwrap(), previous);
        fs::remove_file(&store).unwrap();
        fs::create_dir(&store).unwrap();
        let error = commit().to_string();
        assert!(
            error.contains("selection write failed:")
                && error.contains("Override rollback failed: expected a regular file"),
            "{error}"
        );
    }

    #[test]
    fn atomic_merge_and_reset_reapply_only_the_selected_preset() {
        let tmp = home();
        let home = tmp.path();
        let original = Selection {
            name: "standard".into(),
        }
        .apply(home)
        .unwrap();
        let mut other = edit();
        other["name"] = json!("another");
        assert_eq!(submit(home, &other).unwrap()["reapplied"], false);
        let path = home.join(OVERRIDES);
        let old_link = home.join("before.json");
        fs::hard_link(&path, &old_link).unwrap();
        assert_eq!(submit(home, &edit()).unwrap()["reapplied"], true);
        let before: Overrides = read_json(&old_link).unwrap();
        assert_eq!(before.len(), 1); // The original inode was never modified.
        let overrides = read_overrides(home).unwrap();
        assert_eq!(overrides.len(), 2);
        assert_eq!(overrides["standard"]["main_model"], "low");
        assert!(overrides["standard"].get("name").is_none());
        let list = list(home).unwrap();
        let detail = &list["presets"]["standard"];
        assert_eq!(detail["effective"]["main_model"], "low");
        assert_eq!(
            detail["effective"]["reviewers"],
            detail["installed"]["reviewers"]
        );
        assert_eq!(detail["installed"]["main_model"], "opus");
        assert_eq!(detail["overridden"], true);
        let applied: Value = read_json(&home.join(SELECTED)).unwrap();
        assert_eq!(applied["main_model"], list["models"]["gpt"]["low"]);
        assert_eq!(
            applied["gpt_slots"],
            json!(vec![&list["models"]["gpt"]["mid"]; 2])
        );
        let reset = json!({"name":"standard","reset":true});
        assert_eq!(submit(home, &reset).unwrap()["reapplied"], true);
        assert_eq!(read_json::<Value>(&home.join(SELECTED)).unwrap(), original);
        assert_eq!(read_overrides(home).unwrap(), before);
        assert_eq!(
            fs::read_to_string(home.join("presets/standard.toml")).unwrap(),
            STANDARD
        );
    }

    #[test]
    fn invalid_edits_leave_files_intact() {
        let tmp = home();
        let home = tmp.path();
        submit(home, &edit()).unwrap();
        let before = fs::read(home.join(OVERRIDES)).unwrap();
        for (field, value, error) in [
            ("name", json!("../standard"), "invalid preset name"),
            ("name", json!("missing"), "not installed"),
            ("main_provider", json!("else"), "main_provider"),
            ("main_effort", json!("extreme"), "extreme"),
            ("main_effort", json!({"high":null}), "main_effort"),
            ("main_model", json!("opus"), "unknown gpt"),
            ("main_model", json!("sol"), "unknown gpt"),
            ("claude_slots", json!(["mid"]), "unknown claude"),
            ("gpt_slots", json!(["invalid"]), "unknown gpt"),
            ("gpt_slots", json!([]), "worker slot"),
            ("gpt_slots", json!(vec!["mid"; 7]), "at most 6"),
            ("claude_slots", json!(vec!["opus"; 7]), "at most 6"),
            ("reviewers", json!(9), "unknown field"),
            ("reset", json!(true), "only name and reset"),
            ("reset_all", json!(true), "only reset_all"),
        ] {
            let mut request = edit();
            request[field] = value;
            let err = submit(home, &request).expect_err(field);
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(err.to_string().contains(error), "{err}");
        }
        assert_eq!(fs::read(home.join(OVERRIDES)).unwrap(), before);
        assert!(!home.join(SELECTED).exists());
    }

    #[test]
    fn stale_overrides_are_isolated_and_apply_falls_back_to_installed_values() {
        let tmp = home();
        let home = tmp.path();
        submit(home, &edit()).unwrap();
        let mut overrides = read_overrides(home).unwrap();
        overrides.insert("removed".into(), json!({}));
        overrides.insert("another".into(), json!({"unexpected":true}));
        fs::write(
            home.join(OVERRIDES),
            serde_json::to_vec(&overrides).unwrap(),
        )
        .unwrap();
        fs::write(home.join("presets/models.toml"),
            "[gpt]\nhigh=\"id-high\"\nmid=\"id-mid\"\n[claude]\nopus=\"id-opus\"\nsonnet=\"id-sonnet\"\nhaiku=\"id-haiku\"").unwrap();
        let list = list(home).unwrap();
        assert_eq!(list["names"], json!(["another", "standard"]));
        for name in ["standard", "another", "removed"] {
            let info = &list["presets"][name];
            assert!(info["warning"].is_string());
            assert_eq!(info["overridden"], false);
            assert_eq!(info["installed"], info["effective"]);
        }
        assert!(list["presets"]["removed"]["installed"].is_null());
        let applied = Selection {
            name: "standard".into(),
        }
        .apply(home)
        .unwrap();
        assert_eq!(applied["main_model"], "id-opus");
        assert!(applied["warning"].is_string());
        assert!(
            read_json::<Value>(&home.join(SELECTED))
                .unwrap()
                .get("warning")
                .is_none()
        );
        assert_eq!(read_overrides(home).unwrap(), overrides);
    }

    #[test]
    fn unreadable_store_falls_back_without_modifying_non_file_paths() {
        let tmp = home();
        let home = tmp.path();
        state_directory(home, true).unwrap();
        fs::create_dir(home.join(OVERRIDES)).unwrap();
        let selection = Selection {
            name: "standard".into(),
        };
        assert!(list(home).unwrap()["warning"].is_string());
        assert!(selection.apply(home).unwrap()["warning"].is_string());
        assert_eq!(
            submit(home, &edit()).unwrap_err().kind(),
            io::ErrorKind::ResourceBusy
        );
        assert!(submit(home, &json!({"reset_all":true})).is_err());
        assert!(home.join(OVERRIDES).is_dir());
        fs::rename(home.join("state"), home.join("previous-state")).unwrap();
        fs::write(home.join("state"), "occupied").unwrap();
        assert!(list(home).unwrap()["warning"].is_string());
        assert!(selection.apply(home).unwrap()["warning"].is_string());
        assert_eq!(
            submit(home, &edit()).unwrap_err().kind(),
            io::ErrorKind::ResourceBusy
        );
        assert_eq!(fs::read(home.join("state")).unwrap(), b"occupied");
    }

    #[test]
    fn reset_skips_writes_unless_active_selection_needs_refresh() {
        let tmp = home();
        let home = tmp.path();
        let reset = json!({"name":"standard","reset":true});
        assert_eq!(submit(home, &reset).unwrap()["reapplied"], false);
        assert!(!home.join("state").exists() && !home.join("panel").exists());
        let selection = Selection {
            name: "standard".into(),
        };
        selection.apply(home).unwrap();
        let path = home.join(SELECTED);
        let mut old = read_json::<Value>(&path).unwrap();
        old["main_model"] = json!("previous");
        fs::write(&path, old.to_string()).unwrap();
        assert_eq!(submit(home, &reset).unwrap()["reapplied"], true);
        // Noncanonical whitespace survives only if no replacement is written.
        let bytes = read_json::<Value>(&path).unwrap().to_string();
        fs::write(&path, &bytes).unwrap();
        assert_eq!(submit(home, &reset).unwrap()["reapplied"], false);
        assert_eq!(fs::read_to_string(path).unwrap(), bytes);
        assert!(!home.join(OVERRIDES).exists());
    }

    #[test]
    fn reset_removes_override_even_when_installed_alias_is_missing() {
        let tmp = home();
        let home = tmp.path();
        submit(home, &edit()).unwrap();
        let selected = Selection {
            name: "standard".into(),
        }
        .apply(home)
        .unwrap();
        fs::write(
            home.join("presets/standard.toml"),
            STANDARD.replace("opus", "missing"),
        )
        .unwrap();
        let result = submit(home, &json!({"name":"standard","reset":true})).unwrap();
        assert_eq!(result["reapplied"], false);
        assert!(result["warning"].as_str().unwrap().contains("missing"));
        assert!(read_overrides(home).unwrap().is_empty());
        assert_eq!(read_json::<Value>(&home.join(SELECTED)).unwrap(), selected);
    }

    #[test]
    fn invalid_store_keys_warn_and_leave_valid_entries_usable() {
        let tmp = home();
        let home = tmp.path();
        submit(home, &edit()).unwrap();
        let mut overrides = read_overrides(home).unwrap();
        overrides.insert("../bad".into(), json!({}));
        fs::write(
            home.join(OVERRIDES),
            serde_json::to_vec(&overrides).unwrap(),
        )
        .unwrap();
        let catalog = list(home).unwrap();
        assert!(catalog["warning"].is_string());
        assert!(catalog["presets"].get("../bad").is_none());
        assert_eq!(catalog["presets"]["standard"]["overridden"], true);
        let applied = Selection {
            name: "standard".into(),
        }
        .apply(home)
        .unwrap();
        assert!(applied["warning"].is_string());
        assert_eq!(applied["main_model"], catalog["models"]["gpt"]["low"]);
    }
}
