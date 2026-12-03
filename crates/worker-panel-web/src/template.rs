use crate::{
    models::Models,
    settings::{
        ClaudeSlot, GptSlot, LegacyFields, Main, Mode, Workflow, check_object, legacy_key,
        valid_session_id,
    },
    store::{MAX_STATE_BYTES, ordinary, read_bytes},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

type Document = Map<String, Value>;

// Keep the built-in template in sync with wf-harness/src/codex_settings.rs and
// defaultSession in bridge/src/session-file.mjs (also used by session panel-default).
fn builtin() -> Document {
    json!({
        "main": {"model": "high", "effort": "high", "fast": false},
        "claude_slots": [],
        "gpt_slots": [{"model": "mid", "effort": "high", "trait": "auto", "fast": false}],
        "mode": "general", "workflow": "revision"
    })
    .as_object()
    .unwrap()
    .clone()
}

#[derive(Deserialize)]
struct Update {
    main: Option<Main>,
    claude_slots: Option<Vec<ClaudeSlot>>,
    gpt_slots: Option<Vec<GptSlot>>,
    #[serde(rename = "mode")]
    _mode: Option<Mode>,
    #[serde(rename = "workflow")]
    _workflow: Option<Workflow>,
    #[serde(flatten)]
    _legacy: LegacyFields,
}

fn invalid(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn directory(home: &Path, create: bool) -> io::Result<PathBuf> {
    let mut dir = home.to_owned();
    for name in ["state", "bridge", "sessions"] {
        dir.push(name);
        if create {
            match fs::create_dir(&dir) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                other => other?,
            }
        }
        ordinary(&dir, true)?;
    }
    Ok(dir)
}

pub(crate) fn list_sessions(home: &Path, mut add: impl FnMut(SystemTime, &str)) -> io::Result<()> {
    let dir = match directory(home, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let filename = entry.file_name();
        let Some(id) = filename
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        if valid_session_id(id) && entry.file_type()?.is_file() {
            add(entry.metadata()?.modified()?, id);
        }
    }
    Ok(())
}

fn document(path: &Path, default: bool) -> io::Result<Document> {
    match read_bytes(path, MAX_STATE_BYTES) {
        Ok(bytes) => Ok(serde_json::from_slice(
            bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
        )?),
        Err(e) if default && e.kind() == io::ErrorKind::NotFound => Ok(builtin()),
        Err(e) => Err(e),
    }
}

fn session_document(dir: &Path, id: &str) -> io::Result<Document> {
    match document(&dir.join(format!("{id}.json")), id == "default") {
        Err(e) if e.kind() == io::ErrorKind::NotFound && id.starts_with("t3-") => {
            document(&dir.join("default.json"), true)
        }
        result => result,
    }
}

impl Update {
    fn parse(
        bytes: &[u8],
        models: &Models,
        default: bool,
        require_known: bool,
    ) -> io::Result<Self> {
        let shape: Value = serde_json::from_slice(bytes).map_err(invalid)?;
        let object = shape
            .as_object()
            .ok_or_else(|| invalid("expected a settings object"))?;
        if object
            .iter()
            .any(|(key, v)| !legacy_key(key) && v.is_null())
        {
            return Err(invalid("settings fields cannot be null"));
        }
        for key in ["mode", "workflow"] {
            if object.contains_key(key) {
                check_object(&shape, "settings", &[key]).map_err(invalid)?;
            }
        }
        if !default
            && (object
                .keys()
                .any(|k| matches!(k.as_str(), "main" | "claude_slots" | "gpt_slots"))
                || !object.contains_key("mode"))
        {
            return Err(invalid("expected Codex session mode settings"));
        }
        if let Some(main) = shape.get("main") {
            check_object(main, "main", &["model", "effort"]).map_err(invalid)?;
        }
        for name in ["claude_slots", "gpt_slots"] {
            if let Some(value) = shape.get(name) {
                for slot in value
                    .as_array()
                    .ok_or_else(|| invalid(format!("{name} must be an array")))?
                {
                    check_object(slot, name, &["model", "effort", "trait"]).map_err(invalid)?;
                }
            }
        }
        let mut update: Self = serde_json::from_slice(bytes).map_err(invalid)?;
        if let Some(main) = &mut update.main {
            let provider = if models.claude.contains_key(&main.model)
                || (!models.gpt.contains_key(&main.model) && main.model == "fable")
            {
                "claude"
            } else {
                "gpt"
            };
            models
                .normalize_key(provider, &mut main.model, require_known)
                .map_err(invalid)?;
        }
        models
            .slots(
                update.claude_slots.as_deref_mut().unwrap_or_default(),
                update.gpt_slots.as_deref_mut().unwrap_or_default(),
                require_known,
            )
            .map_err(invalid)?;
        Ok(update)
    }

    fn merge(self, doc: &mut Document) -> io::Result<()> {
        doc.retain(|key, _| !legacy_key(key));
        // A numeric mode controls the legacy bridge pool and must survive slot edits.
        if !doc.get("mode").is_some_and(Value::is_number) {
            doc.insert("mode".into(), "general".into());
        }
        doc.insert("workflow".into(), "revision".into());
        if let Some(main) = self.main {
            fields(doc, "main")?.extend(serde_json::from_value::<Document>(json!(main))?);
        }
        if let Some(slots) = self.claude_slots {
            merge_slots(doc, "claude_slots", slots)?;
        }
        if let Some(slots) = self.gpt_slots {
            merge_slots(doc, "gpt_slots", slots)?;
        }
        Ok(())
    }
}

fn fields<'a>(doc: &'a mut Document, key: &str) -> io::Result<&'a mut Document> {
    doc.entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid(format!("{key} must be an object")))
}

// Slot controls edit in place and add/remove at the end. Keep additional metadata by position.
fn merge_slots(doc: &mut Document, key: &str, slots: Vec<impl Serialize>) -> io::Result<()> {
    let existing = doc
        .entry(key)
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| invalid(format!("{key} must be an array")))?;
    existing.resize_with(slots.len(), || json!({}));
    for (old, slot) in existing.iter_mut().zip(slots) {
        old.as_object_mut()
            .ok_or_else(|| invalid("expected slot object"))?
            .extend(serde_json::from_value::<Document>(json!(slot))?);
    }
    Ok(())
}

fn editable_fields(saved: &Value, keys: &[&str]) -> io::Result<Document> {
    let mut object = saved
        .as_object()
        .ok_or_else(|| invalid("expected settings object"))?
        .clone();
    object.retain(|k, _| keys.contains(&k.as_str()));
    Ok(object)
}

pub(crate) fn load(home: &Path, id: &str, models: &Models) -> io::Result<Value> {
    let editable_slots = id == "default" || id.starts_with("t3-");
    let doc = match directory(home, false) {
        Ok(dir) => session_document(&dir, id)?,
        Err(e) if editable_slots && e.kind() == io::ErrorKind::NotFound => builtin(),
        Err(e) => return Err(e),
    };
    let mut result = Document::new();
    result.insert("mode".into(), "general".into());
    result.insert("workflow".into(), "revision".into());
    if editable_slots {
        let mut main = builtin().remove("main").unwrap();
        if let Some(saved) = doc.get("main") {
            main.as_object_mut()
                .unwrap()
                .extend(editable_fields(saved, &["model", "effort", "fast"])?);
        }
        let mut slots = json!({"main": main, "claude_slots": [], "gpt_slots": []});
        for key in ["claude_slots", "gpt_slots"] {
            if let Some(saved) = doc.get(key) {
                let keys: &[_] = if key == "gpt_slots" {
                    &["model", "effort", "trait", "fast"]
                } else {
                    &["model", "effort", "trait"]
                };
                let array = saved
                    .as_array()
                    .ok_or_else(|| invalid("expected slot array"))?;
                slots[key] = Value::Array(
                    array
                        .iter()
                        .map(|v| editable_fields(v, keys).map(Value::Object))
                        .collect::<io::Result<_>>()?,
                );
            }
        }
        Update::parse(&serde_json::to_vec(&slots)?, models, true, false)?.merge(&mut result)?;
    }
    Ok(Value::Object(result))
}

pub(crate) fn save(home: &Path, id: &str, bytes: &[u8], models: &Models) -> io::Result<Value> {
    let editable_slots = id == "default" || id.starts_with("t3-");
    let update = Update::parse(bytes, models, editable_slots, true)?;
    let dir = directory(home, editable_slots)?;
    let path = dir.join(format!("{id}.json"));
    if !editable_slots {
        ordinary(&path, false)?;
    }
    // Serialize read/modify/write with other panel requests and the harness workerset writer.
    let lock_path = path.with_extension("lock");
    match ordinary(&lock_path, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        result => result?,
    }
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.lock()?;
    let mut doc = session_document(&dir, id)?;
    update.merge(&mut doc)?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer_pretty(&mut temp, &doc)?;
    temp.write_all(b"\n")?;
    if temp.as_file().metadata()?.len() > MAX_STATE_BYTES as u64 {
        return Err(invalid("session exceeds size limit"));
    }
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    doc.insert("mode".into(), "general".into());
    Ok(Value::Object(doc))
}
