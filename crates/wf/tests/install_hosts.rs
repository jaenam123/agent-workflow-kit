#[path = "support/host_fixture.rs"]
mod host_fixture;
use host_fixture::{linked_exe, runtime, shim, write};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

struct Fixture {
    temp: TempDir,
    repo: PathBuf,
    home: PathBuf,
    wf: PathBuf,
    bin: PathBuf,
    exe: PathBuf,
}
const BOTH: &[&str] = &["install", "--tool", "both"];
// Host-configuration tests can use a shared temp directory and omit Windows launchers.
const T3: &[&str] = &[
    "install",
    "--tool",
    "t3code",
    "--no-npm",
    "--no-t3-shortcut",
];
const T3_SETTINGS: &str = "t3 data/userdata/settings.json";
const PRIVATE_SETTINGS: &str = "profile/.claude-t3/settings.json";
const MANIFEST: &str = "profile/.wf/install-manifest.json";

fn private_install(f: &Fixture) -> Output {
    f.cmd(T3).env_remove("CLAUDE_CONFIG_DIR").output().unwrap()
}

#[test]
fn t3_privacy_respects_user_edits_and_reports_only_privacy_state() {
    let f = Fixture::new();
    let settings = f.at(PRIVATE_SETTINGS);
    write(
        &settings,
        r#"{"env":{"DISABLE_ERROR_REPORTING":"mine","OTHER":"secret"}}"#,
    );
    write(
        &f.at(T3_SETTINGS),
        r#"{"agentFeedback":{"mode":"on-request","private":"private-feedback-text"}}"#,
    );
    let registry = f.home.join("T3CODE_OTEL_SDK_DISABLED");
    let personal = r#"{"kind":"ExpandString","value":"keep-me"}"#;
    write(&registry, personal);
    let out = private_install(&f);
    assert!(out.status.success(), "{out:?}");
    let mut doc = f.json(PRIVATE_SETTINGS);
    for key in [
        "DISABLE_TELEMETRY",
        "DISABLE_FEEDBACK_COMMAND",
        "CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY",
    ] {
        assert_eq!(doc["env"][key], "1");
    }
    assert_eq!(doc["env"]["DISABLE_ERROR_REPORTING"], "mine");
    if cfg!(windows) {
        assert_eq!(f.json("profile/T3CODE_TELEMETRY_ENABLED")["value"], "false");
        assert_eq!(fs::read_to_string(&registry).unwrap(), personal);
    }
    doc["env"]
        .as_object_mut()
        .unwrap()
        .remove("DISABLE_TELEMETRY");
    doc["env"]["DISABLE_FEEDBACK_COMMAND"] = "user override".into();
    let bytes = serde_json::to_vec_pretty(&doc).unwrap();
    write(&settings, &bytes);
    // A directory marker cannot be read as a file. Existence is sufficient.
    fs::create_dir_all(f.at("t3 data/userdata/secrets/cloud-publish-agent-activity.bin")).unwrap();
    let before_manifest = fs::read(f.home.join(".wf/install-manifest.json")).unwrap();
    let out = f.cmd(&["doctor"]).output().unwrap();
    let report = String::from_utf8_lossy(&out.stdout);
    for expected in [
        "T3 privacy:",
        "DISABLE_TELEMETRY: absent (owned)",
        "DISABLE_FEEDBACK_COMMAND: user-changed (owned)",
        "CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY: present (owned)",
        "agentFeedback.mode: on-request",
        "T3 Connect appears linked",
        "GitHub update checks cannot be disabled",
    ] {
        assert!(report.contains(expected), "{expected}: {report}");
    }
    assert!(!report.contains("private-feedback-text") && !report.contains("user override"));
    assert_eq!(fs::read(&settings).unwrap(), bytes);
    assert_eq!(
        fs::read(f.home.join(".wf/install-manifest.json")).unwrap(),
        before_manifest
    );
    let out = private_install(&f);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let out = private_install(&f);
    assert!(out.status.success(), "{out:?}");
    assert!(f.json(PRIVATE_SETTINGS)["env"]
        .get("DISABLE_TELEMETRY")
        .is_none());
    f.ok(&["uninstall", "--tool", "t3code"]);
    assert_eq!(
        f.json(PRIVATE_SETTINGS)["env"],
        json!({
            "DISABLE_ERROR_REPORTING":"mine","OTHER":"secret","DISABLE_FEEDBACK_COMMAND":"user override"
        })
    );
    assert!(!f.home.join("T3CODE_TELEMETRY_ENABLED").exists());
    assert_eq!(fs::read_to_string(registry).unwrap(), personal);
}

#[test]
fn t3_default_install_uses_private_claude_profile_and_full_uninstall_restores_it() {
    let f = Fixture::new();
    let run = |args: &[&str]| {
        f.cmd(args)
            .env_remove("CLAUDE_CONFIG_DIR")
            .output()
            .unwrap()
    };
    let plain = f.home.join(".claude/settings.json");
    write(&plain, "{\"personal\":true}\n");
    let out = run(T3);
    assert!(out.status.success(), "{out:?}");
    let private = f.home.join(".claude-t3/settings.json");
    assert_eq!(
        f.json(MANIFEST)["t3_claude_profile"],
        json!(private.parent().unwrap())
    );
    assert_eq!(
        f.json("profile/.claude-t3/settings.json")["env"]["DISABLE_TELEMETRY"],
        "1"
    );
    assert_eq!(fs::read_to_string(&plain).unwrap(), "{\"personal\":true}\n");
    let out = run(&["doctor"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(report.contains("agentFeedback.mode: off (default)"));
    // The private T3 profile does not use Claude Code's plugin directory variable.
    assert!(
        report.contains("Claude worker-panel environment: not used by T3 Code (skipped)"),
        "{report}"
    );
    let out = run(&["uninstall"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!private.exists());
    assert_eq!(fs::read_to_string(plain).unwrap(), "{\"personal\":true}\n");
}

#[test]
fn plain_targets_and_process_claude_profile_never_acquire_privacy_keys() {
    for target in ["claude", "all", "t3code"] {
        let f = Fixture::new();
        fs::create_dir(f.at("t3 data")).unwrap();
        let out = f.ok(&["install", "--tool", target, "--no-npm", "--no-t3-shortcut"]);
        if target == "t3code" {
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("refusing Claude privacy settings")
            );
        }
        let manifest = f.json(MANIFEST);
        assert!(manifest.get("t3_claude_profile").is_none());
        assert!(manifest["entries"][".claude/settings.json"]
            .get("privacy")
            .is_none());
        let settings = f.json("claude/settings.json");
        for key in [
            "DISABLE_TELEMETRY",
            "DISABLE_ERROR_REPORTING",
            "DISABLE_FEEDBACK_COMMAND",
            "CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY",
        ] {
            assert!(settings["env"].get(key).is_none(), "{target}: {key}");
        }
    }
    let f = Fixture::new();
    let out = f
        .cmd(T3)
        .env("CLAUDE_CONFIG_DIR", f.home.join(".claude"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("separate CLAUDE_CONFIG_DIR"));
    assert!(!f.home.join(".claude").exists());
}

#[cfg(windows)]
#[test]
fn hkcu_claude_profile_cannot_be_designated_for_privacy() {
    let f = Fixture::new();
    write(
        &f.home.join("CLAUDE_CONFIG_DIR"),
        json!({
            "kind": "String", "value": f.home.join(".CLAUDE-T3")
        })
        .to_string(),
    );
    let out = private_install(&f);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("refusing Claude privacy settings"));
    assert!(f.json(MANIFEST).get("t3_claude_profile").is_none());
    assert!(f.json(PRIVATE_SETTINGS)["env"]
        .get("DISABLE_TELEMETRY")
        .is_none());
}

#[test]
fn unreadable_private_settings_retain_receipt_and_allow_other_removals() {
    let f = Fixture::new();
    fs::create_dir(f.at("t3 data")).unwrap();
    let out = private_install(&f);
    assert!(out.status.success(), "{out:?}");
    let settings = f.at(PRIVATE_SETTINGS);
    let valid = fs::read(&settings).unwrap();
    let receipt = f.json(MANIFEST)["entries"][".claude/settings.json"]["privacy"].clone();
    assert!(receipt.is_object());
    write(&settings, "{");
    let doctor = f.cmd(&["doctor"]).output().unwrap();
    let report = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        report.contains("unreadable: cannot read Claude settings.json")
            && report.contains("manifest:")
    );
    f.leftovers(&["uninstall", "--tool", "t3code"]);
    assert_eq!(fs::read(&settings).unwrap(), b"{");
    assert_eq!(
        f.json(MANIFEST)["entries"][".claude/settings.json"]["privacy"],
        receipt
    );
    assert!(!f.at(T3_SETTINGS).exists());
    assert!(!f.home.join("T3CODE_TELEMETRY_ENABLED").exists());
    assert!(!f.home.join("T3CODE_OTEL_SDK_DISABLED").exists());
    write(&settings, valid);
    f.ok(&["uninstall", "--tool", "t3code"]);
    assert!(f.json(PRIVATE_SETTINGS)["env"]
        .get("DISABLE_TELEMETRY")
        .is_none());
}

#[cfg(windows)]
#[test]
fn missing_powershell_skips_privacy_and_retries_on_next_install() {
    let f = Fixture::new();
    fs::create_dir(f.at("t3 data")).unwrap();
    let run = |args: &[&str]| {
        f.cmd(args)
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("WF_TEST_POWERSHELL", f.at("absent.exe"))
            .output()
            .unwrap()
    };
    let out = run(T3);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("skipping registry changes"));
    let manifest = f.json(MANIFEST);
    assert!(manifest.get("t3_claude_profile").is_none());
    for key in ["privacy_installed", "t3_otel", "t3_telemetry"] {
        assert!(manifest["external"].get(key).is_none());
    }
    let out = run(&["doctor"]);
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(report.contains("unreadable: cannot read HKCU") && report.contains("manifest:"));
    let out = private_install(&f);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(f.json(PRIVATE_SETTINGS)["env"]["DISABLE_TELEMETRY"], "1");
    assert!(f.home.join("T3CODE_TELEMETRY_ENABLED").is_file());
}

#[cfg(windows)]
#[test]
fn t3_registry_keeps_changed_and_deleted_user_values() {
    let f = Fixture::new();
    f.ok(T3);
    let telemetry = f.home.join("T3CODE_TELEMETRY_ENABLED");
    let tracing = f.home.join("T3CODE_OTEL_SDK_DISABLED");
    fs::remove_file(&telemetry).unwrap();
    let personal = r#"{"kind":"String","value":"custom"}"#;
    write(&tracing, personal);
    let out = f.cmd(&["doctor"]).output().unwrap();
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(report.contains("T3CODE_TELEMETRY_ENABLED: absent (owned)"));
    assert!(report.contains("T3CODE_OTEL_SDK_DISABLED: user-changed (owned)"));
    let out = f.cmd(T3).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    f.ok(T3);
    f.ok(&["uninstall", "--tool", "t3code"]);
    assert!(!telemetry.exists());
    assert_eq!(fs::read_to_string(tracing).unwrap(), personal);
    assert!(!f.home.join("DO_NOT_TRACK").exists());
}

fn doctor_t3(f: &Fixture, status: &str) {
    let output = f.cmd(&["doctor"]).output().unwrap();
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == format!("T3 layer: {status}")),
        "{output:?}"
    );
}

#[test]
fn t3_create_preview_and_target_scope() {
    let f = Fixture::new();
    fs::create_dir(f.at("t3 data")).unwrap();
    for target in ["t3code", "all"] {
        let out = f.ok(&["install", "--target", target, "--dry-run"]);
        assert!(String::from_utf8_lossy(&out.stdout)
            .contains("defaultProjectScripts contains wf-worker-panel"));
        assert!(!f.at(T3_SETTINGS).exists());
        assert!(!f.home.join(".wf").exists());
    }
    f.ok(T3);
    let panel =
        f.wf.join("bin")
            .join(format!("worker-panel-web{}", std::env::consts::EXE_SUFFIX));
    assert!(panel.is_file());
    assert_eq!(
        f.json(T3_SETTINGS),
        json!({"defaultProjectScripts": [{
            "id": "wf-worker-panel", "name": "Worker panel", "command": format!("& '{}' open", panel.display().to_string().replace('\'', "''")),
            "icon": "configure", "runOnWorktreeCreate": false
        }]})
    );
    assert!(f.at("claude/CLAUDE.md").is_file());
    assert!(!f.at("codex/AGENTS.md").exists());
    doctor_t3(&f, "installed");
    let saved = fs::read(&panel).unwrap();
    fs::remove_file(&panel).unwrap();
    doctor_t3(&f, "installed (panel binary missing)");
    write(&panel, saved);
    f.ok(&["uninstall", "--target", "t3code"]);
    assert!(!f.at(T3_SETTINGS).exists());
    assert!(f.at("claude/CLAUDE.md").is_file() && panel.is_file());
    doctor_t3(&f, "missing");
    f.ok(&["install", "--tool", "all", "--no-npm"]);
    assert!(f.at("codex/AGENTS.md").is_file());
    f.ok(&["uninstall"]);
    assert!(!f.at(T3_SETTINGS).exists() && !panel.exists());
}

#[test]
fn t3_merge_preserves_bom_order_and_restores_original() {
    let f = Fixture::new();
    let original = b"\xef\xbb\xbf{\r\n \"z\" : {\"b\": 1e3, \"a\": true},\r\n \"defaultProjectScripts\" : [ {\"name\":\"A, ]\",\"id\":\"other\"} ],\r\n \"a\":2\r\n}\r\n";
    let path = f.at(T3_SETTINGS);
    write(&path, original);
    f.ok(T3);
    let installed = fs::read(&path).unwrap();
    let split = original.windows(2).position(|v| v == b"} ").unwrap() + 1;
    assert!(installed.starts_with(&original[..split]));
    assert!(installed.ends_with(&original[split..]));
    let doc: Value = serde_json::from_slice(&installed[3..]).unwrap();
    assert_eq!(doc["defaultProjectScripts"].as_array().unwrap().len(), 2);
    assert_eq!(doc["defaultProjectScripts"][0]["id"], "other");
    f.ok(T3);
    assert_eq!(fs::read(&path).unwrap(), installed);
    f.ok(&["uninstall"]);
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn t3_upgrades_legacy_action_and_restores_its_original_owner() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let path = f.at(T3_SETTINGS);
    let original = r#"{"keep":1}"#;
    write(&path, original);
    f.ok(T3);
    let panel =
        f.wf.join("bin")
            .join(format!("worker-panel-web{}", std::env::consts::EXE_SUFFIX));
    let current = f.json(T3_SETTINGS)["defaultProjectScripts"][0]["command"].clone();
    let installed = fs::read_to_string(&path).unwrap();
    let legacy = installed.replace(
        &current.to_string(),
        &json!(format!("\"{}\" open", panel.display())).to_string(),
    );
    assert_ne!(installed, legacy);
    let manifest_path = "profile/.wf/install-manifest.json";
    let mut manifest = f.json(manifest_path);
    manifest["entries"][".t3/userdata/settings.json"]["sha256"] =
        format!("{:x}", Sha256::digest(legacy.as_bytes())).into();
    write(&f.at(manifest_path), serde_json::to_vec(&manifest).unwrap());
    // Another setting changed after the old installer recorded the file.
    write(&path, legacy.replace("\"keep\":1", "\"keep\":2"));
    f.ok(T3);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        installed.replace("\"keep\":1", "\"keep\":2")
    );
    f.ok(&["uninstall", "--tool", "t3code"]);
    assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"keep":2}"#);

    // An existing untracked legacy action must be put back on uninstall.
    write(&path, &legacy);
    f.ok(T3);
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    write(&path, installed.replace("\"keep\":1", "\"keep\":3"));
    f.ok(&["uninstall", "--tool", "t3code"]);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        legacy.replace("\"keep\":1", "\"keep\":3")
    );
}

#[test]
fn t3_keeps_user_edits_across_reinstall_and_selective_uninstall() {
    let f = Fixture::new();
    let path = f.at("t3 data").join("userdata").join("settings.json");
    for initial in [r#"{"keep":1}"#, r#"{"defaultProjectScripts":[],"keep":1}"#] {
        write(&path, initial);
        f.ok(T3);
        let edited = fs::read_to_string(&path)
            .unwrap()
            .replace("\"keep\":1", "\"keep\":2");
        write(&path, edited);
        f.ok(T3);
        doctor_t3(&f, "installed");
        f.ok(&["uninstall", "--tool", "t3code"]);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            initial.replace("\"keep\":1", "\"keep\":2")
        );
    }
    f.ok(T3);
    let mut edited = f.json(T3_SETTINGS);
    edited["defaultProjectScripts"][0]["command"] = "custom panel".into();
    let data = serde_json::to_vec_pretty(&edited).unwrap();
    write(&path, &data);
    doctor_t3(&f, "modified");
    f.ok(&["uninstall", "--tool", "claude"]);
    assert!(!f.at("claude/CLAUDE.md").exists() && !f.at("codex/AGENTS.md").exists());
    let output = f
        .cmd(&["install", "--tool", "all", "--no-npm"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning:")
            && stderr.contains(path.to_str().unwrap())
            && stderr.contains("modified or conflicting T3 wf-worker-panel"),
        "{stderr}"
    );
    assert!(f.at("claude/CLAUDE.md").is_file() && f.at("codex/AGENTS.md").is_file());
    assert_eq!(fs::read(&path).unwrap(), data);
    let output = f.leftovers(&["uninstall", "--tool", "t3code", "--force"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("keeping modified T3 wf-worker-panel"));
    assert_eq!(fs::read(&path).unwrap(), data);
}

#[test]
fn t3_skips_invalid_settings_and_installs_host_files() {
    let f = Fixture::new();
    let path = f.at("t3 data").join("userdata").join("settings.json");
    for (data, reason) in [
        ("{", "invalid T3 settings.json"),
        ("[]", "invalid T3 settings.json"),
        ("null", "invalid T3 settings.json"),
        (r#"{"defaultProjectScripts":{}}"#, "must be an array"),
        (r#"{"defaultProjectScripts":null}"#, "must be an array"),
        (
            r#"{"defaultProjectScripts":[{"id":"wf-worker-panel"},{"id":"wf-worker-panel"}]}"#,
            "duplicate T3 wf-worker-panel",
        ),
    ] {
        write(&path, data);
        let out = f.cmd(T3).output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("warning:")
                && stderr.contains(path.to_str().unwrap())
                && stderr.contains(reason),
            "{stderr}"
        );
        assert!(f.at("claude/CLAUDE.md").is_file());
        let manifest = f.json("profile/.wf/install-manifest.json");
        assert!(manifest["entries"]
            .get(".t3/userdata/settings.json")
            .is_none());
        assert!(manifest["roots"].get("t3code").is_none());
        assert_eq!(fs::read_to_string(&path).unwrap(), data);
    }
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let out = f.cmd(T3).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("warning:")
            && stderr.contains(path.to_str().unwrap())
            && stderr.contains("reading"),
        "{stderr}"
    );
    assert!(path.is_dir());
}

#[test]
fn t3_missing_detection_and_force() {
    let f = Fixture::new();
    doctor_t3(&f, "T3 not found");
    let out = f.ok(T3);
    assert!(String::from_utf8_lossy(&out.stdout).contains("T3 not found"));
    assert!(f.at("claude/CLAUDE.md").is_file());
    assert!(!f.at("t3 data").exists());
    f.ok(&["install", "--tool", "t3code", "--no-npm", "--force"]);
    assert!(f.at(T3_SETTINGS).is_file());
    f.ok(&["uninstall", "--tool", "t3code"]);
    assert!(!f.at("t3 data").exists());
    write(
        &f.at("local/Programs/t3code/T3 Code (Beta).exe"),
        b"fixture",
    );
    f.ok(T3);
    assert!(f.at(T3_SETTINGS).is_file());
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("source");
        let home = temp.path().join("profile");
        let wf = temp.path().join("workflow space");
        let bin = repo.join("path");
        let exe = linked_exe(&repo, Path::new(env!("CARGO_BIN_EXE_wf")));
        runtime(&repo);
        // The fixture executable accepts only this injected shim for registry
        // operations. Each T3 value lives in its own temporary file.
        shim(
            &bin,
            "powershell",
            r#"if defined WF_PANEL_LINK goto shortcut
if not "%WF_REG_KEY%"=="Environment" exit /b 4
if "%WF_REG_NAME%"=="T3CODE_TELEMETRY_ENABLED" goto value
if "%WF_REG_NAME%"=="CLAUDE_CONFIG_DIR" goto value
if not "%WF_REG_NAME%"=="T3CODE_OTEL_SDK_DISABLED" exit /b 5
:value
set "file=%USERPROFILE%\%WF_REG_NAME%"
if defined WF_PLUGIN_AFTER goto write
if not exist "%file%" goto missing
type "%file%"
exit /b 0
:missing
echo null
exit /b 0
:write
if "%WF_PLUGIN_AFTER%"=="null" goto remove
>"%file%" echo %WF_PLUGIN_AFTER%
exit /b 0
:remove
del "%file%"
exit /b 0
:shortcut
if defined WF_PANEL_TARGET if exist "%USERPROFILE%\fail-shortcut" goto fail_shortcut
if exist "%USERPROFILE%\wrong-shortcut-arguments" set "WF_SHORTCUT_ARGUMENTS=wrong"
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "Invoke-Expression $env:WF_REGISTRY_SCRIPT"
exit /b %errorlevel%
:fail_shortcut
>&2 echo fixture shortcut creation failed
exit /b 9"#,
            "",
        );
        let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core");
        for p in [
            "roles.toml",
            "presets/standard.toml",
            "presets/models.toml",
            "presets/lite.toml",
            "presets/full.toml",
        ] {
            write(&repo.join("core").join(p), fs::read(core.join(p)).unwrap());
        }
        for p in ["core/modes", "core/rules"] {
            fs::create_dir_all(repo.join(p)).unwrap();
        }
        fs::create_dir_all(&home).unwrap();
        for n in ["wf-harness", "worker-panel-web"] {
            write(
                &exe.with_file_name(format!("{n}{}", std::env::consts::EXE_SUFFIX)),
                n,
            );
        }
        shim(
            &bin,
            "codex",
            "echo codex-cli %WF_CODEX_VERSION%",
            "echo codex-cli $WF_CODEX_VERSION",
        );
        shim(
            &bin,
            "claude",
            r#"if "%~1"=="--version" goto version
if defined CLAUDE_CONFIG_DIR >>"%WF_LOG%" echo CLAUDE_CONFIG_DIR
if defined CODEX_HOME >>"%WF_LOG%" echo CODEX_HOME
set "op=%~2"
set "line="
:args
if "%~1"=="" goto record
set "line=%line% %~1"
shift
goto args
:record
>>"%WF_LOG%" echo %line:~1%
rem No parenthesized blocks: `cmd /c` drops `exit /b N` codes set inside them.
if "%op%"=="get" goto get
if "%op%"=="add" goto add
if "%op%"=="remove" goto remove
exit /b 2
:get
if not exist "%WF_REG%" goto absent
type "%WF_REG%"
exit /b 0
:absent
>&2 echo No MCP server named "pipeline_workers". Configured servers: other
exit /b 1
:version
echo %WF_CLAUDE_VERSION%
exit /b 0
:add
if defined WF_FAIL_ADD exit /b 7
>"%WF_REG%" echo Command: node
>>"%WF_REG%" echo Args: bridge.mjs
>>"%WF_REG%" echo Environment:
>>"%WF_REG%" echo   WF_HOME=fixture
exit /b 0
:remove
del "%WF_REG%"
exit /b 0"#,
            r#"if [ "$1" = --version ]; then echo "$WF_CLAUDE_VERSION"; exit; fi
test -z "$CLAUDE_CONFIG_DIR" || echo CLAUDE_CONFIG_DIR >> "$WF_LOG"
test -z "$CODEX_HOME" || echo CODEX_HOME >> "$WF_LOG"
echo "$*" >> "$WF_LOG"
case "$2" in
get) if test -f "$WF_REG"; then /bin/cat "$WF_REG"; else echo 'No MCP server named "pipeline_workers". Configured servers: other' >&2; exit 1; fi;;
add) test -z "$WF_FAIL_ADD" || exit 7
printf 'Command: node\nArgs: bridge.mjs\nEnvironment:\n  WF_HOME=fixture\n' > "$WF_REG";;
remove) /bin/rm "$WF_REG";;
esac"#,
        );
        shim(
            &bin,
            "npm",
            r#">>"%WF_NPM%" echo %~1 %~2 %~3 %~4
if defined CLAUDE_CONFIG_DIR >>"%WF_NPM_ENV%" echo CLAUDE_CONFIG_DIR
if defined CODEX_HOME >>"%WF_NPM_ENV%" echo CODEX_HOME
mkdir node_modules
echo dependency>node_modules\fixture
if defined WF_FAIL_NPM exit /b 1
exit /b 0"#,
            r#"echo "$*" >> "$WF_NPM"
test -z "$CLAUDE_CONFIG_DIR" || echo CLAUDE_CONFIG_DIR >> "$WF_NPM_ENV"
test -z "$CODEX_HOME" || echo CODEX_HOME >> "$WF_NPM_ENV"
/bin/mkdir node_modules
echo dependency > node_modules/fixture
test -z "$WF_FAIL_NPM""#,
        );
        Self {
            temp,
            repo,
            home,
            wf,
            bin,
            exe,
        }
    }
    fn at(&self, p: &str) -> PathBuf {
        self.temp.path().join(p)
    }
    fn antigravity() -> Self {
        let mut f = Self::new();
        f.wf = f.at("워크플로");
        f
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = host_fixture::fixture_command(&self.exe, &self.home);
        c.arg("--repo")
            .arg(&self.repo)
            .args(args)
            .current_dir(self.temp.path())
            .env("PATH", &self.bin)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("APPDATA", self.at("roaming"))
            .env("LOCALAPPDATA", self.at("local"))
            .env("T3CODE_HOME", self.at("t3 data"))
            .env("WF_CLAUDE_VERSION", "2.1.139")
            .env("WF_CODEX_VERSION", "0.170.0")
            .env("WF_HOME", &self.wf)
            .env(
                "WF_TEST_POWERSHELL",
                self.bin.join(if cfg!(windows) {
                    "powershell.cmd"
                } else {
                    "powershell"
                }),
            )
            .env("WF_TEST_PROGRAMS", self.at("redirected Programs"))
            .env("CLAUDE_CONFIG_DIR", self.at("claude"))
            .env("CODEX_HOME", self.at("codex"))
            .env(
                "CLAUDE_CODE_PLUGIN_DIRS",
                self.wf.join("plugins/claude-worker-panel"),
            )
            .env("WF_LOG", self.at("claude.log"))
            .env("WF_REG", self.at("registration"))
            .env("WF_NPM_ENV", self.at("npm-env"))
            .env("WF_NPM", self.at("npm.log"))
            .env_remove("WF_FAIL_NPM");
        c
    }
    fn ok(&self, args: &[&str]) -> Output {
        let o = self.cmd(args).output().unwrap();
        assert!(
            o.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&o.stderr)
        );
        o
    }
    fn json(&self, p: &str) -> Value {
        serde_json::from_slice(&fs::read(self.at(p)).unwrap()).unwrap()
    }
    fn leftovers(&self, args: &[&str]) -> Output {
        let out = self.cmd(args).output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("leftover"));
        out
    }
    fn config(&self) -> String {
        fs::read_to_string(self.at("codex/config.toml")).unwrap()
    }
}

const AG_CONFIG: &str = ".gemini/config";
const AG_PLUGIN: &str = ".gemini/config/plugins/agent-workflow-kit";
const AG_INSTALL: &[&str] = &["install", "--tool", "antigravity", "--no-npm"];
const AG_REMOVE: &[&str] = &["uninstall", "--tool", "antigravity"];

#[test]
fn antigravity_package_and_registrations_round_trip() {
    let f = Fixture::antigravity();
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source = project.to_str().unwrap();
    let config = f.home.join(AG_CONFIG);
    let plugin = f.home.join(AG_PLUGIN);
    let hooks = config.join("hooks.json");
    let mcp = config.join("mcp_config.json");
    let old_hooks = b"\xef\xbb\xbf{ \"other\": {\"Stop\": []} }\r\n";
    let old_mcp = br#"{"mcpServers": {"other": {"command":"custom"}}, "setting":false}"#;
    write(&hooks, old_hooks);
    write(&mcp, old_mcp);
    let args = [AG_INSTALL, &["--source", source]].concat();
    f.ok(&args);

    fn compare_tree(actual: &Path, expected: &Path) {
        assert_eq!(
            fs::read_dir(actual).unwrap().count(),
            fs::read_dir(expected).unwrap().count()
        );
        for child in fs::read_dir(expected).unwrap() {
            let child = child.unwrap();
            let path = actual.join(child.file_name());
            if child.file_type().unwrap().is_dir() {
                compare_tree(&path, &child.path());
            } else {
                assert_eq!(fs::read(path).unwrap(), fs::read(child.path()).unwrap());
            }
        }
    }
    compare_tree(
        &plugin,
        &project.join("marketplace/antigravity/agent-workflow-kit"),
    );
    assert_eq!(names(&plugin.join("skills")), ["worker-panel"]);
    assert_eq!(fs::read_dir(plugin.join("agents")).unwrap().count(), 4);
    for file in ["plugin.json", "rules/AGENTS.md"] {
        assert!(plugin.join(file).is_file());
    }
    for file in [
        "bridge/src/server.mjs",
        "presets/models.toml",
        "panel/preset.json",
    ] {
        assert!(f.wf.join(file).is_file());
    }
    assert!(f.wf.join("modes").is_dir());
    assert!(f
        .wf
        .join("bin")
        .join(format!("wf-harness{}", std::env::consts::EXE_SUFFIX))
        .is_file());
    let installed_hooks = fs::read(&hooks).unwrap();
    let registered: Value = serde_json::from_slice(&installed_hooks).unwrap();
    assert_eq!(registered["other"], json!({"Stop":[]}));
    for (event, sub) in [
        ("SessionStart", "session-start"),
        ("PreInvocation", "prompt"),
        ("Stop", "stop"),
    ] {
        assert_eq!(
            registered["agent-workflow-kit"][event],
            json!([{
                "type": "command", "timeout": 30,
                "command": format!("{}/bin/wf-harness.exe hook {sub} --host antigravity",
                    f.wf.to_str().unwrap().replace(std::path::MAIN_SEPARATOR, "/"))
            }])
        );
    }
    let installed_mcp = fs::read(&mcp).unwrap();
    let servers: Value = serde_json::from_slice(&installed_mcp).unwrap();
    let worker = &servers["mcpServers"]["pipeline_workers"];
    assert_eq!(
        Path::new(worker["command"].as_str().unwrap()),
        f.bin.join(if cfg!(windows) { "node.cmd" } else { "node" })
    );
    assert_eq!(
        Path::new(worker["args"][0].as_str().unwrap()),
        f.wf.join("bridge/src/server.mjs")
    );
    assert_eq!(worker["env"]["WF_HOME"], f.wf.to_str().unwrap());
    assert_eq!(servers["mcpServers"]["other"], json!({"command":"custom"}));
    assert_eq!(servers["setting"], false);

    let manifest = f.home.join(".wf/install-manifest.json");
    let first = fs::read(&manifest).unwrap();
    let backups = || fs::read_dir(f.home.join(".wf/backups")).unwrap().count();
    let count = backups();
    f.ok(&args);
    assert_eq!(fs::read(&manifest).unwrap(), first);
    assert_eq!(backups(), count);
    assert_eq!(fs::read(&hooks).unwrap(), installed_hooks);
    assert_eq!(fs::read(&mcp).unwrap(), installed_mcp);
    f.ok(AG_REMOVE);
    assert!(!plugin.exists());
    assert_eq!(fs::read(hooks).unwrap(), old_hooks);
    assert_eq!(fs::read(mcp).unwrap(), old_mcp);
    assert!(!manifest.exists());
}

#[test]
fn antigravity_rejects_invalid_config_before_writing() {
    let f = Fixture::antigravity();
    f.ok(&["build"]);
    let config = f.home.join(AG_CONFIG);
    let files = [config.join("hooks.json"), config.join("mcp_config.json")];
    for (i, invalid) in [
        (0, "{"),
        (1, "{"),
        (1, r#"{"mcpServers":[]}"#),
        (0, r#"{"a":1,"a":2}"#),
    ] {
        write(&files[1 - i], "{}");
        write(&files[i], invalid);
        let out = f.cmd(AG_INSTALL).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr)
            .contains(files[i].file_name().unwrap().to_str().unwrap()));
        assert_eq!(fs::read(&files[1 - i]).unwrap(), b"{}");
        assert_eq!(fs::read(&files[i]).unwrap(), invalid.as_bytes());
        assert!(!f.home.join(".wf").exists() && !f.home.join(AG_PLUGIN).exists() && !f.wf.exists());
    }
    write(&files[0], "{}");
    write(
        &files[1],
        r#"{"mcpServers":{"pipeline_workers":{"command":"foreign"}}}"#,
    );
    assert!(!f
        .cmd(&[AG_INSTALL, &["--force"]].concat())
        .output()
        .unwrap()
        .status
        .success());
    assert!(!f.wf.exists());
}

#[test]
fn antigravity_refuses_foreign_hook_group_before_writing() {
    let f = Fixture::antigravity();
    f.ok(&["build"]);
    let config = f.home.join(AG_CONFIG);
    let hooks = config.join("hooks.json");
    let original = b"{ \"agent-workflow-kit\": {\"Stop\": []} }\r\n";
    write(&hooks, original);
    for args in [AG_INSTALL.to_vec(), [AG_INSTALL, &["--force"]].concat()] {
        let out = f.cmd(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr)
            .contains("already defines agent-workflow-kit outside wf ownership"));
        assert_eq!(fs::read(&hooks).unwrap(), original);
        assert_eq!(fs::read_dir(&config).unwrap().count(), 1);
        assert!(!f.wf.exists() && !f.home.join(".wf").exists());
    }
}

#[test]
fn antigravity_dry_run_prints_destinations_without_writes() {
    let f = Fixture::antigravity();
    f.ok(&["build"]);
    let out = f.ok(&[AG_INSTALL, &["--dry-run"]].concat());
    let plan = String::from_utf8(out.stdout).unwrap();
    for path in [
        f.home.join(AG_CONFIG).join("hooks.json"),
        f.home.join(AG_CONFIG).join("mcp_config.json"),
        f.home.join(AG_PLUGIN).join("plugin.json"),
        f.wf.join("bridge").join("src").join("server.mjs"),
    ] {
        assert!(
            plan.lines().any(|line| line
                .strip_prefix("would write ")
                .is_some_and(|dest| Path::new(dest) == path)),
            "{path:?}"
        );
    }
    assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
    assert!(!f.wf.exists());
}

#[test]
fn antigravity_refuses_unsafe_home_and_accepts_a_safe_workflow_override() {
    let mut f = Fixture::antigravity();
    f.ok(&["build"]);
    f.home = f.at("home with spaces");
    let out = f.cmd(AG_INSTALL).env_remove("WF_HOME").output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(error.contains("cannot register Antigravity hooks") && error.contains("WF_HOME/bin"));
    assert!(!f.home.exists());
    f.ok(AG_INSTALL);
    assert!(f.home.join(AG_CONFIG).join("hooks.json").is_file());
}

#[test]
fn antigravity_handles_later_edits_and_preserves_retry_ownership() {
    let f = Fixture::antigravity();
    f.ok(&["build"]);
    f.ok(AG_INSTALL);
    let config = f.home.join(AG_CONFIG);
    let hooks = config.join("hooks.json");
    let mcp = config.join("mcp_config.json");
    let plugin = f.home.join(AG_PLUGIN);
    let manifest = f.home.join(".wf/install-manifest.json");
    let first = fs::read(&manifest).unwrap();
    let original = fs::read(&hooks).unwrap();
    write(&hooks, "{");
    assert_eq!(f.cmd(AG_REMOVE).output().unwrap().status.code(), Some(2));
    assert_eq!(fs::read(&manifest).unwrap(), first);
    assert!(plugin.join("plugin.json").is_file());
    let mut settings: Value = serde_json::from_slice(&original).unwrap();
    settings["agent-workflow-kit"]["Stop"][0]["timeout"] = json!(77);
    write(&hooks, serde_json::to_vec(&settings).unwrap());
    let mut servers: Value = serde_json::from_slice(&fs::read(&mcp).unwrap()).unwrap();
    servers["mcpServers"]["later"] = json!({"command":"other"});
    write(&mcp, serde_json::to_vec(&servers).unwrap());
    write(&plugin.join("personal.md"), "keep");
    f.leftovers(&[AG_REMOVE, &["--force"]].concat());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&hooks).unwrap()).unwrap(),
        settings
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(mcp).unwrap()).unwrap(),
        json!({"mcpServers":{"later":{"command":"other"}}})
    );
    assert!(manifest.is_file() && plugin.join("personal.md").is_file());
    assert!(!plugin.join("rules").exists());
    let mut restored: Value = serde_json::from_slice(&original).unwrap();
    restored["later"] = json!({"Stop":[]});
    write(&hooks, serde_json::to_vec(&restored).unwrap());
    f.ok(AG_REMOVE);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(hooks).unwrap()).unwrap(),
        json!({"later":{"Stop":[]}})
    );
    assert!(!manifest.exists());
}

#[test]
fn antigravity_restores_empty_server_map_and_displaced_plugin_file() {
    let f = Fixture::new();
    f.ok(&["build"]);
    let mcp = f.home.join(AG_CONFIG).join("mcp_config.json");
    let rules = f.home.join(AG_PLUGIN).join("rules/AGENTS.md");
    let original = b"{ \"mcpServers\": {} }\r\n";
    write(&mcp, original);
    write(&rules, "personal rules");
    let run = |args: &[&str]| f.cmd(args).env_remove("WF_HOME").output().unwrap();
    assert_eq!(run(AG_INSTALL).status.code(), Some(2));
    assert_eq!(fs::read(&rules).unwrap(), b"personal rules");
    let out = run(&[AG_INSTALL, &["--force"]].concat());
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&fs::read(&mcp).unwrap()).unwrap();
    assert_eq!(
        doc["mcpServers"]["pipeline_workers"]["env"]["WF_HOME"],
        json!(f.home.join(".wf"))
    );
    assert!(run(AG_REMOVE).status.success());
    assert_eq!(fs::read(mcp).unwrap(), original);
    assert_eq!(fs::read(rules).unwrap(), b"personal rules");
}

#[test]
fn all_excludes_antigravity_and_hosts_share_runtime() {
    let f = Fixture::antigravity();
    let out = f
        .cmd(&["install", "--tool", "antigravity", "--content", "plugin"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Antigravity supports --content files only")
    );
    assert!(!f.home.join(".wf").exists());
    f.ok(&["build"]);
    // Antigravity is opt-in: `all` covers Claude, Codex and T3 Code only.
    f.ok(&["install", "--tool", "all"]);
    assert!(f.at("claude/settings.json").exists() && f.at("codex/config.toml").exists());
    assert!(!f.home.join(AG_PLUGIN).exists());
    for file in ["hooks.json", "mcp_config.json"] {
        assert!(!f.home.join(AG_CONFIG).join(file).exists());
    }
    f.ok(&["install", "--tool", "antigravity"]);
    assert!(f.home.join(AG_PLUGIN).join("plugin.json").is_file());
    f.ok(&["uninstall", "--tool", "all"]);
    assert!(f.wf.join("bridge/src/server.mjs").is_file());
    assert!(f.home.join(AG_PLUGIN).join("plugin.json").is_file());
    f.ok(AG_REMOVE);
    assert!(!f.wf.join("bridge").exists() && !f.home.join(AG_PLUGIN).exists());
    for file in ["hooks.json", "mcp_config.json"] {
        assert!(!f.home.join(AG_CONFIG).join(file).exists());
    }
}

#[test]
fn legacy_manifest_entries_survive_upgrade_and_are_removed_by_uninstall() {
    use sha2::{Digest, Sha256};

    let f = Fixture::new();
    let binary = format!("gate-run{}", std::env::consts::EXE_SUFFIX);
    write(&f.exe.with_file_name(&binary), "retired executable");
    let install = &["install", "--tool", "codex"];
    f.ok(install);
    let binary_path = format!("bin/{binary}");
    assert!(!f.wf.join(&binary_path).exists());

    let rules_path = "modes/research/house-rules.md";
    let mut manifest = f.json(MANIFEST);
    for (path, kind, bytes) in [
        (binary_path.as_str(), "runtime", "installed executable"),
        (rules_path, "mode_data", "installed rules"),
    ] {
        write(&f.wf.join(path), bytes);
        manifest["entries"][format!(".wf/{path}")] = json!({
            "kind": kind, "created": true, "targets": ["codex"],
            "sha256": format!("{:x}", Sha256::digest(bytes))
        });
    }
    write(&f.at(MANIFEST), serde_json::to_vec(&manifest).unwrap());
    f.ok(&["doctor"]);
    f.ok(install);
    assert_eq!(
        fs::read(f.wf.join(&binary_path)).unwrap(),
        b"installed executable"
    );
    assert_eq!(fs::read(f.wf.join(rules_path)).unwrap(), b"installed rules");
    f.ok(&["doctor"]);
    f.ok(&["uninstall", "--tool", "codex"]);
    assert!(!f.wf.join(binary_path).exists());
    assert!(!f.wf.join(rules_path).exists());
}

#[test]
fn both_hosts_idempotent_partial_uninstall_and_doctor() {
    let mut f = Fixture::new();
    f.wf = f.at("O'Brien workflow space");
    f.ok(&["build"]);
    let out = f.ok(BOTH);
    assert!(String::from_utf8_lossy(&out.stdout).contains("/hooks"));
    let preset: Value =
        serde_json::from_slice(&fs::read(f.wf.join("panel/preset.json")).unwrap()).unwrap();
    assert_eq!(preset["name"], "standard");
    assert!(f
        .wf
        .join("plugins/claude-worker-panel/.claude-plugin/plugin.json")
        .is_file());
    let harness = f.wf.join("bin").join("wf-harness.exe");
    let path = harness.to_str().unwrap();
    let windows = format!("& '{}' hook stop --host codex", path.replace('\'', "''"));
    let posix = format!("'{}' hook stop --host codex", path.replace('\'', "'\\''"));
    assert_eq!(
        f.json("codex/hooks.json")["hooks"]["Stop"][0]["hooks"][0],
        json!({"type":"command","command":posix,"commandWindows":windows})
    );
    assert_eq!(
        f.json("claude/settings.json")["hooks"]["Stop"][0]["hooks"][0],
        json!({"type":"command","command":path,"args":["hook","stop"]})
    );
    f.ok(&["doctor"]);
    let manifest = fs::read(f.home.join(".wf/install-manifest.json")).unwrap();
    f.ok(BOTH);
    assert_eq!(
        manifest,
        fs::read(f.home.join(".wf/install-manifest.json")).unwrap()
    );
    assert_eq!(f.config().matches("# wf:begin pipeline_workers").count(), 1);
    let cfg: toml::Value = toml::from_str(&f.config()).unwrap();
    let m = &cfg["mcp_servers"]["pipeline_workers"];
    assert_eq!(
        m["env"]["WF_HOME"].as_str().unwrap(),
        f.wf.to_str().unwrap()
    );
    assert_eq!(
        Path::new(m["command"].as_str().unwrap()).parent().unwrap(),
        f.bin
    );
    assert_eq!(
        Path::new(m["args"][0].as_str().unwrap()),
        f.wf.join("bridge/src/server.mjs")
    );
    f.ok(&["uninstall", "--tool", "claude"]);
    assert!(f.wf.join("bridge/src/server.mjs").exists() && !f.wf.join("plugins").exists());
    let log = fs::read_to_string(f.at("claude.log")).unwrap();
    let add = log
        .lines()
        .filter(|l| l.starts_with("mcp add "))
        .collect::<Vec<_>>();
    assert_eq!(add.len(), 1, "{log:?}");
    for arg in [
        "-e",
        "WF_HOME=",
        "--scope user pipeline_workers -- ",
        m["command"].as_str().unwrap(),
        "server.mjs",
    ] {
        assert!(add[0].contains(arg));
    }
    assert_eq!(
        log.matches("mcp remove --scope user pipeline_workers")
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(f.at("npm.log")).unwrap().trim(),
        "ci --omit=dev --no-audit --no-fund"
    );
    f.ok(&["uninstall"]);
    assert!(!f.at("codex/config.toml").exists() && !f.wf.join("bridge").exists());
    assert_eq!(f.cmd(&["doctor"]).output().unwrap().status.code(), Some(1));
}

#[test]
fn legacy_hook_ownership_survives_direct_uninstall_and_upgrade() {
    let files = [
        ("claude/settings.json", ""),
        ("codex/hooks.json", " --host codex"),
    ];
    let events = [
        ("SessionStart", "session-start"),
        ("UserPromptSubmit", "prompt"),
        ("Stop", "stop"),
    ];
    let personal = json!({"type":"command","command":"my own hook"});
    for upgrade in [false, true] {
        let f = Fixture::new();
        f.ok(BOTH);
        let harness = f.wf.join("bin").join("wf-harness.exe");
        let manifest_path = "profile/.wf/install-manifest.json";
        let mut manifest = f.json(manifest_path);
        assert_eq!(manifest["version"], 4);
        manifest["version"] = 2.into();
        let mut fresh = Vec::new();
        for (path, suffix) in files {
            let mut settings = f.json(path);
            fresh.push(settings.clone());
            let ownership = &mut manifest["entries"][format!(".{path}")]["hooks"];
            for (event, sub) in events {
                let old = format!("\"{}\" hook {sub}{suffix}", harness.display());
                let group = json!({"hooks":[{"type":"command","command":old}]});
                ownership["expected"][event] = json!([old]);
                ownership["groups"][event] = json!([group]);
                settings["hooks"][event][0] = group;
            }
            settings["hooks"]["Stop"][0]["hooks"]
                .as_array_mut()
                .unwrap()
                .push(personal.clone());
            write(&f.at(path), serde_json::to_vec(&settings).unwrap());
        }
        write(&f.at(manifest_path), serde_json::to_vec(&manifest).unwrap());
        let doctor = f.ok(&["doctor"]);
        assert_eq!(
            String::from_utf8_lossy(&doctor.stdout)
                .matches("legacy hook format; rerun wf install")
                .count(),
            2
        );
        assert_eq!(f.json(manifest_path)["version"], 2);
        if upgrade {
            let file = f.at("claude/settings.json");
            let previous = fs::read(&file).unwrap();
            let mut edited: Value = serde_json::from_slice(&previous).unwrap();
            edited["hooks"]["Stop"][0]["matcher"] = "user-edit".into();
            write(&file, edited.to_string());
            let failure = f.cmd(BOTH).output().unwrap();
            assert!(!failure.status.success());
            let message = String::from_utf8_lossy(&failure.stderr);
            for text in [
                "settings.json",
                "Stop",
                "remove the edited",
                "rerun wf install",
            ] {
                assert!(message.contains(text), "{message}");
            }
            write(&file, previous);
            f.ok(BOTH);
            assert_eq!(f.json(manifest_path)["version"], 4);
            f.ok(BOTH);
            for ((path, _), mut expected) in files.into_iter().zip(fresh) {
                expected["hooks"]["Stop"][0]["hooks"]
                    .as_array_mut()
                    .unwrap()
                    .push(personal.clone());
                assert_eq!(f.json(path), expected);
            }
            assert!(
                !String::from_utf8_lossy(&f.ok(&["doctor"]).stdout).contains("legacy hook format")
            );
        }
        f.ok(&["uninstall"]);
        for (path, _) in files {
            assert_eq!(
                f.json(path),
                json!({"hooks":{"Stop":[{"hooks":[personal]}]}})
            );
        }
    }
}

#[test]
fn invalid_host_specific_template_arguments_are_refused() {
    let f = Fixture::new();
    f.ok(&["build"]);
    for (host, path, field, wrong) in [
        (
            "claude",
            "dist/claude/settings.json",
            "args",
            json!(["hook", "prompt"]),
        ),
        (
            "codex",
            "dist/codex/hooks.json",
            "commandWindows",
            json!("& 'wf-harness.exe' hook prompt --host codex"),
        ),
    ] {
        let path = f.repo.join(path);
        let mut template: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        template["hooks"]["Stop"][0]["hooks"][0][field] = wrong;
        write(&path, serde_json::to_vec(&template).unwrap());
        let out = f.cmd(&["install", "--tool", host]).output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("unexpected hook arguments"));
    }
}

#[test]
fn a_separate_user_group_can_call_the_same_executable_with_other_args() {
    let f = Fixture::new();
    f.ok(BOTH);
    let mut settings = f.json("claude/settings.json");
    let mut user = settings["hooks"]["Stop"][0].clone();
    user["matcher"] = "personal".into();
    user["hooks"][0]["args"] = json!(["config"]);
    settings["hooks"]["Stop"] = json!([user]);
    write(&f.at("claude/settings.json"), settings.to_string());
    f.ok(&["uninstall"]);
    assert_eq!(
        f.json("claude/settings.json")["hooks"]["Stop"],
        json!([user])
    );
}

#[test]
fn hook_extra_keys_are_preserved_and_owned_edits_warn() {
    let f = Fixture::new();
    f.ok(BOTH);
    let file = "claude/settings.json";
    let mut settings = f.json(file);
    settings["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(15);
    write(&f.at(file), settings.to_string());
    let doctor = f.ok(&["doctor"]);
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("claude: owned hook modified"));
    assert!(!f.cmd(BOTH).output().unwrap().status.success());
    f.leftovers(&["uninstall"]);
    assert_eq!(f.json(file), settings);

    // As a pre-existing user hook the extra key also prevents deduplication.
    let fresh = Fixture::new();
    let mut group = settings["hooks"]["Stop"][0].clone();
    group["hooks"][0]["command"] = json!(fresh.wf.join("bin").join("wf-harness.exe"));
    let original = json!({"hooks":{"Stop":[group]}});
    write(&fresh.at(file), original.to_string());
    fresh.ok(BOTH);
    assert_eq!(
        fresh.json(file)["hooks"]["Stop"].as_array().unwrap().len(),
        2
    );
    fresh.ok(&["uninstall"]);
    assert_eq!(fresh.json(file), original);
}

#[test]
fn compaction_is_top_level_and_reversible_on_both_hosts() {
    let f = Fixture::new();
    let settings = b"\xef\xbb\xbf{ \"personal\" : true }\r\n";
    let config = b"# personal\r\n[example]\r\nmodel_auto_compact_token_limit = 123";
    write(&f.at("claude/settings.json"), settings);
    write(&f.at("codex/config.toml"), config);
    let install = |name: &str| f.ok(&["install", "--tool", "both", "--preset", name]);
    let check = |threshold: Option<i64>| {
        let parsed: toml::Value = toml::from_str(&f.config()).unwrap();
        assert_eq!(
            parsed
                .get("model_auto_compact_token_limit")
                .and_then(toml::Value::as_integer),
            threshold
        );
        assert_eq!(
            parsed["example"]["model_auto_compact_token_limit"].as_integer(),
            Some(123)
        );
        assert_eq!(
            f.json("claude/settings.json")
                .get("autoCompactWindow")
                .and_then(Value::as_i64),
            threshold
        );
        assert!(f
            .json("codex/hooks.json")
            .get("autoCompactWindow")
            .is_none());
    };
    install("lite");
    check(None);
    let lite_config = f.config();
    let lite_settings = fs::read(f.at("claude/settings.json")).unwrap();
    install("full");
    check(Some(700000));
    let full_config = f.config();
    f.ok(BOTH);
    assert_eq!(f.config(), full_config);
    install("lite");
    check(None);
    assert_eq!(f.config(), lite_config);
    assert_eq!(
        fs::read(f.at("claude/settings.json")).unwrap(),
        lite_settings
    );
    f.ok(&["preset", "use", "full"]);
    check(Some(700000));
    f.ok(&["preset", "use", "lite"]);
    check(None);
    install("full");
    f.ok(&["uninstall"]);
    assert_eq!(fs::read(f.at("claude/settings.json")).unwrap(), settings);
    assert_eq!(fs::read(f.at("codex/config.toml")).unwrap(), config);
}

#[test]
fn compaction_uninstall_preserves_resaved_crlf_config() {
    let f = Fixture::new();
    let path = f.at("codex/config.toml");
    write(&path, "# personal\n[example]\nvalue = 1\n");
    f.ok(&["install", "--tool", "codex", "--preset", "full"]);
    write(
        &path,
        f.config().replace("\r\n", "\n").replace('\n', "\r\n"),
    );
    f.ok(&["uninstall"]);
    assert_eq!(
        fs::read(path).unwrap(),
        b"# personal\r\n[example]\r\nvalue = 1\r\n"
    );
}

#[test]
fn removed_compaction_stays_absent_until_force_or_a_preset_change() {
    let f = Fixture::new();
    let full = ["install", "--tool", "both", "--preset", "full"];
    let config = f.at("codex/config.toml");
    let settings = f.at("claude/settings.json");
    f.ok(&full);
    for reset_with_force in [true, false] {
        write(
            &config,
            f.config()
                .lines()
                .filter(|line| !line.ends_with("# wf:compaction"))
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        );
        let mut json = f.json("claude/settings.json");
        json.as_object_mut().unwrap().remove("autoCompactWindow");
        write(&settings, json.to_string());
        let out = f.cmd(&full).output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        f.ok(BOTH);
        f.ok(&full);
        assert!(!f.config().contains("# wf:compaction"));
        assert!(f
            .json("claude/settings.json")
            .get("autoCompactWindow")
            .is_none());
        if reset_with_force {
            f.ok(&["install", "--tool", "both", "--force"]);
        } else {
            f.ok(&["preset", "use", "lite"]);
            f.ok(&["preset", "use", "full"]);
        }
        assert!(f.config().contains("700000 # wf:compaction"));
        assert_eq!(f.json("claude/settings.json")["autoCompactWindow"], 700000);
    }
}

#[test]
fn plain_install_applies_retained_full_preset_only_to_selected_hosts() {
    let f = Fixture::new();
    f.ok(&["preset", "use", "full"]);
    assert!(!f.at("claude/settings.json").exists() && !f.at("codex/config.toml").exists());
    f.ok(&["install", "--tool", "claude"]);
    assert_eq!(f.json("claude/settings.json")["autoCompactWindow"], 700000);
    assert!(!f.at("codex/config.toml").exists());
    f.ok(&["install", "--tool", "codex", "--dry-run"]);
    assert!(!f.at("codex/config.toml").exists());
    f.ok(&["install", "--tool", "codex"]);
    let config: toml::Value = toml::from_str(&f.config()).unwrap();
    assert_eq!(
        config["model_auto_compact_token_limit"].as_integer(),
        Some(700000)
    );
    f.ok(&["uninstall", "--tool", "claude"]);
    assert!(!f.at("claude/settings.json").exists());
    assert_eq!(toml::from_str::<toml::Value>(&f.config()).unwrap(), config);
    f.ok(&["uninstall", "--tool", "codex"]);
    assert!(!f.at("codex/config.toml").exists());
}

#[test]
fn compaction_preserves_existing_and_edited_settings() {
    let f = Fixture::new();
    let full = ["install", "--tool", "both", "--preset", "full"];
    let claude = f.at("claude/settings.json");
    let codex = f.at("codex/config.toml");
    let settings = b"{ \"autoCompactWindow\" : 700000 }";
    let config = b"'model_auto_compact_token_limit' = 123456 # personal";
    write(&claude, settings);
    write(&codex, config);
    let note = f.ok(&full);
    assert!(String::from_utf8_lossy(&note.stderr).contains("keeping existing user setting"));
    let manifest = f.json("profile/.wf/install-manifest.json");
    for key in [".claude/settings.json", ".codex/config.toml"] {
        assert!(manifest["entries"][key].get("compaction_added").is_none());
    }
    f.ok(&["uninstall"]);
    assert_eq!(fs::read(&claude).unwrap(), settings);
    assert_eq!(fs::read(&codex).unwrap(), config);
    for switch_first in [false, true] {
        fs::remove_file(&claude).unwrap();
        fs::remove_file(&codex).unwrap();
        f.ok(&full);
        let mut edited = f.json("claude/settings.json");
        edited["autoCompactWindow"] = 321000.into();
        write(&claude, edited.to_string());
        write(&codex, f.config().replace("700000", "321000"));
        let out = if switch_first {
            f.cmd(&["install", "--tool", "both", "--preset", "lite"])
                .output()
                .unwrap()
        } else {
            f.cmd(&["uninstall", "--force"]).output().unwrap()
        };
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        let warnings = String::from_utf8_lossy(&out.stderr);
        assert!(
            warnings.contains("autoCompactWindow")
                && warnings.contains("model_auto_compact_token_limit")
        );
        if switch_first {
            f.ok(&["uninstall"]);
        }
        assert_eq!(
            f.json("claude/settings.json"),
            json!({"autoCompactWindow":321000})
        );
        let parsed: toml::Value = toml::from_str(&f.config()).unwrap();
        assert_eq!(
            parsed["model_auto_compact_token_limit"].as_integer(),
            Some(321000)
        );
        assert!(parsed.get("mcp_servers").is_none());
    }
}

#[test]
fn doctor_markitdown_reports_interpreter_and_optional_extras() {
    let f = Fixture::new();
    f.ok(BOTH);
    let python = shim(
        &f.bin,
        "python",
        r#"if "%~2"=="-m" exit /b %WF_HELP%
if "%~3"=="import pdfminer.high_level, pdfplumber, mammoth, lxml.etree, pptx" exit /b %WF_EXTRAS%
echo 0.1.8"#,
        r#"if [ "$2" = "-m" ]; then exit "$WF_HELP"; fi
if [ "$3" = 'import pdfminer.high_level, pdfplumber, mammoth, lxml.etree, pptx' ]; then exit "$WF_EXTRAS"; fi
echo 0.1.8"#,
    );
    for (help, extras, message) in [
        ("1", "0", "markitdown: unavailable"),
        ("0", "1", "warning: MarkItDown PDF/DOCX/PPTX imports failed"),
        ("0", "0", "markitdown PDF/DOCX/PPTX imports: ok"),
    ] {
        let out = f
            .cmd(&["doctor"])
            .env("WF_HELP", help)
            .env("WF_EXTRAS", extras)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains(message) && text.contains(python.to_str().unwrap()),
            "{text}"
        );
        assert_eq!(
            text.contains(r#"python -m pip install "markitdown[pdf,docx,pptx]""#),
            help == "1" || extras == "1"
        );
    }
}

#[test]
fn doctor_warns_on_old_or_unparseable_host_versions() {
    let f = Fixture::new();
    f.ok(BOTH);
    for (claude, codex, warn) in [
        ("2.1.138", "0.169.99", true),
        ("unparseable", "unknown", true),
        ("2.1.139", "0.170.0", false),
        ("2.10.0", "0.171.0", false),
    ] {
        let out = f
            .cmd(&["doctor"])
            .env("WF_CLAUDE_VERSION", claude)
            .env("WF_CODEX_VERSION", codex)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            text.contains("warning: claude requires 2.1.139"),
            warn,
            "{text}"
        );
        assert_eq!(
            text.contains("warning: codex requires 0.170.0"),
            warn,
            "{text}"
        );
    }
}

#[cfg(windows)]
#[test]
fn powershell_executes_installed_command_with_quoted_harness_path() {
    let mut f = Fixture::new();
    f.wf = f.at("O'Brien 한글 ‘a’b‚c‛ workflow space");
    f.ok(&["install", "--tool", "codex"]);
    let installed = f.json("codex/hooks.json");
    let command = installed["hooks"]["UserPromptSubmit"][0]["hooks"][0]["commandWindows"]
        .as_str()
        .unwrap();
    let exe = f.wf.join("bin/wf-harness.exe");
    fs::remove_file(&exe).unwrap(); // replace the fixture's dummy file with an argv probe
    let powershell = |script: &str| {
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("WF_TEST_EXE", &exe)
            .env("APPDATA", f.at("roaming"))
            .env(
                "PSModuleAnalysisCachePath",
                f.home.join("ModuleAnalysisCache"),
            )
            .env("HOME", &f.home)
            .env("USERPROFILE", &f.home)
            .env("WF_HOME", &f.wf)
            .env("LOCALAPPDATA", &f.home)
            .current_dir(f.temp.path())
            .output()
            .unwrap()
    };
    let build = powershell(
        r#"
$ErrorActionPreference = 'Stop'
Add-Type -OutputAssembly $env:WF_TEST_EXE -OutputType ConsoleApplication -TypeDefinition 'public class Probe { public static void Main(string[] args) { System.Console.WriteLine(string.Join("|", args)); } }'
"#,
    );
    assert!(build.status.success(), "{build:?}");
    let out = powershell(command);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        "hook|prompt|--host|codex"
    );
}

#[test]
fn edited_hooks_and_original_toml_survive() {
    let f = Fixture::new();
    let cfg = b"# comment\r\n[unrelated]\r\nvalue = 'original'";
    write(&f.at("codex/config.toml"), cfg);
    let keep = json!({"type":"command","command":"my own hook"});
    let duplicate = json!({"type":"command","command":f.wf.join("bin").join("wf-harness.exe"),"args":["hook","prompt"]});
    let initial = json!({"theme":"dark","hooks":{"Stop":[{"matcher":"personal","hooks":[keep]}],"UserPromptSubmit":[{"hooks":[duplicate]}]}});
    write(
        &f.at("claude/settings.json"),
        serde_json::to_vec(&initial).unwrap(),
    );
    f.ok(BOTH);
    let mut settings = f.json("claude/settings.json");
    assert_eq!(
        settings["hooks"]["UserPromptSubmit"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    settings["theme"] = "light".into();
    settings["hooks"]["Stop"][1]["hooks"]
        .as_array_mut()
        .unwrap()
        .push(keep.clone());
    write(
        &f.at("claude/settings.json"),
        serde_json::to_vec(&settings).unwrap(),
    );
    f.ok(&["uninstall"]);
    let mut expected = initial;
    expected["theme"] = "light".into();
    expected["hooks"]["Stop"]
        .as_array_mut()
        .unwrap()
        .push(json!({"hooks":[keep]}));
    assert_eq!(f.json("claude/settings.json"), expected);
    assert_eq!(fs::read(f.at("codex/config.toml")).unwrap(), cfg);
}

#[test]
fn invalid_configs_refused_before_any_writes() {
    let f = Fixture::new();
    for (p, b) in [
        ("claude/settings.json", b"[".as_slice()),
        ("codex/hooks.json", b"\xff\xfe{\0"),
        ("claude/settings.json", br#"{"x":1,"x":2}"#),
        (
            "codex/config.toml",
            b"[mcp_servers.'pipeline_workers']\ncommand='user'",
        ),
        ("codex/config.toml", b"invalid ["),
    ] {
        write(&f.at(p), b);
        let out = f.cmd(BOTH).output().unwrap();
        assert!(!out.status.success(), "{p}");
        assert_eq!(fs::read(f.at(p)).unwrap(), b);
        assert!(!f.wf.exists() && !f.home.join(".wf").exists() && !f.at("claude.log").exists());
        fs::remove_file(f.at(p)).unwrap();
    }
}

#[test]
fn dry_run_and_npm_failure_preserve_unmanaged_content() {
    let f = Fixture::new();
    let out = f.ok(&[
        "install",
        "--source",
        f.repo.to_str().unwrap(),
        "--tool",
        "both",
        "--dry-run",
        "--set-plugin-env",
    ]);
    let plan = String::from_utf8(out.stdout).unwrap();
    for s in [
        "config.toml",
        "settings.json",
        "hooks.json",
        "node",
        "npm ci",
        "mcp add",
        "HKCU",
    ] {
        assert!(plan.contains(s), "{s}");
    }
    assert!(!f.home.join(".wf").exists() && !f.at("claude.log").exists() && !f.wf.exists());
    write(&f.at("registration"), "personal MCP");
    let o = f.cmd(BOTH).env("WF_FAIL_NPM", "1").output().unwrap();
    assert!(o.status.success() && String::from_utf8_lossy(&o.stderr).contains("npm ci failed"));
    assert_eq!(f.cmd(&["doctor"]).output().unwrap().status.code(), Some(1));
    let log = fs::read(f.at("claude.log")).unwrap();
    let manifest = fs::read(f.home.join(".wf/install-manifest.json")).unwrap();
    f.ok(&["uninstall", "--dry-run"]);
    assert_eq!(fs::read(f.at("claude.log")).unwrap(), log);
    assert_eq!(
        fs::read(f.home.join(".wf/install-manifest.json")).unwrap(),
        manifest
    );
    write(
        &f.wf.join("bridge/node_modules/fixture"),
        "personal dependency edit",
    );
    f.leftovers(&["uninstall"]);
    assert_eq!(fs::read(f.at("registration")).unwrap(), b"personal MCP");
    assert_eq!(
        fs::read(f.wf.join("bridge/node_modules/fixture")).unwrap(),
        b"personal dependency edit"
    );
}

#[test]
fn pending_journal_blocks_host_commands() {
    let f = Fixture::new();
    write(&f.home.join(".wf/pending-manifest.json"), "{}");
    assert_eq!(f.cmd(&["doctor"]).output().unwrap().status.code(), Some(3));
    assert!(!f.cmd(BOTH).output().unwrap().status.success());
    assert!(!f.at("claude.log").exists() && !f.at("npm.log").exists());
}

#[test]
fn recovered_npm_output_is_preserved_and_reinstalled() {
    let f = Fixture::new();
    let no_npm = ["install", "--tool", "both", "--no-npm"];
    f.ok(&no_npm);
    let manifest = f.json("profile/.wf/install-manifest.json");
    let modules = f.wf.join("bridge/node_modules");
    write(&modules.join("partial"), "interrupted");
    let pending = json!({
        "state":"pending", "old":manifest, "new":manifest,
        "backup_dir":".wf/backups/1-0", "changes":[],
        "commands":[{"operation":"npm","program":"npm","owners":["claude","codex"]}],
        "active":0, "applied":[]
    });
    write(
        &f.home.join(".wf/pending-manifest.json"),
        serde_json::to_vec(&pending).unwrap(),
    );
    f.ok(&["recover"]);
    f.ok(&no_npm);
    assert!(!f.at("npm.log").exists());
    assert_eq!(fs::read(modules.join("partial")).unwrap(), b"interrupted");
    let doctor = f.cmd(&["doctor"]).output().unwrap();
    assert_eq!(doctor.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("without --no-npm"));
    write(
        &modules
            .with_file_name("node_modules.unverified-123")
            .join("old"),
        "stale",
    );
    let failed = f.cmd(BOTH).env("WF_FAIL_NPM", "1").output().unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("restoring previous node_modules"));
    assert_eq!(fs::read(modules.join("partial")).unwrap(), b"interrupted");
    assert!(!modules.join("fixture").exists());
    assert_eq!(f.json("profile/.wf/install-manifest.json"), manifest);
    f.ok(BOTH);
    let displaced: Vec<_> = fs::read_dir(modules.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("node_modules.unverified-")
        })
        .collect();
    assert_eq!(
        displaced,
        [modules.with_file_name("node_modules.unverified-123")]
    );
    assert!(!modules.join("partial").exists());
    f.ok(&["doctor"]);
    f.ok(BOTH);
    assert_eq!(
        fs::read_to_string(f.at("npm.log")).unwrap().lines().count(),
        2
    );
    write(&modules.join("fixture"), "modified dependency");
    f.ok(BOTH);
    assert_eq!(
        fs::read_to_string(f.at("npm.log")).unwrap().lines().count(),
        3
    );
    f.ok(&["doctor"]);
}

#[test]
fn rollback_restores_the_displaced_dependency_tree() {
    let f = Fixture::new();
    let modules = f.wf.join("bridge/node_modules");
    write(&modules.join("personal"), b"original");
    let out = f.cmd(BOTH).env("WF_FAIL_ADD", "1").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("claude mcp add failed"));
    assert_eq!(fs::read(modules.join("personal")).unwrap(), b"original");
    assert!(!modules.join("fixture").exists());
    assert!(!modules.join(".wf-displaced-owner").exists());
    assert!(!f.home.join(".wf/pending-manifest.json").exists());
}

#[test]
fn absent_owned_command_clears_receipt_beside_plain_user_group() {
    let f = Fixture::new();
    let personal = json!([{"hooks":[{"type":"command","command":"personal hook"}]}]);
    write(
        &f.at("codex/hooks.json"),
        json!({"hooks":{"Stop":personal}}).to_string(),
    );
    f.ok(BOTH);
    let mut hooks = f.json("codex/hooks.json");
    hooks["hooks"]["Stop"] = personal.clone();
    write(
        &f.at("codex/hooks.json"),
        serde_json::to_vec(&hooks).unwrap(),
    );
    let result = f.ok(&["uninstall"]);
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("owned Stop hook group already absent")
    );
    assert_eq!(f.json("codex/hooks.json")["hooks"]["Stop"], personal);
    assert!(!f.home.join(".wf/install-manifest.json").exists());
}

#[test]
fn replacement_hook_group_retains_receipt() {
    let f = Fixture::new();
    f.ok(BOTH);
    let mut hooks = f.json("codex/hooks.json");
    hooks["hooks"]["Stop"][0]["hooks"] = json!([{"type":"command","command":"replacement"}]);
    write(&f.at("codex/hooks.json"), hooks.to_string());
    let out = f.leftovers(&["uninstall"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("may have user edits"));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("hooks.json") && error.contains("Stop") && error.contains("retry uninstall")
    );
    assert_eq!(f.json("codex/hooks.json"), hooks);
    assert!(
        f.json("profile/.wf/install-manifest.json")["entries"][".codex/hooks.json"].is_object()
    );
}

#[test]
fn reinstall_invalidates_clean_receipt_and_stale_receipt_cannot_purge() {
    let f = Fixture::new();
    let key = ".codex/hooks.json";
    let original = b"{\"personal\":true}";
    let receipt = f.home.join(".wf/clean-uninstall.json");
    let manifest = f.home.join(".wf/install-manifest.json");
    let purge = &["uninstall", "--purge", "--yes"];
    f.ok(BOTH);
    f.ok(&["uninstall"]);
    let saved = fs::read(&receipt).unwrap();
    let issued = fs::metadata(&receipt).unwrap().modified().unwrap();
    write(&f.at("codex/hooks.json"), original);
    f.ok(&["install", "--tool", "both", "--dry-run"]);
    assert_eq!(fs::read(&receipt).unwrap(), saved);
    f.ok(BOTH);
    assert!(!receipt.exists());
    let entry = &f.json("profile/.wf/install-manifest.json")["entries"][key];
    let backup = f.home.join(entry["replaced"][0]["path"].as_str().unwrap());
    let state = f.wf.join("state/user");
    write(&state, b"state");

    // A legacy receipt beside a live manifest must not start uninstalling.
    write(&receipt, &saved);
    let out = f.cmd(purge).output().unwrap();
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("manifest exists")
    );
    assert!(manifest.exists() && receipt.exists());
    fs::remove_file(&manifest).unwrap();
    fs::remove_file(&receipt).unwrap();
    let out = f.cmd(purge).output().unwrap();
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("without a recorded clean uninstall")
    );
    assert_eq!(fs::read(&backup).unwrap(), original);

    // A receipt left by an older installer must also fail the age check.
    write(&receipt, saved);
    fs::File::options()
        .write(true)
        .open(&receipt)
        .unwrap()
        .set_modified(issued)
        .unwrap();
    let out = f.cmd(purge).output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("newer than"));
    assert!(receipt.exists());
    assert_eq!(fs::read(backup).unwrap(), original);
    assert_eq!(fs::read(state).unwrap(), b"state");
}

#[test]
fn missing_hooks_keep_the_original_referenced_across_uninstall_and_prune() {
    let f = Fixture::new();
    let path = f.at("codex").join("hooks.json");
    let original = b"{\"personal\":1}";
    write(&path, original);
    f.ok(BOTH);
    // Two newer nonempty backup sets make uninstall archive the original.
    for seq in 0..2 {
        write(
            &f.home
                .join(format!(".wf/backups/99999999999999999999-{seq}/file")),
            b"saved",
        );
    }
    fs::remove_file(&path).unwrap();
    for _ in 0..2 {
        let out = f.leftovers(&["uninstall", "--purge", "--yes"]);
        let m = f.json("profile/.wf/install-manifest.json");
        let relative = m["entries"][".codex/hooks.json"]["replaced"][0]["path"]
            .as_str()
            .unwrap();
        assert!(relative.starts_with(".wf/backups/originals/"));
        let backup = f.home.join(relative);
        let guidance = format!(
            "restore {} to {} and rerun wf uninstall",
            backup.display(),
            path.display()
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(&guidance), "{stderr}");
        f.ok(&["backups", "prune", "--keep", "0"]);
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert!(!f.home.join(".wf/clean-uninstall.json").exists());
    }
    let m = f.json("profile/.wf/install-manifest.json");
    let backup = m["entries"][".codex/hooks.json"]["replaced"][0]["path"]
        .as_str()
        .unwrap();
    fs::copy(f.home.join(backup), &path).unwrap();
    f.ok(&["uninstall"]);
    assert_eq!(fs::read(path).unwrap(), original);
    assert!(!f.home.join(".wf/install-manifest.json").exists());
    assert!(f.home.join(".wf/clean-uninstall.json").is_file());
}

#[test]
fn uninstall_accepts_a_restored_config_with_a_recorded_original() {
    use sha2::{Digest, Sha256};

    let f = Fixture::new();
    f.ok(&["install", "--tool", "codex"]);
    let destination = f.at("codex").join("config.toml");
    let key = ".codex/config.toml";
    let original = b"[mcp_servers.pipeline_workers]\ncommand = 'personal'\n";
    // Older manifests can record a replaced config with its own unmarked MCP table.
    let relative = ".wf/backups/1-0/.codex/config.toml";
    let backup = f.home.join(relative);
    write(&backup, original);
    let manifest_path = "profile/.wf/install-manifest.json";
    let mut manifest = f.json(manifest_path);
    manifest["entries"][key]["created"] = false.into();
    manifest["entries"][key]["replaced"] = json!([{
        "path": relative, "sha256": format!("{:x}", Sha256::digest(original))
    }]);
    write(&f.at(manifest_path), serde_json::to_vec(&manifest).unwrap());
    fs::remove_file(&destination).unwrap();

    let out = f.leftovers(&["uninstall"]);
    let guidance = format!(
        "restore {} to {} and rerun wf uninstall",
        backup.display(),
        destination.display()
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains(&guidance));
    fs::copy(backup, &destination).unwrap();
    f.ok(&["uninstall"]);
    assert_eq!(fs::read(destination).unwrap(), original);
    assert!(!f.at(manifest_path).exists());
}

#[test]
fn purge_waits_for_clean_full_uninstall_and_confirmation() {
    let f = Fixture::new();
    fs::create_dir_all(f.at("claude/agents")).unwrap();
    f.ok(BOTH);
    let state = f.wf.join("state/panel");
    write(&state, b"session");
    write(&f.wf.join("backups/user"), b"backup");
    let hooks = fs::read(f.at("codex/hooks.json")).unwrap();
    write(&f.at("codex/hooks.json"), b"{broken");
    f.ok(&["uninstall", "--tool", "claude", "--purge", "--yes"]);
    assert!(state.exists() && f.at("claude/agents").is_dir());
    f.leftovers(&["uninstall", "--purge", "--yes"]);
    assert!(state.exists() && f.home.join(".wf/backups").is_dir());
    write(&f.at("codex/hooks.json"), hooks);
    let preview = f.ok(&["uninstall", "--purge"]);
    assert!(String::from_utf8_lossy(&preview.stdout)
        .contains(state.parent().unwrap().to_str().unwrap()));
    assert!(!f.at("codex").exists() && state.exists() && f.wf.join("backups/user").exists());
    f.ok(&["uninstall", "--purge", "--yes"]);
    assert!(!state.exists() && !f.home.join(".wf").exists());
    assert_eq!(fs::read(f.wf.join("backups/user")).unwrap(), b"backup");
    assert!(f.at("claude/agents").is_dir());
}

#[test]
fn purge_preserves_existing_state_and_backup_directories_and_checks_receipt_roots() {
    let f = Fixture::new();
    let personal = [
        f.wf.join("state/nested/user"),
        f.wf.join("backups/user"),
        f.home.join(".wf/backups/user"),
        f.home.join(".wf/backups/1-0/personal"),
        f.home.join(".wf/backups/2-0/personal"),
        f.home.join(".wf/backups/3-0/personal"),
        f.home.join(".wf/backups/4-0/personal"),
    ];
    for file in &personal {
        write(file, b"personal");
    }
    f.ok(BOTH);
    f.ok(&["uninstall"]);
    let receipt = f.home.join(".wf/clean-uninstall.json");
    let wrong = f
        .cmd(&["uninstall", "--purge", "--yes"])
        .env("WF_HOME", f.at("other"))
        .output()
        .unwrap();
    assert!(!wrong.status.success() && receipt.exists());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("receipt roots differ"));
    f.ok(&["uninstall", "--purge", "--yes"]);
    for file in &personal {
        assert_eq!(fs::read(file).unwrap(), b"personal");
    }
    assert!(!receipt.exists());
}

#[test]
fn force_purge_rejected_before_uninstall() {
    let f = Fixture::new();
    f.ok(BOTH);
    let before = f.json("profile/.wf/install-manifest.json");
    let out = f
        .cmd(&["uninstall", "--force", "--purge", "--yes"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && error.contains("--force") && error.contains("--purge"));
    assert_eq!(f.json("profile/.wf/install-manifest.json"), before);
}

#[cfg(windows)]
#[test]
fn purge_does_not_follow_nested_junction() {
    let f = Fixture::new();
    f.ok(BOTH);
    let target = f.at("outside");
    write(&target.join("personal"), "keep");
    let parent = f.wf.join("state/subtree");
    fs::create_dir(&parent).unwrap();
    let junction = parent.join("linked");
    let made = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .output()
        .unwrap();
    if !made.status.success() {
        eprintln!("junction unavailable: {made:?}");
        return;
    }
    f.ok(&["uninstall", "--purge", "--yes"]);
    assert!(!junction.exists() && !parent.exists());
    assert_eq!(fs::read(target.join("personal")).unwrap(), b"keep");
}

#[cfg(windows)]
#[test]
fn locked_backup_warns_after_clean_uninstall_and_purge_can_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    f.ok(BOTH);
    let sets = f.home.join(".wf/backups");
    for n in 1..=4 {
        write(&sets.join(format!("{n}-0/saved")), b"data");
    }
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(sets.join("1-0/saved"))
        .unwrap();
    let state = f.wf.join("state/live");
    write(&state, b"running");
    let state_handle = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&state)
        .unwrap();
    let result = f.ok(&["uninstall"]);
    assert!(String::from_utf8_lossy(&result.stderr).contains("could not prune"));
    let receipt = f.home.join(".wf/clean-uninstall.json");
    assert!(receipt.is_file() && !f.at("codex").exists());
    let failed = f.cmd(&["uninstall", "--purge", "--yes"]).output().unwrap();
    assert!(!failed.status.success() && receipt.exists());
    let diagnostic = String::from_utf8_lossy(&failed.stderr);
    assert!(diagnostic.contains("then retry") && diagnostic.contains("live"));
    drop(state_handle);
    drop(held);
    f.ok(&["uninstall", "--purge", "--yes"]);
    assert!(!sets.exists() && !receipt.exists());
}

#[test]
fn state_file_warns_after_commit_and_survives_purge() {
    let f = Fixture::new();
    let state = f.wf.join("state");
    write(&state, b"personal");
    let out = f.ok(BOTH);
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("warning:") && error.contains(&state.display().to_string()));
    assert!(!f.home.join(".wf/pending-manifest.json").exists());
    f.ok(&["uninstall", "--purge", "--yes"]);
    assert_eq!(fs::read(state).unwrap(), b"personal");
}

#[cfg(windows)]
#[test]
fn linked_modules_and_state_are_left_untouched() {
    let f = Fixture::new();
    let target = f.at("outside");
    write(&target.join("personal"), b"keep");
    let bridge = f.wf.join("bridge");
    fs::create_dir_all(&bridge).unwrap();
    let modules = bridge.join("node_modules");
    let state = f.wf.join("state");
    for junction in [&modules, &state] {
        let made = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(junction)
            .arg(&target)
            .output()
            .unwrap();
        if !made.status.success() {
            eprintln!("junction unavailable: {made:?}");
            return;
        }
    }
    let out = f.ok(BOTH);
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("skipping npm ci") && error.contains(&state.display().to_string()));
    assert!(!f.at("npm.log").exists());
    assert!(!f.home.join(".wf/pending-manifest.json").exists());
    assert!(modules.join("personal").exists());
    assert!(!target.join(".wf-installer-owner").exists());
    f.ok(&["uninstall", "--purge", "--yes"]);
    assert_eq!(fs::read(target.join("personal")).unwrap(), b"keep");
}

#[cfg(windows)]
#[test]
fn locked_displaced_tree_warns_and_post_commit_work_continues() {
    use sha2::{Digest, Sha256};
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    let stale = f.wf.join("bridge").join("node_modules.unverified-123");
    let locked = stale.join("locked");
    write(&locked, b"in use");
    write(
        &stale.join(".wf-displaced-owner"),
        b"agent-workflow-kit installer v1\n",
    );
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&locked)
        .unwrap();
    let journal = f.home.join(".wf/pending-manifest.json");
    // First installation runs npm, the second verifies its existing output.
    for _ in 0..2 {
        let out = f.ok(BOTH);
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(
            error.contains("warning: could not clean")
                && error.contains(&stale.display().to_string())
        );
        assert!(!journal.exists() && f.wf.join("state/.wf-installer-owner").is_file());
    }
    // Simulate interruption after publication and before journal retirement.
    let manifest = fs::read(f.home.join(".wf/install-manifest.json")).unwrap();
    let record = json!({
        "state":"pending", "old":null, "new":serde_json::from_slice::<Value>(&manifest).unwrap(),
        "backup_dir":".wf/backups/1-0",
        "changes":[{"path":".wf/install-manifest.json","before":null,"after":format!("{:x}", Sha256::digest(&manifest))}],
        "commands":[{"operation":"npm","program":"ignored","owners":["claude","codex"],"displaced":123}],
        "completed_commands":1,"applied":[0]
    });
    write(&journal, serde_json::to_vec(&record).unwrap());
    for command in ["recover", "uninstall"] {
        let out = f.ok(&[command]);
        assert!(String::from_utf8_lossy(&out.stderr).contains("warning: could not clean"));
        assert!(!journal.exists() && locked.is_file());
    }
    assert!(f.home.join(".wf/clean-uninstall.json").is_file());
    drop(held);
    f.ok(&["uninstall", "--purge", "--yes"]);
    assert!(!stale.exists());
}

#[test]
fn failed_force_install_releases_its_backup_protection() {
    let f = Fixture::new();
    let server = f.wf.join("bridge/src/server.mjs");
    write(&server, b"before");
    let out = f
        .cmd(&["install", "--tool", "both", "--force"])
        .env("WF_FAIL_ADD", "1")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("claude mcp add failed"));
    assert_eq!(fs::read(server).unwrap(), b"before");
    assert!(!f.home.join(".wf/pending-manifest.json").exists());
    let list = String::from_utf8(f.ok(&["backups", "list"]).stdout).unwrap();
    assert!(!list.is_empty() && !list.contains("force backup"));
}

#[test]
fn uninstall_and_receipt_retry_clean_stale_displacements() {
    let f = Fixture::new();
    f.ok(BOTH);
    let stale = f.wf.join("bridge/node_modules.unverified-123/old");
    let personal = f.wf.join("bridge/node_modules.unverified-personal/notes");
    write(&stale, b"displaced");
    write(
        &stale.with_file_name(".wf-displaced-owner"),
        b"agent-workflow-kit installer v1\n",
    );
    write(&personal, b"keep");
    f.ok(&["uninstall"]);
    assert!(!stale.exists() && personal.exists());
    write(&stale, b"displaced");
    write(
        &stale.with_file_name(".wf-displaced-owner"),
        b"agent-workflow-kit installer v1\n",
    );
    f.ok(&["uninstall", "--purge", "--yes"]);
    assert!(!stale.exists() && personal.exists());
}

#[test]
fn rolled_back_first_install_leaves_no_empty_backup_set() {
    let f = Fixture::new();
    let failed = f.cmd(BOTH).env("WF_FAIL_ADD", "1").output().unwrap();
    assert!(!failed.status.success());
    assert!(!f.home.join(".wf/pending-manifest.json").exists());
    assert!(fs::read_dir(f.home.join(".wf/backups"))
        .unwrap()
        .all(|item| !item.unwrap().file_type().unwrap().is_dir()));
}

#[test]
fn failed_add_restores_files_dependencies_and_unlocks_retry() {
    let f = Fixture::new();
    let original = b"{ \"theme\": \"personal\" }\n";
    write(&f.at("claude/settings.json"), original);
    let out = f.cmd(BOTH).env("WF_FAIL_ADD", "1").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("claude mcp add failed"));
    assert_eq!(fs::read(f.at("claude/settings.json")).unwrap(), original);
    for path in [
        f.home.join(".wf/pending-manifest.json"),
        f.home.join(".wf/install-manifest.json"),
        f.at("codex/config.toml"),
        f.wf.join("bridge"),
        f.at("registration"),
    ] {
        assert!(!path.exists(), "{}", path.display());
    }
    f.ok(BOTH);
}

#[test]
fn drifted_host_items_are_reported_and_retained_for_retry() {
    let f = Fixture::new();
    f.ok(BOTH);
    let config = f.config();
    let settings = fs::read(f.at("claude/settings.json")).unwrap();
    let registration = fs::read_to_string(f.at("registration")).unwrap();
    let hooks = f.json("codex/hooks.json");
    let mut duplicate = hooks.clone();
    let groups = duplicate["hooks"]["Stop"].as_array_mut().unwrap();
    groups.push(groups[0].clone());
    write(
        &f.at("codex/config.toml"),
        format!("{config}timeout = 10\n"),
    );
    write(
        &f.at("codex/hooks.json"),
        serde_json::to_vec(&duplicate).unwrap(),
    );
    write(&f.at("claude/settings.json"), "{invalid");
    write(
        &f.at("registration"),
        registration.replace("WF_HOME=fixture", "WF_HOME=custom"),
    );
    let out = f.leftovers(&["uninstall"]);
    let warnings = String::from_utf8(out.stderr).unwrap();
    for item in [
        "Claude MCP",
        ".codex/config.toml",
        ".claude/settings.json",
        ".codex/hooks.json",
    ] {
        assert!(
            warnings
                .lines()
                .any(|l| l.starts_with("warning:") && l.contains(item)),
            "{warnings}"
        );
    }
    assert!(f.config().ends_with("timeout = 10\n"));
    assert_eq!(f.json("codex/hooks.json"), duplicate);
    assert_eq!(fs::read(f.at("claude/settings.json")).unwrap(), b"{invalid");
    assert!(!f.wf.join("bridge/src/server.mjs").exists());
    let edited_block = config.replace("# wf:end", "# user annotation\n# wf:end");
    write(&f.at("codex/config.toml"), &edited_block);
    let again = f.leftovers(&["uninstall", "--tool", "codex"]);
    assert!(String::from_utf8_lossy(&again.stderr).contains("block has user edits"));
    assert_eq!(f.config(), edited_block);
    write(&f.at("codex/config.toml"), config);
    write(
        &f.at("codex/hooks.json"),
        serde_json::to_vec(&hooks).unwrap(),
    );
    write(&f.at("claude/settings.json"), settings);
    write(
        &f.at("registration"),
        format!("New heading\n{registration}Status: changed\n"),
    );
    f.ok(&["uninstall"]);
    assert!(f.at("registration").exists() && !f.home.join(".wf/install-manifest.json").exists());
    f.ok(BOTH);
    f.ok(&["uninstall"]);
    assert!(f.at("registration").exists());
}

#[test]
fn missing_claude_leaves_only_its_receipt() {
    let f = Fixture::new();
    f.ok(BOTH);
    fs::remove_file(f.bin.join(if cfg!(windows) {
        "claude.cmd"
    } else {
        "claude"
    }))
    .unwrap();
    let out = f.leftovers(&["uninstall"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("claude missing"));
    assert!(f.at("registration").exists());
    let manifest = f.json("profile/.wf/install-manifest.json");
    assert!(manifest["entries"].as_object().unwrap().is_empty());
    assert!(manifest["external"]["claude_registration"].is_string());
}

#[test]
fn child_commands_preserve_unset_host_env_and_doctor_isolates_python() {
    let f = Fixture::new();
    shim(
        &f.bin,
        "python",
        ">>\"%WF_PY_LOG%\" echo %~1 %~2 %CD%\necho python",
        "echo \"$1 $2 $PWD\" >> \"$WF_PY_LOG\"\necho python",
    );
    for args in [BOTH, &["doctor"]] {
        let out = f
            .cmd(args)
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env("WF_PY_LOG", f.at("python.log"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let log = fs::read_to_string(f.at("claude.log")).unwrap();
    assert!(!log.contains("CLAUDE_CONFIG_DIR") && !log.contains("CODEX_HOME"));
    assert!(!f.at("npm-env").exists());
    let lines = fs::read_to_string(f.at("python.log")).unwrap();
    for arg in ["-E -m ", "-E -c "] {
        let cwd = lines.lines().find_map(|l| l.strip_prefix(arg)).unwrap();
        assert_ne!(Path::new(cwd), f.temp.path());
        assert!(!Path::new(cwd).exists());
    }
}

#[cfg(windows)]
#[test]
fn batch_shim_rejects_unsafe_command_argument() {
    let f = Fixture::new();
    let bad = f.at("node&tools");
    fs::create_dir(&bad).unwrap();
    fs::rename(f.bin.join("node.cmd"), bad.join("node.cmd")).unwrap();
    let path = std::env::join_paths([&bad, &f.bin]).unwrap();
    let out = f.cmd(BOTH).env("PATH", path).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsafe shell characters"));
    assert!(!f.at("registration").exists() && !f.home.join(".wf/pending-manifest.json").exists());
}

#[test]
fn plugin_registry_set_restore_and_failed_write_use_only_fake_powershell() {
    for failure in ["none", "registry", "manifest"] {
        let f = Fixture::new();
        shim(
            &f.bin,
            "powershell",
            r#"if defined WF_PLUGIN_AFTER goto write
type "%WF_FAKE_REG%"
exit /b 0
:write
if defined WF_FAIL_REG exit /b 1
>"%WF_FAKE_REG%" echo %WF_PLUGIN_AFTER%
>>"%WF_REG_LOG%" echo %WF_PLUGIN_BEFORE%
if defined WF_RACE_MANIFEST if not exist "%WF_RACE_MANIFEST%" echo concurrent edit>"%WF_RACE_MANIFEST%"
exit /b 0"#,
            r#"if test -z "$WF_PLUGIN_AFTER"; then /bin/cat "$WF_FAKE_REG"; exit; fi
test -z "$WF_FAIL_REG" || exit 1
echo "$WF_PLUGIN_AFTER" > "$WF_FAKE_REG"
echo "$WF_PLUGIN_BEFORE" >> "$WF_REG_LOG"
if test -n "$WF_RACE_MANIFEST" && ! test -f "$WF_RACE_MANIFEST"; then echo "concurrent edit" > "$WF_RACE_MANIFEST"; fi"#,
        );
        let original = json!({"value":"existing","kind":"ExpandString"});
        write(&f.at("fake-hkcu"), serde_json::to_vec(&original).unwrap());
        let call = |args: &[&str]| {
            let mut cmd = f.cmd(args);
            cmd.env("WF_FAKE_REG", f.at("fake-hkcu"))
                .env("WF_REG_LOG", f.at("reg.log"));
            if failure == "registry" {
                cmd.env("WF_FAIL_REG", "1");
            } else if failure == "manifest" {
                cmd.env("WF_RACE_MANIFEST", f.home.join(".wf/install-manifest.json"));
            }
            cmd.output().unwrap()
        };
        let out = call(&["install", "--tool", "both", "--set-plugin-env"]);
        assert_eq!(out.status.success(), failure == "none", "{out:?}");
        if failure == "manifest" {
            assert_eq!(
                fs::read_to_string(f.home.join(".wf/install-manifest.json"))
                    .unwrap()
                    .trim(),
                "concurrent edit"
            );
            assert_eq!(
                fs::read_to_string(f.at("reg.log")).unwrap().lines().count(),
                2
            );
        }
        if failure != "none" {
            assert!(!f.at("registration").exists());
            assert!(!f.home.join(".wf/pending-manifest.json").exists());
            assert!(!f.wf.join("bridge").exists());
        } else {
            assert_eq!(
                f.json("fake-hkcu"),
                json!({"kind":"ExpandString","value":format!("existing;{}",f.wf.join("plugins").join("claude-worker-panel").display())})
            );
            assert!(call(&["uninstall"]).status.success());
            assert_eq!(
                fs::read_to_string(f.at("reg.log")).unwrap().lines().count(),
                2
            );
        }
        assert_eq!(f.json("fake-hkcu"), original);
        if failure == "none" {
            let install = ["install", "--tool", "claude", "--set-plugin-env"];
            let plugin = f.wf.join("plugins/claude-worker-panel");
            for (user_value, exit) in [
                (original.clone(), 0),
                (json!({"kind":"String","value":"another"}), 0),
                (
                    json!({"kind":"ExpandString","value":format!("user;{}", plugin.display())}),
                    3,
                ),
            ] {
                assert!(call(&install).status.success());
                write(&f.at("fake-hkcu"), serde_json::to_vec(&user_value).unwrap());
                let out = call(&["uninstall"]);
                assert_eq!(out.status.code(), Some(exit), "{out:?}");
                assert_eq!(f.json("fake-hkcu"), user_value);
                assert!(!f.home.join(".wf/install-manifest.json").exists());
                assert!(call(&install).status.success());
                assert!(
                    call(&["install", "--tool", "claude", "--content", "plugin"])
                        .status
                        .success()
                );
                assert!(call(&["uninstall"]).status.success());
                assert_eq!(f.json("fake-hkcu"), user_value);
            }
        }
    }
}

#[cfg(windows)]
fn permission_fixture(path: &Path, foreign_ace: &str) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::CreateDirectoryW,
    };
    // Set the DACL at creation. Restricted runners can read these fixtures and
    // remove them via their temp parent without needing WRITE_DAC.
    let sddl: Vec<_> =
        format!("D:P(A;OICI;FA;;;CO)(A;OICI;FR;;;WD)(A;OICI;FR;;;RC){foreign_ace}\0")
            .encode_utf16()
            .collect();
    let name: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let mut sd = std::ptr::null_mut();
        assert_ne!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut()
            ),
            0
        );
        let security = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let ok = CreateDirectoryW(name.as_ptr(), &security);
        let error = std::io::Error::last_os_error();
        LocalFree(sd);
        assert_ne!(ok, 0, "{error}");
    }
}

#[cfg(windows)]
#[test]
fn panel_permissions_check_existing_and_inherited_workflow_dacl() {
    let mut f = Fixture::new();
    let parent = f.at("private");
    permission_fixture(&parent, "");
    f.wf = parent.join("workflow");
    let args = ["install", "--tool", "codex", "--no-npm"];
    let safe = f.ok(&[args.as_slice(), &["--dry-run", "--panel-autostart"]].concat());
    assert!(!String::from_utf8_lossy(&safe.stderr).contains("warning: WF_HOME"));
    f.wf = parent;
    let safe = f.ok(&[args.as_slice(), &["--dry-run", "--panel-shortcut"]].concat());
    assert!(!String::from_utf8_lossy(&safe.stderr).contains("warning: WF_HOME"));
    // Exercise the default .wf path beneath a private user profile as well.
    let profile = std::mem::replace(&mut f.home, f.wf.clone());
    let default = f
        .cmd(&[
            "install",
            "--tool",
            "codex",
            "--dry-run",
            "--panel-autostart",
        ])
        .env_remove("WF_HOME")
        .output()
        .unwrap();
    assert!(default.status.success(), "{default:?}");
    assert!(!String::from_utf8_lossy(&default.stderr).contains("warning: WF_HOME"));
    f.home = profile;
    let manifest = f.home.join(".wf/install-manifest.json");
    // This disposable temp directory is the only location given a foreign ACE.
    f.wf = f.at("shared");
    permission_fixture(&f.wf, "(A;OICI;FW;;;AU)(A;OICI;FA;;;OW)(A;OICI;FA;;;RC)");
    let t3 = ["install", "--tool", "t3code", "--no-npm"];
    let refused = f.cmd(&t3).output().unwrap();
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--no-t3-shortcut"));
    assert!(!manifest.exists());
    let skipped = f.ok(&[t3.as_slice(), &["--no-t3-shortcut", "--dry-run"]].concat());
    assert!(!String::from_utf8_lossy(&skipped.stderr).contains("an actual install would refuse"));
    for option in ["--panel-autostart", "--panel-shortcut"] {
        let run = [args.as_slice(), &[option]].concat();
        let out = f.cmd(&run).output().unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success()
                && error.contains("--force")
                && error.contains("S-1-5-11")
                && error.contains(f.wf.to_str().unwrap()),
            "{error}"
        );
        assert!(!manifest.exists());
        let preview = f.ok(&[run.as_slice(), &["--dry-run"]].concat());
        let preview = String::from_utf8_lossy(&preview.stderr);
        assert!(preview.contains("S-1-5-11"), "{preview}");
        assert!(
            preview.contains("an actual install would refuse"),
            "{preview}"
        );
        let forced = f.ok(&[run.as_slice(), &["--dry-run", "--force"]].concat());
        let forced = String::from_utf8_lossy(&forced.stderr);
        assert!(forced.contains("warning: WF_HOME"), "{forced}");
        assert!(
            !forced.contains("an actual install would refuse"),
            "{forced}"
        );
    }
    let ordinary = f.ok(&[args.as_slice(), &["--dry-run"]].concat());
    let ordinary = String::from_utf8_lossy(&ordinary.stderr);
    assert!(ordinary.contains("S-1-5-11"), "{ordinary}");
    assert!(
        !ordinary.contains("an actual install would refuse"),
        "{ordinary}"
    );
    f.ok(&[t3.as_slice(), &["--force"]].concat());
    let kept = f.cmd(&args).output().unwrap();
    assert_eq!(kept.status.code(), Some(2), "{kept:?}");
    assert!(String::from_utf8_lossy(&kept.stderr).contains("--no-t3-shortcut"));
    f.ok(&[args.as_slice(), &["--no-t3-shortcut"]].concat());
    f.temp.close().unwrap();
}

#[cfg(windows)]
fn shortcut_fixture_needs_force(f: &Fixture) -> bool {
    // Prefer a private WF_HOME. A restricted token can only write beneath the
    // inherited sandbox DACL, which the production ACL gate correctly flags.
    permission_fixture(&f.wf, "(A;OICI;FA;;;OW)");
    let probe = f.wf.join("write-probe");
    match fs::write(&probe, b"") {
        Ok(()) => {
            fs::remove_file(probe).unwrap();
            false
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            fs::remove_dir(&f.wf).unwrap();
            true
        }
        Err(e) => panic!("{e}"),
    }
}

#[cfg(windows)]
fn edit_shortcut(f: &Fixture, link: &Path, target: &Path, script: &str) {
    let ps = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut cmd = host_fixture::fixture_command(&ps, &f.home);
    let out = cmd.args(["-NoProfile", "-NonInteractive", "-Command", &format!("$ErrorActionPreference='Stop'; $s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:WF_TEST_LINK); {script}")])
        .env("WF_TEST_LINK", link).env("WF_TEST_TARGET", target)
        .env("WF_HOME", &f.wf)
        .env("PSModuleAnalysisCachePath", f.home.join("ModuleAnalysisCache"))
        .current_dir(f.temp.path()).output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[cfg(windows)]
#[test]
fn t3_shortcut_default_removal_drift_and_doctor() {
    let f = Fixture::new();
    let mut install = vec!["install", "--tool", "t3code", "--no-npm"];
    if shortcut_fixture_needs_force(&f) {
        install.push("--force");
    }
    let skip = [install.as_slice(), &["--no-t3-shortcut"]].concat();
    let link = f.at("redirected Programs/T3 Code (Workflow Kit).lnk");
    let key = "start-menu/T3 Code (Workflow Kit).lnk";
    f.ok(&skip);
    assert!(!link.exists() && f.json(MANIFEST)["entries"].get(key).is_none());
    f.ok(&install);
    let entry = &f.json(MANIFEST)["entries"][key];
    assert_eq!(entry["targets"], json!(["t3code"]));
    // WScript reports the long path even when the fixture lives under an 8.3 TEMP.
    assert_eq!(
        fs::canonicalize(entry["shortcut"]["target"].as_str().unwrap()).unwrap(),
        fs::canonicalize(f.wf.join("bin").join("wf.exe")).unwrap()
    );
    let arguments = format!(
        r#"t3 launch --claude-config-dir "{}""#,
        f.at("claude").display()
    );
    assert_eq!(entry["shortcut"]["arguments"], arguments);
    // A previous version owned a plain launch command even for a custom profile.
    edit_shortcut(
        &f,
        &link,
        &f.wf.join("bin/wf.exe"),
        "$s.Arguments='t3 launch'; $s.Save()",
    );
    let mut legacy = f.json(MANIFEST);
    legacy["entries"][key]["shortcut"]["arguments"] = json!("t3 launch");
    {
        use sha2::{Digest, Sha256};
        legacy["entries"][key]["sha256"] =
            json!(format!("{:x}", Sha256::digest(fs::read(&link).unwrap())));
    }
    write(&f.at(MANIFEST), serde_json::to_vec(&legacy).unwrap());
    f.ok(&install);
    assert_eq!(
        f.json(MANIFEST)["entries"][key]["shortcut"]["arguments"],
        arguments
    );
    let original = fs::read(&link).unwrap();
    f.ok(&skip);
    assert!(!link.exists());
    f.ok(&install);
    fs::remove_file(&link).unwrap();
    let doctor = f.cmd(&["doctor"]).output().unwrap();
    let report = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        report.contains("missing shortcut")
            && report.contains(
                "rerun install.ps1 -Tool t3 to recreate it or pass -NoT3Shortcut to release it"
            )
    );
    f.ok(&install);
    f.ok(&["uninstall", "--tool", "t3code"]);
    assert!(!link.exists());
    f.ok(&install);
    f.ok(&["uninstall", "--tool", "claude"]);
    assert!(!link.exists() && !f.wf.join("bin/wf.exe").exists());
    for args in [&skip[..], &["uninstall", "--force"][..]] {
        f.ok(&install);
        edit_shortcut(&f, &link, &f.wf.join("bin").join("wf.exe"), "$fso=New-Object -ComObject Scripting.FileSystemObject; if ($fso.GetFile($s.TargetPath).ShortPath -ne $fso.GetFile($env:WF_TEST_TARGET).ShortPath) { exit 2 }; $s.Arguments='personal'; $s.Save()");
        let edited = fs::read(&link).unwrap();
        let doctor = f.cmd(&["doctor"]).output().unwrap();
        assert!(String::from_utf8_lossy(&doctor.stdout).contains("modified shortcut"));
        for command in [&install[..], args] {
            let out = f.cmd(command).output().unwrap();
            assert_eq!(out.status.code(), Some(3), "{out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("keeping modified shortcut"));
        }
        assert_eq!(fs::read(&link).unwrap(), edited);
        fs::remove_file(&link).unwrap();
    }
    // A pre-existing unowned link must never be adopted or overwritten.
    write(&link, &original);
    let conflict = f.cmd(&install).output().unwrap();
    assert_eq!(conflict.status.code(), Some(3), "{conflict:?}");
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("keeping unmanaged shortcut"));
    assert!(f.json(MANIFEST)["entries"].get(key).is_none());
    f.ok(&skip);
    assert_eq!(fs::read(&link).unwrap(), original);

    let panel = link.with_file_name("Worker Panel.lnk");
    write(&panel, b"foreign panel");
    let conflict = f.cmd(&skip).arg("--panel-shortcut").output().unwrap();
    assert_eq!(conflict.status.code(), Some(2), "{conflict:?}");
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("is unmanaged"));
    assert_eq!(fs::read(panel).unwrap(), b"foreign panel");
}

#[cfg(windows)]
#[test]
fn t3_shortcut_shares_programs_and_survives_panel_removal() {
    let f = Fixture::new();
    let mut install = vec!["install", "--tool", "t3code"];
    if shortcut_fixture_needs_force(&f) {
        install.push("--force");
    }
    let ok = |args: &[&str]| {
        let out = f
            .cmd(args)
            .env_remove("CLAUDE_CONFIG_DIR")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        out
    };
    ok(&[install.as_slice(), &["--panel-shortcut"]].concat());
    let programs = f.at("redirected Programs");
    let t3 = programs.join("T3 Code (Workflow Kit).lnk");
    let panel = programs.join("Worker Panel.lnk");
    let bytes = fs::read(&t3).unwrap();
    assert!(panel.is_file());
    let key = "start-menu/T3 Code (Workflow Kit).lnk";
    let manifest = f.json(MANIFEST);
    assert_eq!(manifest["roots"]["programs"], json!(programs));
    assert_eq!(
        manifest["entries"][key]["shortcut"]["arguments"],
        "t3 launch"
    );
    ok(&[install.as_slice(), &["--no-panel-shortcut"]].concat());
    assert!(!panel.exists());
    assert_eq!(fs::read(t3).unwrap(), bytes);
    let entries = &f.json(MANIFEST)["entries"];
    assert!(entries.get("start-menu/Worker Panel.lnk").is_none());
    assert_eq!(entries[key], manifest["entries"][key]);
    let doctor = ok(&["doctor"]);
    assert!(!String::from_utf8_lossy(&doctor.stdout).contains("missing shortcut"));
}

#[cfg(windows)]
#[test]
fn t3_shortcut_staging_failure_finishes_install() {
    let f = Fixture::new();
    let mut install = vec!["install", "--tool", "t3code", "--no-npm"];
    if shortcut_fixture_needs_force(&f) {
        install.push("--force");
    }
    let profile = f.at("Claude profile");
    let run = |extra: &[&str]| {
        f.cmd(&install)
            .args(extra)
            .env("CLAUDE_CONFIG_DIR", &profile)
            .output()
            .unwrap()
    };
    let failure = f.home.join("fail-shortcut");
    write(&failure, b"");
    let out = run(&[]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let warning = String::from_utf8_lossy(&out.stderr);
    for message in [
        "could not create the T3 Code (Workflow Kit) shortcut",
        "fixture shortcut creation failed",
        "wf t3 launch",
        "--no-t3-shortcut",
    ] {
        assert!(warning.contains(message), "{warning}");
    }
    assert!(profile.join("CLAUDE.md").is_file());
    assert!(!f
        .at("redirected Programs/T3 Code (Workflow Kit).lnk")
        .exists());
    assert!(f.json(MANIFEST)["entries"]
        .get("start-menu/T3 Code (Workflow Kit).lnk")
        .is_none());
    let out = run(&["--panel-shortcut"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("fixture shortcut creation failed"));
    fs::remove_file(failure).unwrap();

    let out = run(&[]);
    assert!(out.status.success(), "{out:?}");
    let key = "start-menu/T3 Code (Workflow Kit).lnk";
    assert_eq!(
        f.json(MANIFEST)["entries"][key]["shortcut"]["arguments"],
        format!(r#"t3 launch --claude-config-dir "{}""#, profile.display())
    );
    let link = f.at("redirected Programs/T3 Code (Workflow Kit).lnk");
    fs::remove_file(&link).unwrap();
    write(&f.home.join("wrong-shortcut-arguments"), b"");
    let out = run(&[]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("unexpected staged shortcut properties"));
    assert!(!link.exists() && f.json(MANIFEST)["entries"].get(key).is_none());
}

#[cfg(windows)]
#[test]
fn panel_options_preserve_prior_values_and_user_edits() {
    let install = [
        "install",
        "--tool",
        "both",
        "--panel-autostart",
        "--panel-shortcut",
    ];
    for (previous, edit) in [
        (Value::Null, false),
        (json!({"kind":"ExpandString","value":"previous"}), false),
        (Value::Null, true),
    ] {
        let mut f = Fixture::new();
        // WScript.Shell writes links through the ANSI code page, so the path keeps
        // to ASCII apart from the quote (see installer/README.md).
        f.wf = f.at("Panel O'Brien");
        let needs_force = shortcut_fixture_needs_force(&f);
        // Only shortcut serialization reaches PowerShell. Every registry access
        // must select the Run key and uses this fixture file instead of HKCU.
        shim(
            &f.bin,
            "powershell",
            r#"if defined WF_REG_NAME goto registry
if defined WF_PANEL_LINK goto shortcut
exit /b 6
:registry
if not "%WF_REG_NAME%"=="wf-worker-panel" exit /b 4
if not "%WF_REG_KEY%"=="Software\Microsoft\Windows\CurrentVersion\Run" exit /b 5
if defined WF_PLUGIN_AFTER goto write
type "%WF_RUN_FIXTURE%"
exit /b 0
:write
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "[IO.File]::WriteAllText($env:WF_RUN_FIXTURE,$env:WF_PLUGIN_AFTER)"
exit /b %errorlevel%
:shortcut
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "Invoke-Expression $env:WF_REGISTRY_SCRIPT"
exit /b %errorlevel%"#,
            "",
        );
        let registry = f.at("run-value");
        write(&registry, previous.to_string());
        let run = |args: &[&str]| {
            let mut cmd = f.cmd(args);
            if needs_force && args[0] == "install" {
                cmd.arg("--force");
            }
            cmd.env("WF_RUN_FIXTURE", &registry)
                .env(
                    "PSModuleAnalysisCachePath",
                    f.home.join("ModuleAnalysisCache"),
                )
                .output()
                .unwrap()
        };
        let ok = |args: &[&str]| {
            let out = run(args);
            assert!(out.status.success(), "{out:?}");
            out
        };
        let link = f.at("redirected Programs/Worker Panel.lnk");
        let mut args = install.to_vec();
        args.push("--dry-run");
        let dry = ok(&args);
        let plan = String::from_utf8_lossy(&dry.stdout);
        assert!(plan.contains("HKCU Run wf-worker-panel") && plan.contains("Worker Panel.lnk"));
        assert!(!link.exists() && !f.home.join(".wf").exists());
        assert_eq!(f.json("run-value"), previous);

        ok(&install);
        let target = f.wf.join("bin").join("worker-panel-web.exe");
        let expected = json!({"kind":"String","value":format!("\"{}\" serve", target.display())});
        assert_eq!(f.json("run-value"), expected);
        let original_link = fs::read(&link).unwrap();
        let edit_link = |script: &str| edit_shortcut(&f, &link, &target, script);
        edit_link(
            "if ($s.TargetPath -ne $env:WF_TEST_TARGET -or $s.Arguments -cne 'open') {exit 2}",
        );
        ok(BOTH);
        ok(&["uninstall", "--dry-run"]);
        ok(&["uninstall", "--tool", "claude"]);
        assert_eq!(f.json("run-value"), expected);
        assert_eq!(fs::read(&link).unwrap(), original_link);
        if edit {
            let changed = json!({"kind":"String","value":"user command"});
            write(&registry, changed.to_string());
            edit_link("$s.Arguments='serve'; $s.Save()");
            let bytes = fs::read(&link).unwrap();
            let enable = run(&["install", "--tool", "codex", "--panel-shortcut"]);
            assert_eq!(enable.status.code(), Some(3), "{enable:?}");
            assert_eq!(fs::read(&link).unwrap(), bytes);
            let disable = run(&["install", "--tool", "codex", "--no-panel-shortcut"]);
            assert_eq!(disable.status.code(), Some(3), "{disable:?}");
            assert_eq!(fs::read(&link).unwrap(), bytes);
            // Recreate an owned link and independently edit its target.
            fs::remove_file(&link).unwrap();
            for customization in [
                "$s.IconLocation=$env:WF_TEST_TARGET+',2'; $s.Save()",
                "$s.Hotkey='CTRL+ALT+P'; $s.Save()",
                "$s.Description='Personal shortcut'; $s.Save()",
            ] {
                ok(&["install", "--tool", "codex", "--panel-shortcut"]);
                edit_link(customization);
                let bytes = fs::read(&link).unwrap();
                let out = run(&["install", "--tool", "codex", "--no-panel-shortcut"]);
                assert_eq!(out.status.code(), Some(3), "{customization}: {out:?}");
                assert_eq!(fs::read(&link).unwrap(), bytes);
                fs::remove_file(&link).unwrap();
            }
            ok(&["install", "--tool", "codex", "--panel-shortcut"]);
            edit_link("$s.TargetPath=$env:SystemRoot+'\\explorer.exe'; $s.Save()");
            let bytes = fs::read(&link).unwrap();
            let out = run(&["uninstall", "--force"]);
            assert_eq!(out.status.code(), Some(3), "{out:?}");
            let messages = String::from_utf8_lossy(&out.stderr);
            assert!(
                messages.contains("wf-worker-panel changed")
                    && messages.contains("Worker Panel.lnk")
            );
            assert_eq!(f.json("run-value"), changed);
            assert_eq!(fs::read(&link).unwrap(), bytes);
        } else {
            if previous.is_null() {
                ok(&["install", "--tool", "codex", "--no-panel-autostart"]);
                assert_eq!(f.json("run-value"), previous);
                assert!(link.is_file());
                ok(&["install", "--tool", "codex", "--no-panel-shortcut"]);
                assert!(!link.exists());
                ok(&["install", "--tool", "codex", "--panel-shortcut"]);
                write(&link, b"user shortcut");
                let malformed = run(&["install", "--tool", "codex", "--no-panel-shortcut"]);
                assert_eq!(malformed.status.code(), Some(3), "{malformed:?}");
                assert_eq!(fs::read(&link).unwrap(), b"user shortcut");
                fs::remove_file(&link).unwrap();
                ok(&["install", "--tool", "codex", "--panel-shortcut"]);
                fs::remove_file(&link).unwrap();
                let doctor = ok(&["doctor"]);
                let warning = String::from_utf8_lossy(&doctor.stdout);
                assert!(
                    warning.contains("missing shortcut")
                        && warning.contains("--panel-shortcut")
                        && warning.contains("--no-panel-shortcut")
                );
                ok(&["install", "--tool", "codex", "--panel-shortcut"]);
            }
            ok(&["uninstall", "--purge", "--yes"]);
            assert!(!link.exists());
            assert!(!f.wf.join("state").exists());
            assert_eq!(f.json("run-value"), previous);
        }
    }
}

#[test]
fn force_refuses_unparseable_toml_and_prints_the_exact_block() {
    let f = Fixture::new();
    let original = b"[invalid\n";
    write(&f.at("codex/config.toml"), original);
    let out = f
        .cmd(&["install", "--tool", "codex", "--force"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(fs::read(f.at("codex/config.toml")).unwrap(), original);
    assert!(!f.home.join(".wf/install-manifest.json").exists());
    fs::remove_file(f.at("codex/config.toml")).unwrap();
    f.ok(&["install", "--tool", "codex"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains(&f.config()));
}

#[test]
fn resumed_uninstall_releases_absent_and_edited_host_receipts() {
    use sha2::{Digest, Sha256};
    for edited in [false, true] {
        let f = Fixture::new();
        let reg = f.at("fake-hkcu");
        write(&reg, "null");
        shim(
            &f.bin,
            "powershell",
            r#"if defined WF_PLUGIN_AFTER goto write
type "%WF_FAKE_REG%"
exit /b 0
:write
>"%WF_FAKE_REG%" echo %WF_PLUGIN_AFTER%
exit /b 0"#,
            r#"if test -z "$WF_PLUGIN_AFTER"; then /bin/cat "$WF_FAKE_REG"; else echo "$WF_PLUGIN_AFTER" > "$WF_FAKE_REG"; fi"#,
        );
        let install = ["install", "--tool", "claude", "--set-plugin-env"];
        let run = || f.cmd(&install).env("WF_FAKE_REG", &reg).output().unwrap();
        assert!(run().status.success());
        // Leave just the two external receipts in an otherwise uninstalled manifest.
        let out = f.cmd(&["uninstall"]).env("PATH", &f.home).output().unwrap();
        assert_eq!(out.status.code(), Some(3));
        let key = ".wf/install-manifest.json";
        let bytes = fs::read(f.home.join(key)).unwrap();
        let m: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(m["entries"].as_object().unwrap().is_empty());
        let backup = ".wf/backups/interrupted";
        write(&f.home.join(backup).join(key), &bytes);
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let journal = f.home.join(".wf/pending-manifest.json");
        write(&journal, serde_json::to_vec(&json!({
            "state":"pending", "old":m, "new":m, "backup_dir":backup,
            "changes":[{"path":key, "before":hash, "after":hash}],
            "commands":[{"operation":"remove_claude","program":"ignored","expected":m["external"]["claude_registration"]},
                        {"operation":"plugin","change":m["external"]["plugin"],"restore":true}],
            "uninstall":true, "active":0, "applied":[]
        })).unwrap());
        let registration = f.at("registration");
        if edited {
            write(&registration, "Command: edited");
            let plugin = f.wf.join("plugins").join("claude-worker-panel");
            write(
                &reg,
                serde_json::to_vec(
                    &json!({"kind":"String","value":format!("other;{}",plugin.display())}),
                )
                .unwrap(),
            );
        } else {
            fs::remove_file(&registration).unwrap();
            write(&reg, "null");
        }
        let current = fs::read(&reg).unwrap();
        let out = f
            .cmd(&["recover"])
            .env("WF_FAKE_REG", &reg)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(!journal.exists() && !f.home.join(key).exists());
        assert_eq!(registration.exists(), edited);
        assert_eq!(fs::read(&reg).unwrap(), current);
        assert!(run().status.success());
        assert!(registration.exists());
    }
}

#[test]
fn manually_removed_hooks_block_and_registration_converge_and_reinstall() {
    let f = Fixture::new();
    f.ok(BOTH);
    for direct_reinstall in [true, false] {
        fs::remove_file(f.at("claude/settings.json")).unwrap();
        let mut hooks = f.json("codex/hooks.json");
        hooks["hooks"]["Stop"] = json!([]);
        hooks["personal"] = true.into();
        write(
            &f.at("codex/hooks.json"),
            serde_json::to_vec(&hooks).unwrap(),
        );
        write(&f.at("codex/config.toml"), "# my config\n");
        fs::remove_file(f.at("registration")).unwrap();
        if !direct_reinstall {
            let out = f.ok(&["uninstall"]);
            assert!(String::from_utf8_lossy(&out.stderr).contains("already absent"));
            assert_eq!(f.config(), "# my config\n");
            assert_eq!(f.json("codex/hooks.json"), json!({"personal":true}));
            assert!(!f.home.join(".wf/install-manifest.json").exists());
        }
        f.ok(BOTH);
        assert!(f.at("registration").exists() && f.at("claude/settings.json").exists());
        assert_eq!(
            f.json("codex/hooks.json")["hooks"]["Stop"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(f.config().matches("# wf:begin pipeline_workers").count(), 1);
    }
    fs::remove_file(f.at("codex/config.toml")).unwrap();
    f.ok(&["uninstall"]);
    assert_eq!(f.json("codex/hooks.json"), json!({"personal":true}));
    assert!(!f.home.join(".wf/install-manifest.json").exists());
}

#[test]
fn abandon_previews_remnants_and_keeps_confirmed_backup_through_prune_and_purge() {
    let f = Fixture::new();
    f.ok(BOTH);
    let m = f.json("profile/.wf/install-manifest.json");
    let key = ".codex/config.toml";
    let reg = f.at("registration");
    write(&reg, "Command: user-edited");
    let journal = f.home.join(".wf/pending-manifest.json");
    let displaced = f.wf.join("bridge").join("node_modules.unverified-41");
    write(&displaced.join("personal"), b"original");
    let unmarked = displaced.with_file_name("node_modules.unverified-42");
    write(&unmarked.join("personal"), b"legacy");
    write(
        &displaced.join(".wf-displaced-owner"),
        b"pending displacement 41\n",
    );
    let backup = f.home.join(".wf/backups/1-0");
    write(&backup.join("user-original"), b"original");
    let record = json!({
        "state":"pending", "old":null, "new":m, "backup_dir":".wf/backups/1-0",
        "changes":[{"path":key, "before":null, "after":m["entries"][key]["sha256"]}],
        "commands":[{"operation":"add_claude","program":"ignored","args":["node","server"]},
                    {"operation":"plugin","change":{"before":null,"after":{"kind":"String","value":"fixture"}},"restore":false},
                    {"operation":"npm","program":"ignored","owners":["claude"],"displaced":41}],
        "rolling_back":true, "active":0
    });
    write(&journal, serde_json::to_vec(&record).unwrap());
    let out = f.cmd(&["recover"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("Claude MCP changed"));
    let config = f.config();
    let manifest = fs::read(f.home.join(".wf/install-manifest.json")).unwrap();
    let pending = fs::read(&journal).unwrap();
    let log = fs::read(f.at("claude.log")).unwrap();
    let out = f.ok(&["recover", "--abandon"]);
    let report = String::from_utf8(out.stdout).unwrap();
    for item in [
        f.at("codex").join("config.toml").display().to_string(),
        "claude mcp remove pipeline_workers".into(),
        "HKCU\\Environment\\CLAUDE_CODE_PLUGIN_DIRS".into(),
        "--yes".into(),
        displaced.display().to_string(),
        unmarked.display().to_string(),
    ] {
        assert!(report.contains(&item), "{item}: {report}");
    }
    assert_eq!(fs::read(&journal).unwrap(), pending);
    assert!(!backup.join(".wf-force-backup").exists());
    let out = f.ok(&["recover", "--abandon", "--yes"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("Keeping abandoned backup set"));
    assert!(backup.join(".wf-force-backup").is_file());
    assert!(!journal.exists());
    assert_eq!(
        fs::read(f.home.join(".wf/install-manifest.json")).unwrap(),
        manifest
    );
    assert_eq!(f.config(), config);
    assert_eq!(fs::read(reg).unwrap(), b"Command: user-edited");
    assert_eq!(fs::read(f.at("claude.log")).unwrap(), log);
    f.ok(BOTH);
    assert_eq!(fs::read(displaced.join("personal")).unwrap(), b"original");
    assert_eq!(fs::read(unmarked.join("personal")).unwrap(), b"legacy");
    f.ok(&["backups", "prune", "--keep", "0"]);
    assert_eq!(fs::read(backup.join("user-original")).unwrap(), b"original");
    f.ok(&["uninstall", "--purge", "--yes"]);
    assert_eq!(fs::read(backup.join("user-original")).unwrap(), b"original");
}

const T3_AG_INSTALL: &[&str] = &["install", "--tool", "t3-antigravity", "--no-npm"];
const T3_AG_REMOVE: &[&str] = &["uninstall", "--tool", "t3-antigravity"];

fn t3_ag_source() -> Vec<String> {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    vec!["--source".into(), project.to_str().unwrap().into()]
}

impl Fixture {
    fn t3_ag(&self, args: &[&str]) -> Output {
        let source = t3_ag_source();
        let source: Vec<&str> = source.iter().map(String::as_str).collect();
        self.cmd(&[args, &source].concat()).output().unwrap()
    }
    fn t3_ag_ok(&self, args: &[&str]) -> Output {
        let out = self.t3_ag(args);
        assert!(out.status.success(), "{args:?} {out:?}");
        out
    }
    /// Write T3 settings with one Antigravity instance and return its profile directory,
    /// which T3 has not created yet.
    fn t3_settings(&self, id: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        write(
            &self.at(T3_SETTINGS),
            serde_json::to_vec_pretty(&json!({
                "idleCompaction": "onReturn",
                "providerInstances": {
                    "codex": {"driver": "codex"},
                    "disabled": {"driver": "antigravity", "enabled": false},
                    id: {"driver": "antigravity", "enabled": true}
                }
            }))
            .unwrap(),
        );
        self.at("t3 data")
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join(format!("{:x}", Sha256::digest(id.as_bytes())))
    }
    /// Like `t3_settings`, with the profile directory T3 creates on the first thread.
    fn t3_instance(&self, id: &str) -> PathBuf {
        let profile = self.t3_settings(id);
        fs::create_dir_all(&profile).unwrap();
        profile
    }
}

fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    if dir.is_dir() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.extend(snapshot(&path));
            } else {
                out.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn t3_antigravity_round_trip_restores_profile_and_gemini_bytes() {
    let f = Fixture::antigravity();
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../marketplace/antigravity/agent-workflow-kit");
    let profile = f.t3_instance("antigravity");
    assert!(profile.ends_with("ac0a3dfd6dddb20962cecff6ee5fe65e19d3923be20e52c5ab52ff877f7e4c32"));
    let config = profile.join("config");
    // Antigravity creates an empty mcp_config.json and its own config.json.
    write(&config.join("mcp_config.json"), b"");
    write(&config.join("config.json"), br#"{"theme":"dark"}"#);
    let gemini = f.home.join(".gemini");
    write(
        &gemini.join("config/skills/mine/SKILL.md"),
        "personal skill",
    );
    write(&gemini.join("GEMINI.md"), "personal gemini");
    let settings = fs::read(f.at(T3_SETTINGS)).unwrap();
    let before_profile = snapshot(&profile);
    let before_gemini = snapshot(&gemini);

    f.t3_ag_ok(T3_AG_INSTALL);
    assert_eq!(
        fs::read(gemini.join("AGENTS.md")).unwrap(),
        fs::read(project.join("rules/AGENTS.md")).unwrap()
    );
    assert!(fs::metadata(gemini.join("AGENTS.md")).unwrap().len() <= 24_000);
    let skills = gemini.join("config/skills");
    // Every source skill is installed next to the personal one.
    let mut expected = names(&project.join("skills"));
    assert!(!expected.is_empty());
    expected.push("mine".into());
    expected.sort();
    assert_eq!(names(&skills), expected);
    for skill in fs::read_dir(project.join("skills")).unwrap() {
        let skill = skill.unwrap();
        assert_eq!(
            snapshot(&skills.join(skill.file_name()))
                .into_iter()
                .map(|(_, b)| b)
                .collect::<Vec<_>>(),
            snapshot(&skill.path())
                .into_iter()
                .map(|(_, b)| b)
                .collect::<Vec<_>>()
        );
    }
    assert!(!gemini.join("config/plugins").exists() && !gemini.join("config/agents").exists());
    assert!(!gemini.join("config/hooks.json").exists());
    let hooks: Value =
        serde_json::from_slice(&fs::read(config.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(
        hooks["agent-workflow-kit"]["Stop"][0]["command"],
        format!(
            "{}/bin/wf-harness.exe hook stop --host antigravity",
            f.wf.to_str()
                .unwrap()
                .replace(std::path::MAIN_SEPARATOR, "/")
        )
    );
    let servers: Value =
        serde_json::from_slice(&fs::read(config.join("mcp_config.json")).unwrap()).unwrap();
    assert_eq!(
        Path::new(
            servers["mcpServers"]["pipeline_workers"]["args"][0]
                .as_str()
                .unwrap()
        ),
        f.wf.join("bridge/src/server.mjs")
    );
    assert_eq!(fs::read(f.at(T3_SETTINGS)).unwrap(), settings);
    let manifest = f.json("profile/.wf/install-manifest.json");
    assert_eq!(
        Path::new(manifest["roots"]["t3_antigravity"].as_str().unwrap()),
        profile
    );
    assert_eq!(manifest["content"]["t3-antigravity"], "files");
    for key in [
        ".t3-antigravity/config/hooks.json",
        ".t3-antigravity/config/mcp_config.json",
    ] {
        assert_eq!(
            manifest["entries"][key]["targets"],
            json!(["t3-antigravity"]),
            "{key}"
        );
    }
    assert_eq!(
        manifest["entries"][".gemini/AGENTS.md"]["kind"],
        "t3_antigravity_rules"
    );
    let doctor = f.cmd(&["doctor"]).output().unwrap();
    let report = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        report.contains(".t3-antigravity/config/hooks.json: ok"),
        "{report}"
    );
    assert!(
        report.contains(".t3-antigravity/config/mcp_config.json: ok"),
        "{report}"
    );

    // Reinstall is a no-op.
    let first = fs::read(f.at("profile/.wf/install-manifest.json")).unwrap();
    f.t3_ag_ok(T3_AG_INSTALL);
    assert_eq!(
        fs::read(f.at("profile/.wf/install-manifest.json")).unwrap(),
        first
    );

    // Uninstall uses the recorded profile even after T3 settings change.
    write(&f.at(T3_SETTINGS), r#"{"providerInstances":{}}"#);
    f.ok(T3_AG_REMOVE);
    assert_eq!(snapshot(&profile), before_profile);
    assert_eq!(snapshot(&gemini), before_gemini);
    assert!(!f.at("profile/.wf/install-manifest.json").exists());
}

#[test]
fn doctor_repair_advice_names_t3_antigravity_alone() {
    let f = Fixture::antigravity();
    f.t3_instance("antigravity");
    // --no-npm leaves bridge dependencies unverified, so doctor suggests a repair.
    f.t3_ag_ok(T3_AG_INSTALL);
    let doctor = f.cmd(&["doctor"]).output().unwrap();
    let report = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        report.contains("bridge node_modules: missing or changed"),
        "{report}"
    );
    assert!(
        report.contains("Run wf install --tool t3-antigravity without --no-npm"),
        "{report}"
    );
    assert!(!report.contains("--tool both"), "{report}");
    f.ok(T3_AG_REMOVE);
}

#[test]
fn t3_antigravity_force_backs_up_and_restores_existing_rules() {
    let f = Fixture::antigravity();
    f.t3_instance("antigravity");
    let rules = f.home.join(".gemini/AGENTS.md");
    let original = b"\xef\xbb\xbf# my rules\r\n";
    write(&rules, original);
    let out = f.t3_ag(T3_AG_INSTALL);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unmanaged file conflict: .gemini/AGENTS.md")
    );
    assert_eq!(fs::read(&rules).unwrap(), original);
    assert!(!f.home.join(".wf").exists() && !f.wf.exists());
    assert!(!f.home.join(".gemini/config").exists());

    // An unowned skill directory is refused with one message that names --force.
    fs::remove_file(&rules).unwrap();
    let skill = f.home.join(".gemini/config/skills/worker-panel/notes.md");
    write(&skill, "mine");
    let out = f.t3_ag(T3_AG_INSTALL);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stderr.matches("unmanaged skill conflict").count(),
        1,
        "{stderr}"
    );
    assert!(
        stderr
            .contains("unmanaged skill conflict: .gemini/config/skills/worker-panel; use --force"),
        "{stderr}"
    );
    write(&rules, original);
    let out = f.t3_ag(&[T3_AG_INSTALL, &["--force"]].concat());
    assert!(out.status.success(), "{out:?}");
    assert_ne!(fs::read(&rules).unwrap(), original);
    let manifest = f.json("profile/.wf/install-manifest.json");
    let backup = manifest["entries"][".gemini/AGENTS.md"]["replaced"][0]["path"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(fs::read(f.home.join(&backup)).unwrap(), original);
    f.ok(T3_AG_REMOVE);
    assert_eq!(fs::read(&rules).unwrap(), original);
    assert_eq!(fs::read(&skill).unwrap(), b"mine");
    assert!(!f
        .home
        .join(".gemini/config/skills/worker-panel/SKILL.md")
        .exists());
}

#[test]
fn t3_antigravity_requires_an_existing_profile_and_creates_only_its_config() {
    let f = Fixture::antigravity();
    for settings in [
        None,
        Some(r#"{"providerInstances":{"x":{"driver":"codex"}}}"#),
        Some(r#"{"providerInstances":{"x":{"driver":"antigravity","enabled":false}}}"#),
    ] {
        if let Some(data) = settings {
            write(&f.at(T3_SETTINGS), data);
        }
        let out = f.t3_ag(T3_AG_INSTALL);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("open an Antigravity thread in T3 Code once"),
            "{out:?}"
        );
        assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
        assert!(!f.wf.exists() && !f.at("t3 data/userdata/providers").exists());
        let out = f.cmd(&["t3", "locate-antigravity"]).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
    }
    // A non-default instance id: the directory is the SHA-256 of that id. The disabled
    // instance in the same settings is ignored.
    let profile = f.t3_settings("agy work");
    let out = f.ok(&["t3", "locate-antigravity"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(r#"instance: "agy work""#), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "profile: {} (missing; open an Antigravity thread in T3 Code once)",
            profile.display()
        )),
        "{stdout}"
    );
    // A missing profile is refused, also in a dry run, and nothing is created.
    let dry = [T3_AG_INSTALL, &["--dry-run"]].concat();
    for args in [T3_AG_INSTALL, dry.as_slice()] {
        let out = f.t3_ag(args);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("does not exist; open an Antigravity thread in T3 Code once"),
            "{stderr}"
        );
        assert!(!f.at("t3 data/userdata/providers").exists());
        assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
        assert!(!f.wf.exists());
    }
    fs::create_dir_all(&profile).unwrap();
    let out = f.t3_ag_ok(&[T3_AG_INSTALL, &["--dry-run"]].concat());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("creating"), "{stdout}");
    assert_eq!(fs::read_dir(&profile).unwrap().count(), 0);
    f.t3_ag_ok(T3_AG_INSTALL);
    assert_eq!(names(&profile), ["config"]);
    assert_eq!(
        names(&profile.join("config")),
        ["hooks.json", "mcp_config.json"]
    );
    f.ok(T3_AG_REMOVE);
    // The profile belongs to T3: only wf's config directory is removed.
    assert!(profile.is_dir() && fs::read_dir(&profile).unwrap().count() == 0);
    assert!(!f.home.join(".gemini").exists());
}

#[test]
fn t3_antigravity_refuses_a_tampered_profile_root() {
    let f = Fixture::antigravity();
    let profile = f.t3_instance("antigravity");
    f.t3_ag_ok(T3_AG_INSTALL);
    let hooks = profile.join("config/hooks.json");
    let path = f.at("profile/.wf/install-manifest.json");
    let original = fs::read(&path).unwrap();
    let hex = profile.file_name().unwrap().to_str().unwrap().to_owned();
    let providers = profile.parent().unwrap().to_owned();
    let mut tampered = vec![
        providers.clone(),
        providers.join(hex.to_uppercase()),
        providers.join(&hex).join("config"),
        f.home
            .join(".gemini/userdata/providers/antigravity")
            .join(&hex),
        f.wf.join("userdata/providers/antigravity").join(&hex),
    ];
    if cfg!(windows) {
        // Overlap checks ignore case on Windows.
        tampered.push(
            f.home
                .join(".GEMINI/userdata/providers/antigravity")
                .join(&hex),
        );
        tampered.push(
            f.home
                .join(".gemini/USERDATA/Providers/antigravity")
                .join(&hex),
        );
    }
    for root in tampered {
        let mut manifest: Value = serde_json::from_slice(&original).unwrap();
        manifest["roots"]["t3_antigravity"] = json!(root);
        fs::write(&path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
        let out = f.cmd(T3_AG_REMOVE).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{root:?} {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("invalid or overlapping T3 Antigravity profile"),
            "{root:?} {out:?}"
        );
        assert!(hooks.is_file());
    }
    fs::write(&path, &original).unwrap();
    f.ok(T3_AG_REMOVE);
    assert!(!hooks.exists());
}

#[test]
fn all_excludes_t3_antigravity_and_overlap_needs_allow_overlap() {
    let f = Fixture::antigravity();
    let profile = f.t3_instance("antigravity");
    let hooks = profile.join("config/hooks.json");
    let rules = f.home.join(".gemini/AGENTS.md");
    f.t3_ag_ok(T3_AG_INSTALL);
    f.t3_ag_ok(&["install", "--tool", "all", "--no-npm"]);
    assert!(f.at("claude/CLAUDE.md").is_file() && f.at("codex/AGENTS.md").is_file());
    f.ok(&["uninstall", "--tool", "all"]);
    assert!(!f.at("claude/CLAUDE.md").exists());
    assert!(!rules.exists() && !hooks.exists());
    assert!(!f.wf.join("bridge/src/server.mjs").exists());
    assert!(!f.at(MANIFEST).exists());

    // Each Antigravity target refuses the other without --allow-overlap.
    f.t3_ag_ok(T3_AG_INSTALL);
    let before = fs::read(f.at("profile/.wf/install-manifest.json")).unwrap();
    let out = f.t3_ag(&["install", "--tool", "antigravity", "--no-npm"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    for expected in [
        "--tool t3-antigravity is also installed",
        "load the kit twice",
        "--allow-overlap",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(!f.home.join(AG_PLUGIN).exists());
    assert_eq!(
        fs::read(f.at("profile/.wf/install-manifest.json")).unwrap(),
        before
    );
    let out = f.t3_ag_ok(&[
        "install",
        "--tool",
        "antigravity",
        "--no-npm",
        "--allow-overlap",
    ]);
    assert!(String::from_utf8_lossy(&out.stderr)
        .contains("warning: --tool t3-antigravity is also installed"));
    assert!(f.home.join(AG_PLUGIN).is_dir());
    let out = f.t3_ag(T3_AG_INSTALL);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("--tool antigravity is also installed"));
    let out = f.t3_ag_ok(&[T3_AG_INSTALL, &["--allow-overlap"]].concat());
    assert!(String::from_utf8_lossy(&out.stderr)
        .contains("warning: --tool antigravity is also installed"));
    f.ok(AG_REMOVE);
    assert!(rules.is_file() && hooks.is_file() && !f.home.join(AG_PLUGIN).exists());
    // Without the other target, no flag is needed.
    f.t3_ag_ok(T3_AG_INSTALL);
    f.ok(T3_AG_REMOVE);
    assert!(!rules.exists() && !hooks.exists() && !f.wf.join("bridge").exists());
    assert!(!f.at("profile/.wf/install-manifest.json").exists());
}

#[test]
fn t3_launch_refuses_a_live_server_and_validates_the_claude_dir() {
    let f = Fixture::antigravity();
    // Never a real program: if a refusal failed, starting it would fail too.
    let exe = f.at("not-t3.txt");
    write(&exe, "not a program");
    let runtime = f.at("t3 data").join("userdata").join("server-runtime.json");
    let pid = std::process::id();
    write(&runtime, format!(r#"{{"version":1,"pid":{pid}}}"#));
    let launch = |dir: &Path| {
        f.cmd(&[
            "t3",
            "launch",
            "--exe",
            exe.to_str().unwrap(),
            "--claude-config-dir",
            dir.to_str().unwrap(),
        ])
        .output()
        .unwrap()
    };
    // Accepted directories reach the running check, which refuses.
    for dir in [f.home.join(".claude-t3"), f.home.join(".claude")] {
        let out = launch(&dir);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("T3 Code is already running (server pid {pid}")),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!(
                "If T3 Code is not running, the stale {} can be deleted",
                runtime.display()
            )),
            "{stderr}"
        );
        assert!(!dir.exists());
    }
    for (dir, expected) in [
        (PathBuf::from("relative-dir"), "absolute"),
        (f.home.join("a").join("..").join("b"), "'..'"),
        (f.home.clone(), "overlaps"),
        (f.home.join(".codex"), "overlaps"),
        (f.home.join(".ssh"), "overlaps"),
        (f.at("t3 data").join("claude"), "overlaps"),
        (f.wf.join("claude"), "overlaps"),
    ] {
        let out = launch(&dir);
        assert_eq!(out.status.code(), Some(2), "{dir:?} {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(expected), "{dir:?}: {stderr}");
        assert!(!stderr.contains("already running"), "{dir:?}: {stderr}");
    }
    assert_eq!(fs::read_dir(&f.home).unwrap().count(), 0);
}
