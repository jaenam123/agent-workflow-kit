#[path = "support/host_fixture.rs"]
mod host_fixture;

use host_fixture::{linked_exe, runtime, write};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Output,
};
use tempfile::TempDir;

const CLAUDE: &str = "marketplace/claude/agent-workflow-kit";
const CODEX: &str = "marketplace/codex/agent-workflow-kit";
const ANTIGRAVITY: &str = "marketplace/antigravity/agent-workflow-kit";
const PANEL: &str = "plugins/claude-worker-panel";
const CLAUDE_INDEX: &str = ".claude-plugin/marketplace.json";
const CODEX_INDEX: &str = ".agents/plugins/marketplace.json";

struct Fixture {
    root: TempDir,
    repo: PathBuf,
    home: PathBuf,
    exe: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let home = root.path().join("home");
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        runtime(&repo);
        for key in ["roles.toml", "presets/standard.toml", "presets/models.toml"] {
            write(
                &repo.join("core").join(key),
                fs::read(project.join("core").join(key)).unwrap(),
            );
        }
        write(&repo.join("core/rules/test.md"), "# Rules\n");
        write(&repo.join("core/modes/demo/data.md"), "# Mode\n");
        let skill = repo.join("core/modes/demo/skills/example");
        write(
            &skill.join("skill.md"),
            "---\nname: example\ndescription: Example\n---\n{{main}}\r\n",
        );
        write(&skill.join("assets/blob"), [0, 255]);
        let exe = linked_exe(&repo, Path::new(env!("CARGO_BIN_EXE_wf")));
        Self {
            root,
            repo,
            home,
            exe,
        }
    }

    fn run(&self, args: &[&str], code: i32) -> Output {
        let o = host_fixture::fixture_command(&self.exe, &self.home)
            .current_dir(self.root.path())
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("WF_HOME", self.home.join(".wf"))
            .env("CODEX_HOME", self.home.join(".codex"))
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env_remove("CLAUDE_CODE_PLUGIN_DIRS")
            .env("PATH", self.repo.join("path"))
            .args(args)
            .arg("--repo")
            .arg(&self.repo)
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(code), "{args:?}: {o:?}");
        o
    }
}

fn json_at(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = PathBuf::from(path.file_name().unwrap());
        if path.is_dir() {
            for (child, bytes) in files(&path) {
                result.insert(name.join(child), bytes);
            }
        } else {
            result.insert(name, fs::read(path).unwrap());
        }
    }
    result
}

#[test]
fn packages_match_the_render_and_list_every_drift_without_writing() {
    let f = Fixture::new();
    f.run(&["build"], 0);
    f.run(&["plugins", "--check"], 1);
    assert!(!f.repo.join("marketplace").exists());
    f.run(&["plugins"], 0);
    for (host, root) in [("claude", CLAUDE), ("codex", CODEX)] {
        let mut package = files(&f.repo.join(root));
        let manifest = if host == "claude" {
            ".claude-plugin/plugin.json"
        } else {
            "plugin.json"
        };
        let bytes = package.remove(Path::new(manifest)).unwrap();
        assert!(bytes.ends_with(b"\n") && !bytes.contains(&b'\r'));
        let expected = files(&f.repo.join("dist").join(host).join("skills"))
            .into_iter()
            .map(|(k, v)| (Path::new("skills").join(k), v))
            .collect();
        assert_eq!(package, expected);
    }
    let mut package = files(&f.repo.join(ANTIGRAVITY));
    package.remove(Path::new("plugin.json")).unwrap();
    let mut expected = files(&f.repo.join("dist/antigravity"));
    expected.remove(Path::new("hooks.json")).unwrap();
    expected.remove(Path::new("mcp_config.json")).unwrap();
    assert!(!expected.contains_key(Path::new("AGENTS.md")));
    assert_eq!(package, expected);
    f.run(&["plugins", "--check"], 0);
    let modified = format!("{CLAUDE}/skills/example/SKILL.md");
    let stale = format!("{CODEX}/skills/retired/old.txt");
    let agent = format!("{ANTIGRAVITY}/agents/architect.md");
    let stale_agent = format!("{ANTIGRAVITY}/agents/retired.md");
    let rules = format!("{ANTIGRAVITY}/rules/AGENTS.md");
    write(&f.repo.join(&modified), "edited");
    write(&f.repo.join(&stale), "stale");
    write(&f.repo.join(&agent), "edited");
    write(&f.repo.join(&stale_agent), "stale");
    fs::remove_file(f.repo.join(&rules)).unwrap();
    let out = f.run(&["plugins", "--check"], 1);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains(&modified) && stdout.contains(&stale));
    assert!(stdout.contains(&format!("modified: {agent}")));
    assert!(stdout.contains(&format!("unexpected: {stale_agent}")));
    assert!(stdout.contains(&format!("missing: {rules}")));
    assert_eq!(fs::read(f.repo.join(&modified)).unwrap(), b"edited");
    assert!(f.repo.join(&stale).exists());
    f.run(&["plugins"], 0);
    assert!(!f.repo.join(&stale).parent().unwrap().exists());
    f.run(&["plugins", "--check"], 0);
    assert!(f.run(&["plugins"], 0).stdout.is_empty());
}

#[test]
fn marketplaces_reference_local_plugins_with_the_required_metadata() {
    let f = Fixture::new();
    f.run(&["plugins"], 0);
    let version = env!("CARGO_PKG_VERSION");
    let name = "agent-workflow-kit";
    let owner = "agent-workflow-kit contributors";
    let claude = json_at(&f.repo.join(CLAUDE_INDEX));
    let codex = json_at(&f.repo.join(CODEX_INDEX));
    assert_eq!(
        (&claude["name"], &claude["owner"], &claude["version"]),
        (&json!(name), &json!({"name": owner}), &json!(version))
    );
    assert!(claude["description"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    let sources: Vec<_> = claude["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            assert!(p["description"].as_str().is_some_and(|s| !s.is_empty()));
            assert_eq!(p["category"], "productivity");
            (p["name"].as_str().unwrap(), p["source"].as_str().unwrap())
        })
        .collect();
    assert_eq!(
        sources,
        [
            (name, format!("./{CLAUDE}").as_str()),
            ("worker-panel", format!("./{PANEL}").as_str())
        ]
    );
    assert_eq!(
        codex,
        json!({"name":name,"interface":{"displayName":"Agent Workflow Kit"},
        "plugins":[{"name":name,"source":{"source":"local","path":format!("./{CODEX}")},
        "category":"Productivity","policy":{"installation":"AVAILABLE","authentication":"ON_INSTALL"}}]})
    );
    let valid_name = regex::Regex::new("^[a-z0-9]+(-[a-z0-9]+)*$").unwrap();
    for entry in claude["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .chain(codex["plugins"].as_array().unwrap())
    {
        let name = entry["name"].as_str().unwrap();
        assert!(
            valid_name.is_match(name)
                && !name.starts_with("claude-")
                && !name.starts_with("anthropic-")
        );
        let rel = entry["source"]
            .as_str()
            .or_else(|| entry["source"]["path"].as_str())
            .unwrap();
        assert!(
            rel.starts_with("./")
                && f.repo
                    .join(rel)
                    .canonicalize()
                    .unwrap()
                    .starts_with(f.repo.canonicalize().unwrap())
        );
    }
    let claude = json_at(&f.repo.join(CLAUDE).join(".claude-plugin/plugin.json"));
    let codex = json_at(&f.repo.join(CODEX).join("plugin.json"));
    let desc = claude["description"].as_str().unwrap();
    assert!(!desc.is_empty());
    assert_eq!(
        claude,
        json!({"name":name,"version":version,"description":desc,"author":{"name":owner}})
    );
    assert_eq!(
        json_at(&f.repo.join(ANTIGRAVITY).join("plugin.json")),
        json!({"name":name,"displayName":"Agent Workflow Kit","version":version,
            "description":desc,"author":{"name":owner}})
    );
    assert_eq!(
        codex,
        json!({"$schema":"https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
        "name":name,"version":version,"description":desc,"extensions":{"com.openai":{"interface":{
        "displayName":"Agent Workflow Kit","shortDescription":desc,"developerName":owner,"category":"Productivity"}}}})
    );
}

#[test]
fn link_into_an_external_directory_is_rejected_before_any_changes() {
    let f = Fixture::new();
    f.run(&["plugins"], 0);
    let marker = f.repo.join(CLAUDE_INDEX);
    write(&marker, "preserve until the whole tree is safe");
    let outside = f.root.path().join("outside");
    write(&outside.join("keep"), "outside");
    let link = f.repo.join(CODEX).join("skills/unowned");
    #[cfg(windows)]
    {
        let junction = std::process::Command::new("cmd")
            .current_dir(link.parent().unwrap())
            .args(["/d", "/c", "mklink", "/J", "unowned"])
            .arg(&outside)
            .output()
            .unwrap();
        assert!(junction.status.success(), "mklink /J failed: {junction:?}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    for args in [&["plugins", "--check"][..], &["plugins"]] {
        let out = f.run(args, 2);
        assert!(String::from_utf8_lossy(&out.stderr).contains("linked"));
    }
    assert_eq!(
        fs::read(marker).unwrap(),
        b"preserve until the whole tree is safe"
    );
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"outside");
}

#[test]
fn switching_content_retires_only_selected_owned_files_and_remembers_each_host() {
    let f = Fixture::new();
    let manifest = f.home.join(".wf/install-manifest.json");
    let claude = f.home.join(".claude/skills/example");
    let codex = f.home.join(".agents/skills/example");
    let panel = f.home.join(".wf").join(PANEL);
    f.run(&["install", "--tool", "both", "--no-npm"], 0);
    assert!(claude.is_dir() && codex.is_dir() && panel.is_dir());
    // An existing version 2 manifest predates content mode selection.
    let mut legacy = json_at(&manifest);
    legacy.as_object_mut().unwrap().remove("content");
    write(&manifest, serde_json::to_vec(&legacy).unwrap());
    write(&claude.join("my-notes.md"), "user file");
    let out = f.run(
        &[
            "install",
            "--tool",
            "claude",
            "--no-npm",
            "--content",
            "plugin",
            "--set-plugin-env",
        ],
        0,
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains("CLAUDE_CODE_PLUGIN_DIRS"));
    assert_eq!(json_at(&manifest)["content"]["claude"], "plugin");
    assert!(!claude.join("SKILL.md").exists() && !panel.exists());
    assert!(codex.join("SKILL.md").is_file());
    assert_eq!(fs::read(claude.join("my-notes.md")).unwrap(), b"user file");
    f.run(&["install", "--tool", "both", "--no-npm"], 0);
    assert_eq!(
        json_at(&manifest)["content"],
        json!({"claude":"plugin","codex":"files"})
    );
    f.run(
        &[
            "install",
            "--tool",
            "both",
            "--content",
            "plugin",
            "--no-npm",
        ],
        0,
    );
    assert!(!codex.exists() && !panel.exists());
    for key in [
        ".claude/agents/architect.md",
        ".codex/agents/architect.toml",
        ".claude/CLAUDE.md",
        ".codex/AGENTS.md",
        ".wf/modes/demo/data.md",
        ".wf/bridge/src/server.mjs",
        ".wf/presets/standard.toml",
        ".claude/settings.json",
        ".codex/hooks.json",
        ".codex/config.toml",
    ] {
        assert!(f.home.join(key).is_file(), "{key}");
    }
    f.run(&["uninstall", "--tool", "claude"], 0);
    assert_eq!(json_at(&manifest)["content"], json!({"codex":"plugin"}));
    f.run(
        &[
            "install",
            "--tool",
            "codex",
            "--content",
            "files",
            "--no-npm",
        ],
        0,
    );
    assert!(codex.join("SKILL.md").is_file());
    f.run(&["uninstall"], 0);
    assert!(!manifest.exists() && !codex.exists());
    assert!(claude.join("my-notes.md").is_file());
}
