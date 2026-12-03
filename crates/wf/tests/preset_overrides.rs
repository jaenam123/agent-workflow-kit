use serde_json::json;
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

const STANDARD: &str = include_str!("../../../core/presets/standard.toml");
const STORE: &str = "workflow/state/panel/preset-overrides.json";
const SELECTED: &str = "workflow/panel/preset.json";

fn write(path: &Path, content: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn fixture() -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    write(
        &tmp.path().join("repo/core/presets/standard.toml"),
        STANDARD,
    );
    fs::create_dir(tmp.path().join("home")).unwrap();
    tmp
}

fn select(root: &Path, workflow: &str) -> String {
    let home = root.join("home");
    let output = Command::new(env!("CARGO_BIN_EXE_wf"))
        .arg("--home")
        .arg(&home)
        .arg("--repo")
        .arg(root.join("repo"))
        .args(["preset", "use", "standard"])
        .env("WF_HOME", root.join(workflow))
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("CODEX_HOME", home.join(".codex"))
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    stderr
}

fn entry() -> serde_json::Value {
    json!({"main_provider":"gpt", "main_model":"low", "main_effort":"medium",
        "claude_slots":[], "gpt_slots":["high","mid"]})
}

#[test]
fn override_uses_recorded_home_installed_catalog_and_sorted_writer() {
    let tmp = fixture();
    let root = tmp.path();
    assert!(select(root, "workflow").is_empty());
    assert!(!root.join(STORE).exists());
    let installed = format!("{STANDARD}\nauto_compact_window = 4096\n");
    write(&root.join("workflow/presets/standard.toml"), installed);
    write(
        &root.join("workflow/presets/models.toml"),
        "[claude]\n[gpt]\nhigh=\"model-high\"\nmid=\"model-mid\"\nlow=\"model-low\"\n",
    );
    let store = json!({"standard": entry(), "unrelated": false}).to_string();
    write(&root.join(STORE), &store);
    assert!(select(root, "other-workflow").is_empty());
    let expected = json!({
        "auto_compact_window":4096,"claude_slots":[],"critic_policy":"on-disagreement",
        "debate_max_rounds":2,"gpt_slots":["model-high","model-mid"],"main_effort":"medium",
        "main_model":"model-low","main_provider":"gpt","name":"standard","reviewers":2,"study_cross_solve_rate":0.5
    });
    assert_eq!(
        fs::read_to_string(root.join(SELECTED)).unwrap(),
        format!("{expected:#}\n")
    );
    assert_eq!(fs::read_to_string(root.join(STORE)).unwrap(), store);
    assert!(!root.join("other-workflow").exists());
}

#[test]
fn corrupt_stale_and_invalid_overrides_warn_and_restore_installed_values() {
    let tmp = fixture();
    let root = tmp.path();
    write(&root.join("workflow/presets/standard.toml"), STANDARD);
    assert!(select(root, "workflow").is_empty());
    let original = fs::read(root.join(SELECTED)).unwrap();
    let mut invalid = vec!["{".into(), "null".into(), r#"{"standard":null}"#.into()];
    for (key, value) in [
        ("main_model", json!("luna")), // Legacy aliases in an override must be explicit registry keys.
        ("gpt_slots", json!(["retired"])),
        ("claude_slots", json!(vec!["opus"; 7])),
        ("gpt_slots", json!([])),
        ("main_effort", json!({"high":null})),
        ("reviewers", json!(9)),
    ] {
        let mut bad = entry();
        bad[key] = value;
        invalid.push(json!({"standard":bad}).to_string());
    }
    for store in invalid {
        write(&root.join(STORE), &store);
        assert!(select(root, "workflow").contains("Warning: ignoring preset-overrides.json"));
        assert_eq!(fs::read(root.join(SELECTED)).unwrap(), original);
        assert_eq!(fs::read_to_string(root.join(STORE)).unwrap(), store);
    }
    write(&root.join(STORE), r#"{"other":null}"#);
    assert!(select(root, "workflow").is_empty());
    assert_eq!(fs::read(root.join(SELECTED)).unwrap(), original);
}

#[test]
fn non_file_store_warns_and_stays_intact() {
    let tmp = fixture();
    let root = tmp.path();
    fs::create_dir_all(root.join(STORE)).unwrap();
    assert!(select(root, "workflow").contains("expected a regular override file"));
    assert!(root.join(SELECTED).is_file());
    assert!(root.join(STORE).is_dir());
}

#[test]
fn refuses_linked_panel_directory() {
    let tmp = fixture();
    let root = tmp.path();
    write(
        &root.join("elsewhere/preset-overrides.json"),
        json!({"standard":entry()}).to_string(),
    );
    fs::create_dir_all(root.join("workflow/state")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("elsewhere"), root.join("workflow/state/panel")).unwrap();
    #[cfg(windows)]
    {
        let junction = Command::new("cmd")
            .current_dir(root.join("workflow/state"))
            .args(["/d", "/c", "mklink", "/J", "panel"])
            .arg(root.join("elsewhere"))
            .output()
            .unwrap();
        assert!(junction.status.success(), "{junction:?}");
    }
    assert!(select(root, "workflow").contains("refusing linked path"));
    assert!(root.join(SELECTED).is_file());
}
