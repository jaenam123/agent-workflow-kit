use crate::{
    hooks::Host,
    model_registry::{Registry, BUILTIN},
    read_default, workerset, write_json, Layout,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

// Keep in sync with builtin() in crates/worker-panel-web/src/template.rs and
// defaultSession in bridge/src/session-file.mjs (also used by session panel-default).
const DEFAULT_SESSION: &str = r#"{
  "main": {"model":"high","effort":"high","fast":false},
  "claude_slots": [],
  "gpt_slots": [{"model":"mid","effort":"high","trait":"auto","fast":false}],
  "mode": "general",
  "workflow": "revision"
}
"#;

fn session_bytes(path: &Path) -> io::Result<Vec<u8>> {
    // Never create the bridge's live alias of the default template.
    if path
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(workerset::reserved)
    {
        return Err(workerset::reserved_error());
    }
    match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }
    let dir = path.parent().expect("validated session path");
    fs::create_dir_all(dir)?;
    let bytes = match fs::read(dir.join("default.json")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => DEFAULT_SESSION.as_bytes().into(),
        Err(e) => return Err(e),
    };
    // A broken template can be repaired and retried on the next prompt.
    let mut settings = parse_session(&bytes)?;
    settings.retain(|key, _| {
        !matches!(
            key.as_str(),
            "research" | "study" | "air" | "profile_request"
        ) && !key.ends_with("_options")
    });
    if !settings.get("mode").is_some_and(Value::is_number) {
        settings.insert("mode".into(), "general".into());
    }
    settings.insert("workflow".into(), "revision".into());
    let bytes = serde_json::to_vec_pretty(&settings)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => Ok(bytes),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => fs::read(path),
        Err(e) => Err(e.error),
    }
}

fn parse_session(bytes: &[u8]) -> io::Result<serde_json::Map<String, Value>> {
    Ok(serde_json::from_slice(
        bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes),
    )?)
}

fn model_label(model: &str, provider: &str, catalog: &Registry) -> String {
    if let Some((key, id)) = catalog.lookup(provider, model) {
        format!("{key} ({id})")
    } else {
        let choices = if provider == "claude" {
            &catalog.claude
        } else {
            &catalog.gpt
        };
        let valid = choices
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{model} (unknown; valid: {})",
            if valid.is_empty() { "none" } else { &valid }
        )
    }
}

fn slot_labels(slots: &Value, provider: &str, catalog: &Registry) -> io::Result<String> {
    let slots = slots
        .as_array()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "expected slot array"))?;
    let mut labels = Vec::new();
    for slot in slots {
        let model = slot["model"]
            .as_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing slot model"))?;
        let model = model_label(model, provider, catalog);
        let effort = slot["effort"].as_str().unwrap_or("unspecified");
        let role = slot["trait"].as_str().unwrap_or("auto");
        labels.push(format!("{model} / {effort} / {role}"));
    }
    Ok(labels.join(", "))
}

pub(crate) fn settings_context(
    layout: &Layout,
    session: &str,
    digest_path: &Path,
    force: bool,
    host: Host,
) -> io::Result<String> {
    let path = workerset::file(&layout.bridge, session)?;
    let bytes = session_bytes(&path)?;
    let registry = fs::read(layout.home.join("presets/models.toml"));
    let (models, warning) = Registry::from_file(registry.as_deref());
    let mut digest = Sha256::new();
    digest.update(Sha256::digest(&bytes));
    digest.update(Sha256::digest(registry.as_deref().unwrap_or(BUILTIN)));
    if let Some(warning) = &warning {
        digest.update(warning.as_bytes());
    }
    let hash = format!("{:x}", digest.finalize());
    if !force && read_default::<Option<String>>(digest_path)?.as_ref() == Some(&hash) {
        return Ok(String::new());
    }
    let settings = Value::Object(parse_session(&bytes)?);
    let mut block = format!(
        "Worker settings (this session)\nworker_submit session=\"{session}\"\nMode: general"
    );
    if let Some(warning) = warning {
        block.push('\n');
        block.push_str(&warning);
    }
    // In a T3 thread the provider picker decides the main model, so the panel main
    // would mislead. Claude only reaches this block from a T3 thread and omits Main;
    // Codex and Antigravity threads say who picks it, as the bridge's worker_settings does.
    let t3_thread = session
        .get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("t3-"));
    if host != Host::Claude {
        if t3_thread {
            block.push_str("\nMain: the model chosen for this thread in T3 Code");
        } else if let Some(model) = settings["main"]["model"].as_str() {
            let provider = if models.lookup("claude", model).is_some() {
                "claude"
            } else {
                "gpt"
            };
            block.push_str(&format!(
                "\nMain: {}",
                model_label(model, provider, &models)
            ));
        }
    }
    // Each host names its own subagents (~/.claude/agents, Codex agents, Antigravity plugin).
    block.push_str(&format!(
        "\n{} subagents: architect, researcher, reviewer, critic",
        host.label()
    ));
    // Old bridge files can contain numeric c/gpt/mode limits alongside gpt_slots.
    let panel_array = |key: &str| settings.get(key).filter(|v| v.is_array());
    if let Some(slots) = settings
        .get("claude_slots")
        .or_else(|| panel_array("claude"))
    {
        let claude = slot_labels(slots, "claude", &models)?;
        if !claude.is_empty() {
            block.push_str(&format!(
                "\nClaude workers (read-only; require bridge claude_workers = true): {claude}"
            ));
        }
    } else if let Some(count) = settings["claude"].as_u64() {
        block.push_str(&format!(
            "\nLegacy Claude count: {count} (no explicit bridge slots)"
        ));
    } else if let Some(level) = settings["c"].as_u64() {
        block.push_str(&format!(
            "\nLegacy Claude pool level: {level} (no explicit bridge slots)"
        ));
    }
    if let Some(slots) = settings.get("gpt_slots").or_else(|| panel_array("gpt")) {
        let gpt = slot_labels(slots, "gpt", &models)?;
        block.push_str("\nGPT slots: ");
        block.push_str(if gpt.is_empty() { "none" } else { &gpt });
    } else {
        let level = settings["gpt"].as_u64().unwrap_or(0).min(3);
        let mode = settings["mode"].as_u64().unwrap_or(1).clamp(1, 3);
        block.push_str(&format!(
            "\nLegacy GPT pools: level {level}, mode {mode}. See pipeline_info for pool limits."
        ));
    }
    block.push_str("\nFor configured slots, route by role: exact trait, then same family, then auto. Ask the user to add a slot when none fits. Use a different reviewer; no self-review.");
    write_json(digest_path, &hash)?;
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_panel_default_is_never_copied() {
        let temp = tempfile::tempdir().unwrap();
        let layout = Layout::new(temp.path().into());
        let dir = layout.bridge.join("sessions");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("default.json"), DEFAULT_SESSION).unwrap();
        let digest = temp.path().join("digest.json");
        for id in ["panel-default", "PANEL-DEFAULT"] {
            let error = settings_context(&layout, id, &digest, false, Host::Codex).unwrap_err();
            assert!(error.to_string().contains("reserved"), "{error}");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert!(!digest.exists());
        assert!(
            settings_context(&layout, "panel-default-2", &digest, false, Host::Codex)
                .unwrap()
                .contains("Worker settings")
        );
    }
}
