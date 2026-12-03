#[path = "support/host_fixture.rs"]
mod host_fixture;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

fn put(path: &Path, data: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}
fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for child in fs::read_dir(src).unwrap() {
        let child = child.unwrap();
        let to = dst.join(child.file_name());
        if child.file_type().unwrap().is_dir() {
            copy_dir(&child.path(), &to);
        } else {
            fs::copy(child.path(), to).unwrap();
        }
    }
}
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(base: &Path, p: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in fs::read_dir(p).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                visit(base, &p, out);
            } else {
                out.insert(p.strip_prefix(base).unwrap().into(), fs::read(p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}
struct Fixture {
    repo: TempDir,
    home: TempDir,
    exe: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let repo = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let core = repo.path().join("core");
        copy_dir(&project.join("core/presets"), &core.join("presets"));
        put(
            &core.join("roles.toml"),
            fs::read(project.join("core/roles.toml")).unwrap(),
        );
        put(
            &core.join("rules/00-start.md"),
            "# Orchestration\n{{main}}\n",
        );
        put(&core.join("rules/10-end.md"), "# Context\n");
        put(
            &core.join("modes/general/skills/example-skill/SKILL.md"),
            "---\nname: example-skill\ndescription: Example\n---\n# Example\n{{main}}\n",
        );
        host_fixture::runtime(repo.path());
        let exe = host_fixture::linked_exe(repo.path(), Path::new(env!("CARGO_BIN_EXE_wf")));
        Self { repo, home, exe }
    }
    fn r(&self, p: &str) -> PathBuf {
        self.repo.path().join(p)
    }
    fn h(&self, p: &str) -> PathBuf {
        self.home.path().join(p)
    }
    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &[])
    }
    fn run_with(&self, args: &[&str], vars: &[(&str, &Path)]) -> Output {
        let mut cmd = host_fixture::fixture_command(&self.exe, self.home.path());
        cmd.arg("--home")
            .arg(self.home.path())
            .arg("--repo")
            .arg(self.repo.path())
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .env("WF_HOME", self.h(".wf"))
            .env("CLAUDE_CONFIG_DIR", self.h(".claude"))
            .env("CODEX_HOME", self.h(".codex"))
            .current_dir(self.repo.path());
        for (key, value) in vars {
            cmd.env(key, value);
        }
        if args.first() == Some(&"doctor") {
            cmd.env("PATH", self.home.path());
        } else if matches!(args.first(), Some(&"install" | &"uninstall")) {
            cmd.env("PATH", self.r("path"));
        }
        cmd.args(args).output().unwrap()
    }
    fn ok(&self, args: &[&str]) -> Output {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
    fn leftovers(&self, args: &[&str]) -> Output {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        out
    }
    fn backups(&self, rel: &str) -> Vec<Vec<u8>> {
        fs::read_dir(self.h(".wf/backups"))
            .unwrap()
            .filter_map(|d| fs::read(d.unwrap().path().join(rel)).ok())
            .collect()
    }
}

#[test]
fn builds_are_deterministic_with_target_specific_terms_and_binary_assets() {
    let f = Fixture::new();
    let asset = "skills/example-skill/assets/sample.bin";
    put(
        &f.r(&format!("core/modes/general/{asset}")),
        [0, 255, 13, 10],
    );
    put(&f.r("core/rules/05-middle.md"), "middle\r\n");
    f.ok(&["build"]);
    let first = snapshot(&f.r("dist"));
    f.ok(&["build"]);
    assert_eq!(first, snapshot(&f.r("dist")));
    f.ok(&["build", "--out", "second"]);
    assert_eq!(first, snapshot(&f.r("second")));
    for (target, rules, term) in [
        ("claude", "CLAUDE.wf.md", "메인(Claude) 세션"),
        ("codex", "AGENTS.wf.md", "메인(Codex) 세션"),
        ("antigravity", "rules/AGENTS.md", "메인(Antigravity) 세션"),
    ] {
        let root = f.r("dist").join(target);
        let rendered = fs::read_to_string(root.join(rules)).unwrap();
        assert!(!rendered.contains('\r'));
        assert!(
            rendered.find("Orchestration") < rendered.find("middle")
                && rendered.find("middle") < rendered.find("Context")
        );
        assert!(rendered.contains(term));
        assert!(
            fs::read_to_string(root.join("skills/example-skill/SKILL.md"))
                .unwrap()
                .contains(term)
        );
        assert_eq!(fs::read(root.join(asset)).unwrap(), [0, 255, 13, 10]);
    }
    fs::remove_file(f.r(&format!("core/modes/general/{asset}"))).unwrap();
    f.ok(&["build"]);
    assert!(!f.r(&format!("dist/claude/{asset}")).exists());
    f.ok(&["scan", "dist", "core"]);
}

#[test]
fn targets_use_the_same_four_agent_ids() {
    let f = Fixture::new();
    f.ok(&["build"]);
    let models: toml::Value =
        toml::from_str(&fs::read_to_string(f.r("core/presets/models.toml")).unwrap()).unwrap();
    let read = "Read, Grep, Glob";
    let web = "Read, Grep, Glob, WebSearch, WebFetch";
    for (id, claude_alias, gpt_alias, effort, tools) in [
        ("architect", "sonnet", "mid", "high", web),
        ("researcher", "sonnet", "mid", "medium", web),
        ("reviewer", "opus", "high", "high", read),
        ("critic", "opus", "high", "high", read),
    ] {
        let codex: toml::Value = toml::from_str(
            &fs::read_to_string(f.r(&format!("dist/codex/agents/{id}.toml"))).unwrap(),
        )
        .unwrap();
        let claude = fs::read_to_string(f.r(&format!("dist/claude/agents/{id}.md"))).unwrap();
        assert_eq!(codex["name"].as_str(), Some(id));
        assert_eq!(codex["model"], models["gpt"][gpt_alias]);
        assert_eq!(codex["model_reasoning_effort"].as_str(), Some(effort));
        assert_eq!(codex["sandbox_mode"].as_str(), Some("read-only"));
        assert!(codex.get("tools").is_none());
        let header = claude
            .strip_prefix("---\n")
            .unwrap()
            .split_once("\n---\n")
            .unwrap()
            .0;
        assert!(header.lines().any(|l| l == format!("tools: {tools}")));
        assert!(!header.contains("sandbox_mode:"));
        assert!(claude.lines().any(|l| l == format!("name: \"{id}\"")));
        assert!(header.lines().any(|l| l == format!("effort: \"{effort}\"")));
        assert!(claude.lines().any(|l| l
            == format!(
                "model: \"{}\"",
                models["claude"][claude_alias].as_str().unwrap()
            )));
        let instructions = codex["developer_instructions"].as_str().unwrap();
        assert!(instructions.contains("Reply to the orchestrator in English."));
        assert!(claude.ends_with(instructions));
        let agent = fs::read_to_string(f.r(&format!("dist/antigravity/agents/{id}.md"))).unwrap();
        let model = if gpt_alias == "high" { "pro" } else { "flash" };
        let search = if tools == web { "  - search_web\n" } else { "" };
        assert_eq!(agent, format!(
            "---\nname: {id}\ndescription: {}\nmodel: {model}\nmainAgent: false\nsubagent: true\ncommandExecutionPolicy: sandbox\ntools:\n  - read_file\n{search}  - send_message\n---\n\n{instructions}",
            serde_json::to_string(codex["description"].as_str().unwrap()).unwrap()
        ));
    }
}

#[test]
fn build_renders_portable_host_registrations_and_adapter_headers() {
    let f = Fixture::new();
    let adapters = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../adapters");
    copy_dir(&adapters, &f.r("adapters"));
    let workflow_rule = "core/rules/20-worker-panel-and-traits.md";
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(workflow_rule),
        f.r(workflow_rule),
    )
    .unwrap();
    let out = f.run_with(&["build"], &[("WF_HOME", &f.h("private-workflow-home"))]);
    assert!(out.status.success(), "{out:?}");
    let read = |rel: &str| {
        let text = fs::read_to_string(f.r("dist").join(rel)).unwrap();
        assert!(!text.contains("private-workflow-home"));
        assert!(
            !text.contains(r":\")
                && !text.contains(":/")
                && !text.contains("/Users/")
                && !text.contains("/home/")
        );
        text
    };
    for (target, file, rules) in [
        ("codex", "hooks.json", "AGENTS.wf.md"),
        ("claude", "settings.json", "CLAUDE.wf.md"),
    ] {
        let hooks: Value = serde_json::from_str(&read(&format!("{target}/{file}"))).unwrap();
        assert_eq!(hooks["hooks"].as_object().unwrap().len(), 3);
        for (event, command) in [
            ("SessionStart", "session-start"),
            ("UserPromptSubmit", "prompt"),
            ("Stop", "stop"),
        ] {
            let expected = if target == "claude" {
                serde_json::json!({"type":"command","command":"wf-harness.exe","args":["hook",command]})
            } else {
                serde_json::json!({"type":"command",
                    "command":format!("'wf-harness.exe' hook {command} --host codex"),
                    "commandWindows":format!("& 'wf-harness.exe' hook {command} --host codex")})
            };
            assert_eq!(hooks["hooks"][event][0]["hooks"][0], expected);
        }
        let header = fs::read_to_string(adapters.join(target).join("rules-header.md")).unwrap();
        let rendered = fs::read_to_string(f.r(&format!("dist/{target}/{rules}"))).unwrap();
        assert!(rendered.starts_with(&header.replace("\r\n", "\n")));
        assert_eq!(
            rendered.contains("`agent-workflow-kit:<name>`"),
            target == "claude"
        );
        if target == "claude" {
            assert!(rendered.contains("`Skill`"));
            assert!(rendered.contains("파일 설치 시 `<name>`"));
        }
    }
    let cfg: toml::Value = toml::from_str(&read("codex/config.toml")).unwrap();
    assert_eq!(cfg["mcp_servers"].as_table().unwrap().len(), 1);
    let server = &cfg["mcp_servers"]["pipeline_workers"];
    assert_eq!(server["command"].as_str(), Some("node"));
    assert_eq!(
        server["args"][0].as_str(),
        Some("<WF_HOME>/bridge/src/server.mjs")
    );
    assert_eq!(server["env_vars"][0].as_str(), Some("WF_HOME"));
    assert!(server.get("env").is_none());
    assert!(!f.r("dist/claude/.mcp.json").exists());
    let claude = read("claude/mcp-add.txt");
    assert!(claude.lines().any(|line| line ==
        r#"claude mcp add --scope user pipeline_workers -- node "<WF_HOME>\bridge\src\server.mjs""#));
    assert!(claude.contains(r#"-e "WF_HOME=<WF_HOME>" --scope user pipeline_workers -- node"#));
    let hooks: Value = serde_json::from_str(&read("antigravity/hooks.json")).unwrap();
    let handler = |cmd: &str| {
        serde_json::json!([{
            "type":"command", "command": format!("wf-harness.exe hook {cmd} --host antigravity"), "timeout":30
        }])
    };
    assert_eq!(
        hooks,
        serde_json::json!({"agent-workflow-kit":{
            "SessionStart":handler("session-start"), "PreInvocation":handler("prompt"), "Stop":handler("stop")
        }})
    );
    let mcp: Value = serde_json::from_str(&read("antigravity/mcp_config.json")).unwrap();
    assert_eq!(
        mcp,
        serde_json::json!({"mcpServers":{"pipeline_workers":{
            "command":"node","args":["<WF_HOME>/bridge/src/server.mjs"],"env":{"WF_HOME":"<WF_HOME>"}
        }}})
    );
    let header = fs::read_to_string(adapters.join("antigravity/rules-header.md")).unwrap();
    let rules = fs::read_to_string(f.r("dist/antigravity/rules/AGENTS.md")).unwrap();
    assert!(rules.starts_with(&header.replace("\r\n", "\n")));
}

#[test]
fn antigravity_rules_limit_counts_rendered_utf8_bytes() {
    let f = Fixture::new();
    let rules = f.r("core/rules/00-start.md");
    fs::remove_file(f.r("core/rules/10-end.md")).unwrap();
    let mut content = "한".repeat(8000);
    put(&rules, &content);
    f.ok(&["build"]);
    let result = f.r("dist/antigravity/rules/AGENTS.md");
    assert_eq!(fs::metadata(&result).unwrap().len(), 24_000);
    content.push('!');
    put(&rules, content);
    assert!(error(f.run(&["build"])).contains("antigravity/rules/AGENTS.md is 24001 bytes"));
    assert_eq!(fs::metadata(result).unwrap().len(), 24_000);
}

#[test]
fn antigravity_rejects_a_skill_named_for_another_folder() {
    let f = Fixture::new();
    put(
        &f.r("core/modes/general/skills/example-skill/SKILL.md"),
        "---\nname: other-skill\ndescription: Example\n---\n",
    );
    assert!(
        error(f.run(&["build"])).contains("example-skill frontmatter name must match its folder")
    );
    assert!(!f.r("dist/.wf-build.json").exists());
}

#[test]
fn mode_data_rejects_placeholders_before_build_writes() {
    let f = Fixture::new();
    put(&f.r("core/modes/sample/nested/template"), b"\xff{{main}}");
    assert!(error(f.run(&["build"]))
        .contains("placeholder in shared mode data: shared/modes/sample/nested/template"));
    assert!(!f.r("dist/.wf-build.json").exists());
}

#[test]
fn installed_mode_files_match_the_public_sources_until_last_owner_leaves() {
    let f = Fixture::new();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core/modes/general");
    copy_dir(&source, &f.r("core/modes/general"));
    f.ok(INSTALL);
    f.ok(&["build"]);
    let shared = snapshot(&f.r("dist/shared/modes"));
    let installed = f.h(".wf/modes");
    assert_eq!(snapshot(&installed), shared);
    for (rel, bytes) in snapshot(&source) {
        if !rel.starts_with("skills") {
            assert_eq!(shared.get(&Path::new("general").join(rel)), Some(&bytes));
        }
    }
    f.ok(&["uninstall", "--target", "claude"]);
    assert_eq!(snapshot(&installed), shared);
    f.ok(&["uninstall", "--target", "codex"]);
    assert!(!installed.join("general").exists());
}

#[test]
fn shared_mode_data_preserves_bytes_and_restores_on_last_uninstall() {
    for first in ["claude", "codex", "both"] {
        let f = Fixture::new();
        let dest = ".wf/modes/sample/vale/.vale.ini";
        let src = f.r("core/modes/sample/vale/.vale.ini");
        let bytes = b"rules\r\n\xff";
        put(&src, bytes);
        put(&f.h(dest), b"user config");
        assert!(error(f.run(&["install", "--target", first]))
            .contains(&format!("unmanaged file conflict: {dest}")));
        f.ok(&["install", "--target", first, "--force"]);
        let other = if first == "codex" { "claude" } else { "codex" };
        f.ok(&["install", "--target", other]);
        f.ok(&["build"]);
        assert_eq!(
            fs::read(f.r("dist/shared/modes/sample/vale/.vale.ini")).unwrap(),
            bytes
        );
        assert_eq!(f.backups(dest), [b"user config".to_vec()]);
        let manifest =
            || serde_json::from_slice::<Value>(&fs::read(f.h(MANIFEST)).unwrap()).unwrap();
        assert_eq!(
            manifest()["entries"][dest]["targets"],
            serde_json::json!(["claude", "codex"])
        );
        f.ok(&["uninstall", "--target", other]);
        let remaining = if other == "claude" { "codex" } else { "claude" };
        assert_eq!(
            manifest()["entries"][dest]["targets"],
            serde_json::json!([remaining])
        );
        assert_eq!(fs::read(f.h(dest)).unwrap(), bytes);
        put(&f.h(dest), "edited");
        assert!(error(f.run(&["install", "--target", remaining])).contains("--force"));
        f.ok(&["uninstall", "--target", remaining, "--force"]);
        assert_eq!(fs::read(f.h(dest)).unwrap(), b"user config");
        fs::remove_file(src).unwrap();
        f.ok(&["build"]);
        assert!(!f.r("dist/shared/modes/sample/vale/.vale.ini").exists());
    }
}

#[test]
fn legacy_user_files_in_mode_directory_survive_reinstall() {
    let f = Fixture::new();
    put(&f.r("core/modes/sample/house-rules.md"), "managed rules");
    let user_file = f.h(".wf/modes/sample/notes/personal.md");
    f.ok(INSTALL);
    put(&user_file, "my notes");
    f.ok(&["uninstall"]);
    assert!(!f.h(".wf/modes/sample/house-rules.md").exists());
    f.ok(INSTALL);
    assert_eq!(
        fs::read(f.h(".wf/modes/sample/house-rules.md")).unwrap(),
        b"managed rules"
    );
    assert_eq!(fs::read(user_file).unwrap(), b"my notes");
}

#[test]
fn rebuild_retires_removed_skills_and_legacy_empty_directories() {
    let f = Fixture::new();
    let removed = "core/modes/general/skills/removed";
    put(
        &f.r(removed).join("SKILL.md"),
        "---\nname: removed\ndescription: Retired\n---\nold",
    );
    put(&f.r(removed).join("assets/nested/example"), "old asset");
    f.ok(&["build"]);
    fs::remove_dir_all(f.r(removed)).unwrap();
    // A previous CLI could leave an empty directory out of its file-only index.
    fs::create_dir_all(f.r("dist/shared/modes/retired/nested")).unwrap();
    f.ok(&["build"]);
    f.ok(&["build", "--out", "fresh"]);
    assert_eq!(snapshot(&f.r("dist")), snapshot(&f.r("fresh")));
    for path in [
        "claude/skills/removed",
        "codex/skills/removed",
        "antigravity/skills/removed",
        "shared/modes",
    ] {
        assert!(!f.r("dist").join(path).exists());
    }
}

#[test]
fn panel_term_identifies_each_targets_settings() {
    let f = Fixture::new();
    put(
        &f.r("core/modes/general/skills/example-skill/SKILL.md"),
        "---\nname: example-skill\ndescription: Example\n---\n{{panel}}",
    );
    f.ok(&["build"]);
    for (target, panel) in [
        ("claude", "워커 패널(`/workers`)"),
        ("codex", "로컬 워커 설정"),
        ("antigravity", "워커 설정 웹페이지(`worker-panel-web`)"),
    ] {
        assert_eq!(
            fs::read_to_string(f.r(&format!("dist/{target}/skills/example-skill/SKILL.md")))
                .unwrap()
                .lines()
                .last()
                .unwrap(),
            panel
        );
    }
}

#[test]
fn only_full_preset_overrides_auto_compact_window() {
    let f = Fixture::new();
    for name in ["full", "standard", "lite", "solo-gpt", "solo-claude"] {
        f.ok(&["preset", "use", name]);
        let result: Value =
            serde_json::from_slice(&fs::read(f.h(".wf/panel/preset.json")).unwrap()).unwrap();
        if name == "full" {
            assert_eq!(result["auto_compact_window"], 700000);
        } else {
            assert!(result.get("auto_compact_window").is_none(), "{name}");
        }
    }
}

#[test]
fn rejects_unknown_terms_and_duplicate_skills_before_writing() {
    let f = Fixture::new();
    let p = f.r("core/rules/05-bad.md");
    put(&p, "{{unknown_term}}");
    let output = f.run(&["build"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown placeholder {{unknown_term}}")
    );
    assert!(!f.r("dist/.wf-build.json").exists());
    fs::remove_file(p).unwrap();
    put(
        &f.r("core/modes/sample/skills/example-skill/SKILL.md"),
        "duplicate",
    );
    let output = f.run(&["build"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("duplicate skill name"));
}

#[test]
fn install_roundtrip_preserves_original_bytes_and_makes_backups() {
    let f = Fixture::new();
    let claude = ".claude/CLAUDE.md";
    let codex = ".codex/AGENTS.md";
    let a = b"\xef\xbb\xbfuser line\r\nbinary-safe \xff";
    let b = b"user rules\r\n";
    put(&f.h(claude), a);
    put(&f.h(codex), b);
    f.ok(&["install", "--target", "both"]);
    let installed_a = fs::read(f.h(claude)).unwrap();
    assert!(installed_a.starts_with(&[a.as_ref(), b"\n<!-- wf:begin -->\n"].concat()));
    assert!(fs::read(f.h(codex))
        .unwrap()
        .starts_with(&[b.as_ref(), b"<!-- wf:begin -->\n"].concat()));
    assert_eq!(f.backups(claude), [a.to_vec()]);
    assert_eq!(f.backups(codex), [b.to_vec()]);
    let home_snapshot = snapshot(f.home.path());
    f.ok(&["install", "--target", "both"]);
    assert_eq!(home_snapshot, snapshot(f.home.path()));
    let edited = ".agents/skills/example-skill/SKILL.md";
    put(&f.h(edited), "my edit");
    let result = f.leftovers(&["uninstall"]);
    assert!(String::from_utf8_lossy(&result.stderr).contains("keeping modified file"));
    assert_eq!(fs::read(f.h(edited)).unwrap(), b"my edit");
    assert_eq!(fs::read(f.h(claude)).unwrap(), a);
    assert_eq!(fs::read(f.h(codex)).unwrap(), b);
    assert!(f.backups(claude).contains(&installed_a));
    assert!(!f.h(".wf/install-manifest.json").exists());
    assert!(!f.h(".claude/skills/example-skill").exists());
    assert!(!f.h(".claude/agents/reviewer.md").exists());
    let after = snapshot(f.home.path());
    f.ok(&["uninstall"]);
    assert_eq!(after, snapshot(f.home.path()));
}

#[test]
fn existing_block_preserves_prefix_suffix_and_updated_user_content() {
    let f = Fixture::new();
    let p = f.h(".codex/AGENTS.md");
    put(
        &p,
        b"\xef\xbb\xbf<!-- wf:begin -->\r\nold\r\n<!-- wf:end -->\r\nsuffix\xff",
    );
    assert!(error(f.run(&["install", "--target", "codex"])).contains("unmanaged wf rules block"));
    f.ok(&["install", "--target", "codex", "--force"]);
    let mut installed = fs::read(&p).unwrap();
    assert!(installed.starts_with(b"\xef\xbb\xbf<!-- wf:begin -->\n"));
    assert!(installed.ends_with(b"<!-- wf:end -->\r\nsuffix\xff"));
    installed.extend(b"\nnew note");
    put(&p, installed);
    f.ok(&["uninstall", "--target", "codex"]);
    assert_eq!(
        fs::read(p).unwrap(),
        b"\xef\xbb\xbf\r\nsuffix\xff\nnew note"
    );
}

#[test]
fn rejects_unmanaged_agents_and_skill_directories_until_forced() {
    let f = Fixture::new();
    let agent = ".codex/agents/reviewer.toml";
    put(&f.h(agent), "custom agent");
    let output = f.run(&["install", "--target", "both"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unmanaged file conflict"));
    assert!(!f.h(".claude/CLAUDE.md").exists());
    assert_eq!(fs::read(f.h(agent)).unwrap(), b"custom agent");
    let skill = ".claude/skills/example-skill/SKILL.md";
    put(&f.h(skill), "custom skill");
    let output = f.run(&["install", "--target", "claude"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unmanaged skill conflict"));
    f.ok(&["install", "--target", "both", "--force"]);
    assert_eq!(f.backups(skill), [b"custom skill".to_vec()]);
    assert_eq!(f.backups(agent), [b"custom agent".to_vec()]);
    f.ok(&["uninstall"]);
    assert!(!f.h(".codex/AGENTS.md").exists());
}

#[test]
fn dry_run_writes_nothing_and_malformed_markers_are_rejected() {
    let f = Fixture::new();
    f.ok(&[
        "install",
        "--target",
        "both",
        "--dry-run",
        "--preset",
        "full",
    ]);
    assert!(snapshot(f.home.path()).is_empty());
    assert!(!f.r("dist/.wf-build.json").exists());
    let path = f.h(".claude/CLAUDE.md");
    put(&path, b"<!-- wf:begin -->\nnotes");
    assert!(!f.run(&["install", "--target", "both"]).status.success());
    assert_eq!(fs::read(path).unwrap(), b"<!-- wf:begin -->\nnotes");
    assert!(!f.h(".claude/agents").exists());
}

#[test]
fn scan_redacts_findings_and_honors_exclusions_and_denylist() {
    let f = Fixture::new();
    let token = format!("sk-{}", "x".repeat(25));
    let mac = ["", "Users", "fixture-account", "folder"].join("/");
    let win = ["C:", "Users", "fixture-account", "file"].join("\\");
    let other = "private-marker";
    put(
        &f.r("samples/a.txt"),
        format!("{token}\n{mac}\n{win}\n{other}\n"),
    );
    for dir in ["node_modules", ".git"] {
        put(&f.r(&format!("samples/{dir}/bad.txt")), &token);
    }
    put(&f.r("samples/blob"), format!("\0{token}"));
    put(&f.r("deny"), format!("# extra\n{other}"));
    let out = f.run(&["scan", "--denylist", "deny", "samples"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
    for value in [&token, &mac, &win, &other.to_string()] {
        assert!(!text.contains(value));
    }
    for report in [
        "a.txt:1: api-key",
        "a.txt:2: home-path",
        "a.txt:3: home-path",
        "a.txt:4: denylist-2",
    ] {
        assert!(text.contains(report));
    }
    assert!(text.contains("blob: skipped-binary-or-non-utf8"));
    assert_eq!(text.lines().count(), 5);
    put(
        &f.r("samples/a.txt"),
        ["<user>", "USER", "you"]
            .map(|s| ["", "Users", s, "file"].join("/"))
            .join("\n"),
    );
    f.ok(&["scan", "samples", "core"]);
}

#[test]
fn presets_resolve_slots_and_preserve_shared_ownership() {
    let f = Fixture::new();
    let list = String::from_utf8(f.ok(&["preset", "list"]).stdout).unwrap();
    assert_eq!(
        list.lines().collect::<Vec<_>>(),
        ["full", "lite", "solo-claude", "solo-gpt", "standard"]
    );
    assert!(!f.ok(&["preset", "show", "standard"]).stdout.is_empty());
    let models = f.r("core/presets/models.toml");
    let text = fs::read_to_string(&models)
        .unwrap()
        .replace("sonnet = \"sonnet\"", "sonnet = \"fixture-model\"");
    put(&models, text);
    f.ok(&["preset", "use", "standard"]);
    let p = f.h(".wf/panel/preset.json");
    let data: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
    assert_eq!(data["name"], "standard");
    assert_eq!(data["main_model"], "opus");
    assert_eq!(data["claude_slots"][0], "fixture-model");
    assert_eq!(data["gpt_slots"][0], "gpt-6.2-astra");
    f.ok(&["install", "--target", "both", "--preset", "solo-gpt"]);
    f.ok(&["uninstall", "--target", "claude"]);
    assert!(p.exists() && f.h(".codex/AGENTS.md").exists());
    assert!(!f.h(".claude/CLAUDE.md").exists());
    f.ok(&["uninstall", "--target", "codex"]);
    assert!(!p.exists());
}

#[test]
fn legacy_preset_keys_resolve_through_the_current_family_registry() {
    let f = Fixture::new();
    let presets = f.r("core/presets");
    let standard = fs::read_to_string(presets.join("standard.toml")).unwrap();
    let legacy = standard
        .replace("\"opus\"", "\"fable\"")
        .replace("[\"sonnet\",\"haiku\"]", "[\"fable\"]")
        .replace("[\"high\"]", "[\"astra\", \"sol\", \"terra\", \"luna\"]");
    put(&presets.join("legacy.toml"), legacy);
    let registry =
        "\u{feff}[gpt]\nhigh=\"H\"\nmid=\"M\"\nlow=\"L\"\n[claude]\nopus=\"O\" # custom ID\n";
    for (mapping, expected) in [("", "O"), ("fable=\"custom[1m]\"\n", "custom[1m]")] {
        put(&presets.join("models.toml"), format!("{registry}{mapping}"));
        let out = f.ok(&["preset", "use", "legacy"]);
        assert!(!String::from_utf8_lossy(&out.stderr).contains("Warning: models.toml"));
        let p: Value =
            serde_json::from_slice(&fs::read(f.h(".wf/panel/preset.json")).unwrap()).unwrap();
        assert_eq!(p["main_model"], expected);
        assert_eq!(p["claude_slots"], serde_json::json!([expected]));
        assert_eq!(p["gpt_slots"], serde_json::json!(["H", "M", "M", "L"]));
    }
}

#[test]
fn preset_registry_falls_back_with_a_warning_only_when_invalid() {
    let f = Fixture::new();
    let path = f.r("core/presets/models.toml");
    put(&path, "[claude]\nopus=\"custom\"\n[gpt]\nmid='invalid'\n");
    let out = f.ok(&["preset", "use", "standard"]);
    let warning = String::from_utf8(out.stderr).unwrap();
    assert_eq!(warning.lines().count(), 1);
    assert!(warning.contains("Warning: models.toml") && warning.contains("built-in"));
    let p: Value =
        serde_json::from_slice(&fs::read(f.h(".wf/panel/preset.json")).unwrap()).unwrap();
    assert_eq!(p["main_model"], "opus");
    fs::remove_file(path).unwrap();
    assert!(f.ok(&["preset", "use", "standard"]).stderr.is_empty());
}

#[test]
fn freeze_sorted_manifest_detects_changed_and_missing_inputs() {
    let f = Fixture::new();
    put(&f.r("z"), "123");
    put(&f.r("a"), "456");
    f.ok(&["freeze", "z", "a", "--out", "freeze.json"]);
    let bytes = fs::read_to_string(f.r("freeze.json")).unwrap();
    assert!(bytes.find(r#""a""#) < bytes.find(r#""z""#));
    let m: Value = serde_json::from_str(&bytes).unwrap();
    assert_eq!(m["a"]["size"], 3);
    assert_eq!(m["a"]["sha256"].as_str().unwrap().len(), 64);
    f.ok(&["freeze", "--check", "freeze.json"]);
    put(&f.r("a"), "789");
    assert_eq!(
        f.run(&["freeze", "--check", "freeze.json"]).status.code(),
        Some(1)
    );
    put(&f.r("a"), "456");
    fs::remove_file(f.r("z")).unwrap();
    assert_eq!(
        f.run(&["freeze", "--check", "freeze.json"]).status.code(),
        Some(1)
    );
}

#[test]
fn doctor_reports_missing_tools_drift_and_corrupt_manifests() {
    let f = Fixture::new();
    #[cfg(windows)]
    put(&f.h("codex.cmd"), "@echo fixture-version\r\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let shim = f.h("codex");
        put(&shim, "#!/bin/sh\necho fixture-version\n");
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).unwrap();
    }
    f.ok(&["install", "--target", "codex"]);
    put(&f.h(".codex/agents/researcher.toml"), "edit");
    let result = f.run(&["doctor"]);
    assert_eq!(result.status.code(), Some(1));
    let out = String::from_utf8(result.stdout).unwrap();
    assert!(out.contains("codex: fixture-version"));
    for tool in ["claude", "node", "git", "markitdown"] {
        assert!(out.contains(&format!("{tool}: unavailable")));
    }
    assert!(out.contains("changed: .codex/agents/researcher.toml"));
    put(&f.h(".wf/install-manifest.json"), b"{");
    assert!(!f.run(&["doctor"]).status.success());
}

const INSTALL: &[&str] = &["install", "--target", "both"];
const RULE: &str = ".claude/CLAUDE.md";
const AGENT: &str = ".claude/agents/architect.md";
const MANIFEST: &str = ".wf/install-manifest.json";

fn error(output: Output) -> String {
    assert!(!output.status.success(), "unexpected success");
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn force_restores_original_agent_and_skill() {
    let f = Fixture::new();
    let skill = ".agents/skills/example-skill/SKILL.md";
    for key in [AGENT, skill] {
        put(&f.h(key), b"user\xff\r\n");
    }
    f.ok(&["install", "--target", "both", "--force"]);
    f.ok(INSTALL);
    f.ok(&["uninstall"]);
    for key in [AGENT, skill] {
        assert_eq!(fs::read(f.h(key)).unwrap(), b"user\xff\r\n");
    }
}

#[test]
fn reinstall_requires_force_for_managed_drift_and_remembers_created_files() {
    let f = Fixture::new();
    put(&f.r("core/modes/general/test.md"), "mode");
    f.ok(INSTALL);
    let keys = [
        AGENT,
        ".agents/skills/example-skill/SKILL.md",
        ".wf/modes/general/test.md",
    ];
    for key in keys {
        put(&f.h(key), "user edit");
    }
    assert!(error(f.run(INSTALL)).contains("--force"));
    assert_eq!(fs::read(f.h(AGENT)).unwrap(), b"user edit");
    f.ok(&["install", "--target", "both", "--force"]);
    f.ok(&["uninstall"]);
    for key in keys {
        assert!(!f.h(key).exists());
        assert!(f.backups(key).contains(&b"user edit".to_vec()));
    }
}

fn edit_block(f: &Fixture) -> Vec<u8> {
    let text = fs::read_to_string(f.h(RULE))
        .unwrap()
        .replace("# Context", "# User edit");
    put(&f.h(RULE), &text);
    text.into_bytes()
}

#[test]
fn edited_blocks_require_force_and_never_delete_edited_rules_file() {
    for reinstall in [false, true] {
        let f = Fixture::new();
        f.ok(INSTALL);
        let edited = edit_block(&f);
        let args = if reinstall { INSTALL } else { &["uninstall"] };
        let out = f.run(args);
        assert_eq!(out.status.code(), Some(if reinstall { 2 } else { 3 }));
        assert!(String::from_utf8_lossy(&out.stderr).contains("--force"));
        assert_eq!(fs::read(f.h(RULE)).unwrap(), edited);
        let mut forced = args.to_vec();
        forced.push("--force");
        let out = f.ok(&forced);
        let report =
            String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
        assert!(report.contains("backups"));
        assert!(f.backups(RULE).contains(&edited));
        if reinstall {
            f.ok(&["uninstall"]);
        }
        assert!(f.h(RULE).is_file());
        for i in 0..4 {
            put(&f.r("core/rules/10-end.md"), format!("new section {i}\n"));
            f.ok(INSTALL);
        }
        assert!(f.backups(RULE).contains(&edited));
    }
}

#[test]
fn interrupted_install_blocks_mutations_and_doctor_reports_journal() {
    let f = Fixture::new();
    f.ok(INSTALL);
    let new: Value = serde_json::from_slice(&fs::read(f.h(MANIFEST)).unwrap()).unwrap();
    // Simulate process loss after one managed write and before final manifest publication.
    fs::remove_file(f.h(MANIFEST)).unwrap();
    fs::remove_file(f.h(AGENT)).unwrap();
    put(
        &f.h(".wf/pending-manifest.json"),
        serde_json::to_vec(&serde_json::json!({"state":"pending","old":null,"new":new})).unwrap(),
    );
    let before = snapshot(f.home.path());
    let doctor = f.run(&["doctor"]);
    assert_eq!(doctor.status.code(), Some(3));
    assert!(String::from_utf8(doctor.stdout)
        .unwrap()
        .contains("pending"));
    for args in [
        INSTALL,
        &["uninstall"],
        &["preset", "use", "lite"],
        &["backups", "prune"],
    ] {
        assert!(error(f.run(args)).contains("pending"));
        assert_eq!(snapshot(f.home.path()), before);
    }
}

#[test]
fn refuses_utf16_and_nul_rules() {
    for (path, bytes) in [
        (RULE, &[0xff, 0xfe, 65, 0][..]),
        (".codex/AGENTS.md", &[0xfe, 0xff, 0, 65]),
        (RULE, b"user\0text"),
    ] {
        let f = Fixture::new();
        put(&f.h(path), bytes);
        let err = error(f.run(INSTALL));
        assert!(err.contains("UTF-16") || err.contains("NUL"));
        assert_eq!(fs::read(f.h(path)).unwrap(), bytes);
    }
}

#[test]
fn overrides_record_roots_and_survive_environment_changes() {
    let f = Fixture::new();
    let other = tempfile::tempdir().unwrap();
    let claude = other.path().join("claude-work");
    let codex = other.path().join("codex-work");
    let out = f.run_with(
        INSTALL,
        &[("CLAUDE_CONFIG_DIR", &claude), ("CODEX_HOME", &codex)],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        codex.join("AGENTS.md").exists() && claude.join("skills/example-skill/SKILL.md").exists()
    );
    assert!(f.h(".agents/skills/example-skill/SKILL.md").is_file());
    assert!(!f.h(".codex").exists() && !f.h(".claude").exists());
    let m: Value = serde_json::from_slice(&fs::read(f.h(MANIFEST)).unwrap()).unwrap();
    assert_eq!(Path::new(m["roots"]["claude"].as_str().unwrap()), claude);
    put(&codex.join("agents/reviewer.toml"), "edit");
    assert!(String::from_utf8(f.run(&["doctor"]).stdout)
        .unwrap()
        .contains("changed: .codex/agents/reviewer.toml"));
    f.leftovers(&["uninstall"]);
    assert!(!codex.join("AGENTS.md").exists() && !claude.join("CLAUDE.md").exists());
    assert_eq!(
        fs::read(codex.join("agents/reviewer.toml")).unwrap(),
        b"edit"
    );
}

#[test]
fn fence_examples_survive_and_ambiguous_live_markers_fail() {
    for fence in ["\x60\x60\x60", "~~~"] {
        let f = Fixture::new();
        let example = format!("{fence}md\n<!-- wf:begin -->\nexample\n<!-- wf:end -->\n{fence}\n");
        put(&f.h(RULE), &example);
        f.ok(INSTALL);
        assert!(fs::read(f.h(RULE)).unwrap().starts_with(example.as_bytes()));
        f.ok(&["uninstall"]);
        assert_eq!(fs::read(f.h(RULE)).unwrap(), example.as_bytes());
    }
    let begin = "<!-- wf:begin -->";
    let end = "<!-- wf:end -->";
    for markers in [
        vec![begin, end, begin, end],
        vec![begin, begin, end],
        vec![end, begin],
    ] {
        let f = Fixture::new();
        put(&f.h(RULE), markers.join("\n"));
        assert!(error(f.run(INSTALL)).contains("marker"));
        assert!(!f.h(AGENT).exists());
    }
}

#[test]
fn malformed_rule_uninstall_processes_other_entries_and_retains_failed_entry() {
    let f = Fixture::new();
    f.ok(INSTALL);
    put(&f.h(RULE), "<!-- wf:begin -->\nbroken");
    assert!(String::from_utf8_lossy(&f.leftovers(&["uninstall"]).stderr).contains("marker"));
    assert!(!f.h(AGENT).exists() && !f.h(".codex/AGENTS.md").exists());
    let m: Value = serde_json::from_slice(&fs::read(f.h(MANIFEST)).unwrap()).unwrap();
    assert_eq!(m["entries"].as_object().unwrap().len(), 1);
    assert!(m["entries"].get(RULE).is_some());
}

#[test]
fn doctor_ignores_outside_rule_edits() {
    let f = Fixture::new();
    f.ok(INSTALL);
    let bytes = fs::read(f.h(RULE)).unwrap();
    put(&f.h(RULE), [b"user note\n".as_slice(), &bytes].concat());
    assert!(!String::from_utf8(f.run(&["doctor"]).stdout)
        .unwrap()
        .contains("changed:"));
    edit_block(&f);
    assert!(String::from_utf8(f.run(&["doctor"]).stdout)
        .unwrap()
        .contains("changed:"));
}
#[test]
fn standalone_preset_is_tracked_and_uninstalled() {
    let f = Fixture::new();
    f.ok(&["preset", "use", "lite"]);
    assert!(fs::read_to_string(f.h(MANIFEST))
        .unwrap()
        .contains(".wf/panel/preset.json"));
    f.ok(&["uninstall", "--target", "both"]);
    assert!(!f.h(".wf/panel/preset.json").exists());
}

#[test]
fn plain_install_shares_existing_panel_state_with_the_second_target() {
    let f = Fixture::new();
    f.ok(&["install", "--target", "claude", "--preset", "lite"]);
    let panel = f.h(".wf/panel/preset.json");
    put(&panel, "edited");
    f.ok(&["install", "--target", "codex"]);
    f.ok(&["uninstall", "--target", "claude"]);
    assert_eq!(fs::read(&panel).unwrap(), b"edited");
    f.leftovers(&["uninstall", "--target", "codex"]);
    assert_eq!(fs::read(panel).unwrap(), b"edited");
}

#[test]
fn both_targets_install_the_preset_catalog_until_the_last_uninstall() {
    let f = Fixture::new();
    let catalog = snapshot(&f.r("core/presets"));
    assert!(catalog.contains_key(Path::new("models.toml")));
    for target in ["codex", "claude"] {
        f.ok(&["install", "--target", target]);
        assert_eq!(snapshot(&f.h(".wf/presets")), catalog);
    }
    f.ok(&["uninstall", "--target", "codex"]);
    assert_eq!(snapshot(&f.h(".wf/presets")), catalog);
    f.ok(&["uninstall", "--target", "claude"]);
    assert!(!f.h(".wf/presets").exists());
}

#[test]
fn panel_edits_survive_plain_install_and_only_created_state_is_removed() {
    for preexisting in [false, true] {
        let f = Fixture::new();
        let panel = f.h(".wf/panel/preset.json");
        if preexisting {
            put(&panel, "original");
        }
        let install = ["install", "--target", "both", "--preset", "full"];
        f.ok(&install);
        put(&panel, "settings page edit");
        f.ok(INSTALL);
        assert_eq!(fs::read(&panel).unwrap(), b"settings page edit");
        f.ok(&install);
        let resolved: Value = serde_json::from_slice(&fs::read(&panel).unwrap()).unwrap();
        assert_eq!(resolved["name"], "full");
        put(&panel, "latest panel edit");
        f.leftovers(&["uninstall"]);
        assert_eq!(fs::read(&panel).unwrap(), b"latest panel edit");
    }
}

#[test]
fn unsupported_versions_fail_before_parsing_entries() {
    let f = Fixture::new();
    for (version, message) in [
        (1, "unsupported manifest version 1"),
        (5, "manifest version 5 requires a newer wf"),
    ] {
        put(&f.h(MANIFEST), format!(r#"{{"version":{version}}}"#));
        assert!(error(f.run(INSTALL)).contains(message));
        assert!(!f.h(AGENT).exists());
    }
}

#[test]
fn v3_manifest_migrates_without_designating_an_existing_claude_root() {
    let f = Fixture::new();
    f.ok(INSTALL);
    let path = f.h(MANIFEST);
    let mut legacy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    legacy["version"] = 3.into();
    put(&path, legacy.to_string());
    f.ok(INSTALL);
    let migrated: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(migrated["version"], 4);
    assert_eq!(migrated["roots"], legacy["roots"]);
    assert_eq!(migrated["entries"], legacy["entries"]);
    assert!(migrated.get("t3_claude_profile").is_none());
}

#[test]
fn reinstall_refuses_root_changes_and_missing_managed_files() {
    let f = Fixture::new();
    f.ok(INSTALL);
    let other = f.h("other");
    assert!(error(f.run_with(INSTALL, &[("CLAUDE_CONFIG_DIR", &other)])).contains("root changed"));
    assert!(!other.exists());
    let installed = fs::read(f.h(AGENT)).unwrap();
    fs::remove_file(f.h(AGENT)).unwrap();
    assert!(error(f.run(INSTALL)).contains("missing"));
    assert!(!f.h(AGENT).exists());
    f.ok(&["install", "--target", "both", "--force"]);
    assert_eq!(fs::read(f.h(AGENT)).unwrap(), installed);
}

#[test]
fn missing_original_owner_reports_missing_and_force_restores_over_edits() {
    let f = Fixture::new();
    put(&f.h(AGENT), "original");
    f.ok(&["install", "--target", "both", "--force"]);
    fs::remove_file(f.h(AGENT)).unwrap();
    assert!(String::from_utf8_lossy(&f.leftovers(&["uninstall"]).stderr)
        .contains("missing file with original backup"));
    put(&f.h(AGENT), "edited");
    assert!(String::from_utf8_lossy(&f.leftovers(&["uninstall"]).stderr)
        .contains("modified file with original backup"));
    f.ok(&["uninstall", "--force"]);
    assert_eq!(fs::read(f.h(AGENT)).unwrap(), b"original");
    assert!(f.backups(AGENT).contains(&b"edited".to_vec()));
}

#[test]
fn backups_prune_keeps_newest_five_and_all_references() {
    let f = Fixture::new();
    put(&f.h(AGENT), "original");
    f.ok(&["install", "--target", "both", "--force"]);
    let root = f.h(".wf/backups");
    let manifest: Value =
        serde_json::from_slice(&fs::read(f.h(".wf/install-manifest.json")).unwrap()).unwrap();
    let original = manifest["entries"][AGENT]["replaced"][0]["path"]
        .as_str()
        .unwrap();
    let pinned = f
        .h(original)
        .ancestors()
        .find(|p| p.parent() == Some(&root))
        .unwrap()
        .to_owned();
    for i in 1..=7 {
        put(
            &root.join(format!("99999999999999999999-{i}/saved")),
            "edit",
        );
    }
    put(&root.join("personal/notes"), "notes");
    let output = String::from_utf8(f.ok(&["backups", "list"]).stdout).unwrap();
    let rows: Vec<_> = output.lines().collect();
    assert_eq!(rows.len(), 8);
    assert!(rows[0].ends_with("-7") && rows[7].ends_with("(referenced)"));
    f.ok(&["backups", "prune"]);
    assert!(!root.join("99999999999999999999-2").exists());
    assert!(root.join("99999999999999999999-3").exists() && pinned.exists());
    f.ok(&["backups", "prune", "--keep", "0"]);
    assert_eq!(
        fs::read_dir(&root)
            .unwrap()
            .filter(|p| p.as_ref().unwrap().file_type().unwrap().is_dir())
            .count(),
        2
    );
    assert!(root.join("personal/notes").exists());
    f.ok(&["uninstall"]);
    assert_eq!(fs::read(f.h(AGENT)).unwrap(), b"original");
    f.ok(&["backups", "prune", "--keep", "0"]);
    assert!(pinned.exists());
}

#[test]
fn purge_lists_and_preserves_forced_before_image() {
    let f = Fixture::new();
    f.ok(INSTALL);
    put(&f.h(AGENT), "user edit");
    f.ok(&["install", "--tool", "both", "--force"]);
    let backup_root = f.h(".wf").join("backups");
    let set = fs::read_dir(&backup_root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join(".wf-force-backup").is_file())
        .unwrap();
    let doctor = f.run(&["doctor"]);
    assert!(String::from_utf8(doctor.stdout)
        .unwrap()
        .contains(&set.display().to_string()));
    let ordinary = backup_root.join("1-0/ordinary");
    put(&ordinary, "old");
    for args in [
        &["uninstall", "--purge", "--dry-run"][..],
        &["uninstall", "--purge", "--yes"],
    ] {
        let report = String::from_utf8(f.ok(args).stdout).unwrap();
        assert!(report.contains(&set.display().to_string()) && report.contains("manually"));
        assert_eq!(fs::read(set.join(AGENT)).unwrap(), b"user edit");
        assert!(backup_root.join(".wf-installer-owner").is_file());
    }
    assert!(!ordinary.exists());
    assert!(!f.h(".wf/state").exists());
}

#[test]
fn forced_upgrade_without_user_edits_creates_only_ordinary_backups() {
    let f = Fixture::new();
    f.ok(INSTALL);
    put(&f.r("core/rules/10-end.md"), "upgrade\n");
    f.ok(&["install", "--tool", "both", "--force"]);
    let list = String::from_utf8(f.ok(&["backups", "list"]).stdout).unwrap();
    assert!(!list.is_empty() && !list.contains("force backup"), "{list}");
    f.ok(&["uninstall", "--purge", "--yes"]);
    assert!(!f.h(".wf/backups").exists());
}

#[test]
fn transactions_rotate_three_sets_and_release_owned_rollback_images() {
    let f = Fixture::new();
    put(&f.h(AGENT), "original");
    let first = f.ok(&["install", "--tool", "both", "--force", "--verbose"]);
    let verbose = String::from_utf8(first.stderr).unwrap();
    assert!(verbose.contains("backup: ") && verbose.contains("backed up "));
    // Force-replaced user data stays available across transactions that rotate ordinary backups.
    for (i, preset) in ["lite", "full", "standard", "lite"].into_iter().enumerate() {
        put(&f.r("core/rules/10-end.md"), format!("revision {i}\n"));
        f.ok(&["install", "--tool", "both", "--preset", preset]);
    }
    let list = || String::from_utf8(f.ok(&["backups", "list"]).stdout).unwrap();
    assert_eq!(list().lines().count(), 4);
    assert!(list().contains("force backup"));
    assert!(f.backups(AGENT).contains(&b"original".to_vec()));
    let uninstalled = f.ok(&["uninstall"]);
    let summary = String::from_utf8(uninstalled.stderr).unwrap();
    assert!(summary.contains("backed up ") && !summary.contains("backup: "));
    assert_eq!(list().lines().count(), 4);
    for set in fs::read_dir(f.h(".wf/backups")).unwrap() {
        let set = set.unwrap().path();
        assert!(!set.join("rollback").exists());
        assert!(!set.join(".wf/bin").exists());
        assert!(!set.join(".wf/bridge").exists());
    }
    assert_eq!(fs::read(f.h(AGENT)).unwrap(), b"original");
}

#[test]
fn uninstall_releases_archived_original_after_restoring_it() {
    let f = Fixture::new();
    let hooks = ".codex/hooks.json";
    put(&f.h(hooks), b"{ \"personal\": true }\n");
    f.ok(INSTALL);
    for i in 0..5 {
        put(&f.r("core/rules/10-end.md"), format!("changed {i}\n"));
        f.ok(INSTALL);
    }
    let archived = f.h(".wf/backups/originals");
    assert!(archived.is_dir());
    f.ok(&["uninstall"]);
    assert_eq!(fs::read(f.h(hooks)).unwrap(), b"{ \"personal\": true }\n");
    assert!(!archived.exists());
}

#[test]
fn partial_uninstall_warns_about_missing_original_for_retained_host() {
    let f = Fixture::new();
    put(&f.h(".codex/hooks.json"), b"{}");
    f.ok(INSTALL);
    let manifest = || {
        serde_json::from_slice::<Value>(&fs::read(f.h(".wf/install-manifest.json")).unwrap())
            .unwrap()
    };
    let original = manifest()["entries"][".codex/hooks.json"]["replaced"][0]["path"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::remove_file(f.h(&original)).unwrap();
    let root = f.h(".wf/backups");
    for i in 0..4 {
        put(
            &root.join(format!("99999999999999999999-{i}/file")),
            b"saved",
        );
    }
    let result = f.ok(&["uninstall", "--tool", "claude"]);
    assert!(String::from_utf8_lossy(&result.stderr)
        .contains("missing original backup for retained entry"));
    assert_eq!(
        manifest()["entries"][".codex/hooks.json"]["replaced"][0]["path"],
        original
    );
}

#[test]
fn tracked_scan_includes_index_and_unignored_files_only() {
    let f = Fixture::new();
    let scan = ["scan", "--tracked", "."];
    assert!(error(f.run(&scan)).contains("git ls-files"));
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(f.repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "-q"]);
    assert!(error(f.run_with(&scan, &[("PATH", f.home.path())])).contains("cannot run git"));
    let secret = format!("ghp_{}", "a".repeat(40));
    put(&f.r(".gitignore"), "*.ignored\n");
    put(&f.r("private.ignored"), &secret);
    f.ok(&scan);
    put(&f.r("indexed.ignored"), &secret);
    git(&["add", "-f", "indexed.ignored"]);
    put(&f.r("visible untracked"), &secret);
    let out = f.run(&scan);
    assert_eq!(out.status.code(), Some(1));
    let report = String::from_utf8(out.stdout).unwrap();
    assert!(report.contains("indexed.ignored") && report.contains("visible untracked"));
    assert!(!report.contains("private.ignored") && !report.contains(&secret));
    fs::remove_file(f.r("indexed.ignored")).unwrap();
    fs::remove_file(f.r("visible untracked")).unwrap();
    f.ok(&scan);
}

#[test]
fn scan_reports_nested_target_tokens_and_skipped_bytes_and_cleans_own_sources() {
    let f = Fixture::new();
    let mut values = vec![["", "home", "fixture", "file"].join("/")];
    for prefix in [
        "github_pat_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "xoxa-",
        "xoxb-",
        "xoxp-",
        "xoxr-",
        "xoxs-",
        "AIza",
    ] {
        values.push(format!("{prefix}{}", "a".repeat(35)));
    }
    put(&f.r("sub/target/tokens"), values.join("\n"));
    put(&f.r("target/ignored"), values.join("\n"));
    put(&f.r("bad-utf8"), [255]);
    put(&f.r("has-nul"), [0]);
    let out = f.run(&["scan", "."]);
    assert_eq!(out.status.code(), Some(1));
    let report = String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap();
    assert_eq!(
        report.lines().filter(|l| l.contains("tokens:")).count(),
        values.len()
    );
    assert!(!report.contains("ignored") && values.iter().all(|v| !report.contains(v)));
    for p in ["bad-utf8", "has-nul"] {
        assert!(report.contains(&format!("{p}: skipped-binary-or-non-utf8")));
    }
    copy_dir(
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap(),
        &f.r("crates"),
    );
    f.ok(&["scan", "crates"]);
}

#[test]
fn freeze_normalizes_keys_and_requires_opt_in_for_external_paths() {
    let f = Fixture::new();
    put(&f.r("sub/a"), "a");
    let abs = f.r("sub/a");
    f.ok(&["freeze", "./sub/a", abs.to_str().unwrap(), "--out", "m"]);
    let m: Value = serde_json::from_slice(&fs::read(f.r("m")).unwrap()).unwrap();
    assert_eq!(m.as_object().unwrap().len(), 1);
    assert!(m.get("sub/a").is_some());
    let external = f.h("outside");
    put(&external, "b");
    let p = external.to_str().unwrap();
    assert!(error(f.run(&["freeze", p, "--out", "m"])).contains("--absolute"));
    f.ok(&["freeze", "--absolute", p, "--out", "m"]);
    assert!(!f.run(&["freeze", "--check", "m"]).status.success());
    f.ok(&["freeze", "--absolute", "--check", "m"]);
}

#[test]
fn build_normalizes_text_assets_and_bom_uppercase_rules() {
    let f = Fixture::new();
    put(&f.r("core/rules/20-extra.MD"), "\u{feff}added\r\n");
    put(
        &f.r("core/modes/general/skills/example-skill/example.TXT"),
        "line\r\nnext\r",
    );
    f.ok(&["build"]);
    let rules = fs::read_to_string(f.r("dist/claude/CLAUDE.wf.md")).unwrap();
    assert!(rules.contains("added\n") && !rules.contains('\u{feff}'));
    assert_eq!(
        fs::read(f.r("dist/codex/skills/example-skill/example.TXT")).unwrap(),
        b"line\nnext\n"
    );
}

#[test]
fn rejects_unknown_preset_and_role_fields() {
    for (rel, field, args) in [
        (
            "core/presets/lite.toml",
            "\nreviewres = 1\n",
            &["preset", "use", "lite"][..],
        ),
        ("core/roles.toml", "\ninstrutions = 'bad'\n", &["build"]),
    ] {
        let f = Fixture::new();
        let p = f.r(rel);
        let mut text = fs::read_to_string(&p).unwrap();
        text.push_str(field);
        put(&p, text);
        assert!(error(f.run(args)).contains("unknown field"));
    }
}

#[test]
fn damaged_original_backup_prevents_restoration_and_preserves_ownership() {
    let f = Fixture::new();
    put(&f.h(AGENT), "original");
    let force_install = ["install", "--target", "claude", "--force"];
    f.ok(&force_install);
    put(&f.h(AGENT), "later edit");
    f.ok(&force_install);
    let m: Value = serde_json::from_slice(&fs::read(f.h(MANIFEST)).unwrap()).unwrap();
    let backups = m["entries"][AGENT]["replaced"].as_array().unwrap();
    assert_eq!(backups.len(), 2);
    let original = f.h(backups[0]["path"].as_str().unwrap());
    assert_eq!(
        fs::read(f.h(backups[1]["path"].as_str().unwrap())).unwrap(),
        b"later edit"
    );
    let installed = fs::read(f.h(AGENT)).unwrap();
    put(&original, "damaged");
    assert!(String::from_utf8_lossy(&f.leftovers(&["uninstall"]).stderr)
        .contains("backup hash mismatch"));
    assert_eq!(fs::read(f.h(AGENT)).unwrap(), installed);
    put(&original, "original");
    f.ok(&["uninstall"]);
    assert_eq!(fs::read(f.h(AGENT)).unwrap(), b"original");
}

#[test]
fn missing_block_is_backed_up_when_force_detaches_it() {
    let f = Fixture::new();
    f.ok(INSTALL);
    put(&f.h(RULE), "user replacement");
    assert!(String::from_utf8_lossy(&f.leftovers(&["uninstall"]).stderr).contains("--force"));
    let out = f.ok(&["uninstall", "--force"]);
    assert!(String::from_utf8(out.stderr).unwrap().contains("backups"));
    assert_eq!(fs::read(f.h(RULE)).unwrap(), b"user replacement");
    assert!(f.backups(RULE).contains(&b"user replacement".to_vec()));
}
