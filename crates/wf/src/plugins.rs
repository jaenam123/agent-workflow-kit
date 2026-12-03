use crate::{build, files};
use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::{collections::BTreeMap, fs, io::ErrorKind, path::Path};

const NAME: &str = "agent-workflow-kit";
const OWNER: &str = "agent-workflow-kit contributors";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const DESCRIPTION: &str = "General workflow rules and a skill for opening the worker panel.";
const CLAUDE: &str = "marketplace/claude/agent-workflow-kit";
const CODEX: &str = "marketplace/codex/agent-workflow-kit";
const ANTIGRAVITY: &str = "marketplace/antigravity/agent-workflow-kit";
const PACKAGES: [&str; 3] = [CLAUDE, CODEX, ANTIGRAVITY];
const CLAUDE_INDEX: &str = ".claude-plugin/marketplace.json";
const CODEX_INDEX: &str = ".agents/plugins/marketplace.json";
const PANEL: &str = "plugins/claude-worker-panel";

pub(crate) fn antigravity_manifest() -> serde_json::Value {
    json!({
        "name": NAME, "displayName": "Agent Workflow Kit", "description": DESCRIPTION,
        "version": VERSION, "author": {"name": OWNER}
    })
}

fn render(repo: &Path) -> Result<build::Tree> {
    let mut tree = build::Tree::new();
    for (path, bytes) in build::render(repo)? {
        let Some((host, rest)) = path.split_once('/') else {
            continue;
        };
        if rest.starts_with("skills/")
            || (host == "antigravity" && (rest.starts_with("agents/") || rest == "rules/AGENTS.md"))
        {
            tree.insert(format!("marketplace/{host}/{NAME}/{rest}"), bytes);
        }
    }
    let claude_plugin = json!({
        "name": NAME, "version": VERSION, "description": DESCRIPTION, "author": {"name": OWNER}
    });
    let codex_plugin = json!({
        "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
        "name": NAME, "version": VERSION, "description": DESCRIPTION,
        "extensions": {"com.openai": {"interface": {
            "displayName": "Agent Workflow Kit", "shortDescription": DESCRIPTION,
            "developerName": OWNER, "category": "Productivity"
        }}}
    });
    let claude_index = json!({
        "name": NAME, "owner": {"name": OWNER}, "version": VERSION,
        "description": "Workflow skills and the worker panel mod for Claude Code.",
        "plugins": [
            {"name": NAME, "source": format!("./{CLAUDE}"), "description": DESCRIPTION, "category": "productivity"},
            {"name": "worker-panel", "source": format!("./{PANEL}"),
             "description": "Side panel for per-session worker slots, traits and presets.",
             "category": "productivity"}
        ]
    });
    let codex_index = json!({
        "name": NAME, "interface": {"displayName": "Agent Workflow Kit"},
        "plugins": [{
            "name": NAME, "source": {"source": "local", "path": format!("./{CODEX}")},
            "policy": {"installation": "AVAILABLE", "authentication": "ON_INSTALL"},
            "category": "Productivity"
        }]
    });
    for (path, value) in [
        (
            format!("{CLAUDE}/.claude-plugin/plugin.json"),
            claude_plugin,
        ),
        (format!("{CODEX}/plugin.json"), codex_plugin),
        (format!("{ANTIGRAVITY}/plugin.json"), antigravity_manifest()),
        (CLAUDE_INDEX.into(), claude_index),
        (CODEX_INDEX.into(), codex_index),
    ] {
        tree.insert(path, files::json(&value)?);
    }
    Ok(tree)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Directory,
}

fn inventory(repo: &Path, key: &str, entries: &mut BTreeMap<String, Kind>) -> Result<()> {
    let path = files::under(repo, key)?;
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    if meta.is_dir() {
        entries.insert(key.into(), Kind::Directory);
        for child in files::children(&path)? {
            inventory(repo, &format!("{key}/{}", files::name(&child)?), entries)?;
        }
    } else {
        ensure!(meta.is_file(), "unsupported marketplace file: {key}");
        entries.insert(key.into(), Kind::File);
    }
    Ok(())
}

fn in_generated_subtree(key: &str) -> bool {
    PACKAGES.iter().any(|root| {
        let Ok(relative) = Path::new(key).strip_prefix(root) else {
            return false;
        };
        relative.starts_with("skills")
            || (*root == ANTIGRAVITY
                && (relative.starts_with("agents") || relative.starts_with("rules")))
    })
}

pub fn run(repo: &Path, check: bool) -> Result<u8> {
    let repo = std::env::current_dir()?.join(repo);
    for parent in repo.ancestors() {
        ensure!(
            !files::is_link(&fs::symlink_metadata(parent)?),
            "refusing linked repository path {}",
            parent.display()
        );
    }
    files::under(&repo, PANEL)?;
    let tree = render(&repo)?;
    let mut actual = BTreeMap::new();
    for root in PACKAGES {
        inventory(&repo, root, &mut actual)?;
    }
    for key in [CLAUDE_INDEX, CODEX_INDEX] {
        let path = files::under(&repo, key)?;
        if path.try_exists()? {
            ensure!(path.is_file(), "expected a marketplace file: {key}");
            actual.insert(key.into(), Kind::File);
        }
    }
    let mut expected = BTreeMap::new();
    for key in tree.keys() {
        expected.insert(key.clone(), Kind::File);
        if key.starts_with("marketplace/") {
            for dir in Path::new(key).ancestors().skip(1) {
                let dir = files::relative(dir)?;
                expected.insert(dir.clone(), Kind::Directory);
                if PACKAGES.contains(&dir.as_str()) {
                    break;
                }
            }
        }
    }
    let mut stale = Vec::new();
    for (key, kind) in &actual {
        if expected.get(key) != Some(kind) {
            println!("unexpected: {key}");
            ensure!(
                check || in_generated_subtree(key),
                "remove unexpected plugin content first: {key}"
            );
            stale.push((key, kind));
        }
    }
    let mut writes = Vec::new();
    for (key, bytes) in &tree {
        if actual.get(key) != Some(&Kind::File) {
            println!("missing: {key}");
        } else if fs::read(files::under(&repo, key)?)? != *bytes {
            println!("modified: {key}");
        } else {
            continue;
        }
        writes.push((key, bytes));
    }
    if check {
        return Ok(u8::from(!writes.is_empty() || !stale.is_empty()));
    }
    // Children sort after their parents. Remove them first for file/directory transitions.
    for (key, kind) in stale.into_iter().rev() {
        let path = files::under(&repo, key)?;
        match kind {
            Kind::Directory => fs::remove_dir(path),
            Kind::File => fs::remove_file(path),
        }
        .with_context(|| format!("removing {key}"))?;
    }
    // Publish manifests after package contents, then the marketplace indexes.
    writes.sort_by_key(|(key, _)| match key.as_str() {
        CLAUDE_INDEX | CODEX_INDEX => 2,
        path if path.ends_with("/plugin.json") => 1,
        _ => 0,
    });
    for (key, bytes) in writes {
        files::atomic_write(&files::under(&repo, key)?, bytes)?;
    }
    Ok(0)
}
