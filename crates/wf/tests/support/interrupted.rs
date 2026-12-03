use super::{run, Cli, Parser};
use serde_json::Value;
use std::{env, fs, path::Path};
#[path = "host_fixture.rs"]
mod host_fixture;

// Launch the test build in a separate process so the fault can terminate a real
// install between writes. The production binary contains no environment hook.
#[test]
fn install_loses_process_after_first_write() {
    if env::var_os("WF_TEST_INTERRUPT_INSTALL").is_some() {
        run(Cli::parse_from([
            "wf", "--home", "home", "install", "--target", "both",
        ]))
        .unwrap();
        panic!("transaction did not interrupt");
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let core = root.join("core");
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core");
    for dir in ["presets", "rules", "modes"] {
        fs::create_dir_all(core.join(dir)).unwrap();
    }
    for key in ["roles.toml", "presets/models.toml", "presets/standard.toml"] {
        fs::copy(sources.join(key), core.join(key)).unwrap();
    }
    let home = root.join("home");
    host_fixture::runtime(root);
    let output = host_fixture::fixture_command(
        &host_fixture::linked_exe(root, &env::current_exe().unwrap()),
        &home,
    )
    .args([
        "--exact",
        "interrupted::install_loses_process_after_first_write",
    ])
    .current_dir(root)
    .env("HOME", &home)
    .env("USERPROFILE", &home)
    .env("WF_HOME", home.join(".wf"))
    .env("CODEX_HOME", home.join(".codex"))
    .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
    .env("PATH", root.join("path"))
    .env("WF_TEST_INTERRUPT_INSTALL", "1")
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(86), "{output:?}");
    let journal: Value =
        serde_json::from_slice(&fs::read(home.join(".wf/pending-manifest.json")).unwrap()).unwrap();
    let changes = journal["changes"].as_array().unwrap();
    assert!(changes.len() > 1);
    let path = |change: &Value| home.join(change["path"].as_str().unwrap());
    let bytes = fs::read(path(&changes[0])).unwrap();
    assert_eq!(
        super::files::hash(&bytes),
        changes[0]["after"].as_str().unwrap()
    );
    assert!(changes[1..].iter().all(|c| !path(c).exists()));
    assert!(journal["old"].is_null() && journal["new"]["entries"].is_object());
    assert_eq!(super::install::doctor(&home).unwrap(), 3);
    assert!(
        super::install::uninstall(&home, super::Target::Both, Default::default())
            .unwrap_err()
            .to_string()
            .contains("pending")
    );
    run(Cli::parse_from([
        "wf",
        "--home",
        home.to_str().unwrap(),
        "recover",
    ]))
    .unwrap();
    assert!(changes.iter().all(|c| !path(c).exists()));
    assert!(!home.join(".wf/pending-manifest.json").exists());
    super::install::recover(&home).unwrap();
}
