use super::*;

pub(super) const BINS: &[&str] = &["wf-harness", "worker-panel-web", "wf"];
// Older installations retain ownership of these files until uninstall.
const LEGACY_BINS: &[&str] = &["gate-run", "judge-run", "share-sweep", "panel-drift"];
pub(super) const PLUGIN: &str = ".wf/plugins/claude-worker-panel";
pub(super) const MODULES: &str = ".wf/bridge/node_modules";
pub(super) const SERVER: &str = ".wf/bridge/src/server.mjs";

pub(super) fn binary(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

pub(super) fn allowed(key: &str, owner: &str) -> bool {
    BINS.iter()
        .chain(LEGACY_BINS)
        .any(|name| key == format!(".wf/bin/{}", binary(name)))
        || matches!(
            key,
            ".wf/bridge/package.json" | ".wf/bridge/package-lock.json" | ".wf/bridge/README.md"
        )
        || key.starts_with(".wf/bridge/src/")
        || key.starts_with(&format!("{MODULES}/"))
        || owner == "claude" && key.starts_with(&format!("{PLUGIN}/"))
}

pub(super) fn directory(key: &str) -> bool {
    matches!(key, ".wf/bin" | ".wf/bridge" | ".wf/plugins")
        || key == PLUGIN
        || key == ".wf/bridge/src"
        || key == MODULES
        || [
            ".wf/bridge/src/",
            ".wf/bridge/node_modules/",
            ".wf/plugins/claude-worker-panel/",
        ]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

fn collect(repo: &Path, rel: &str, tree: &mut build::Tree) -> Result<()> {
    let path = files::under(repo, rel)?;
    let meta = fs::metadata(&path).with_context(|| format!("reading source {rel}"))?;
    if meta.is_dir() {
        for child in files::children(&path)? {
            let name = files::name(&child)?;
            if !matches!(name, ".git" | "node_modules") {
                collect(repo, &format!("{rel}/{name}"), tree)?;
            }
        }
    } else {
        ensure!(meta.is_file(), "unsupported source {rel}");
        tree.insert(format!("runtime/{rel}"), fs::read(path)?);
    }
    Ok(())
}

pub(super) fn sources(repo: &Path, copy_panel: bool, tree: &mut build::Tree) -> Result<()> {
    for rel in [
        "bridge/src",
        "bridge/package.json",
        "bridge/package-lock.json",
        "bridge/README.md",
    ] {
        collect(repo, rel, tree)?;
    }
    ensure!(
        tree.contains_key("runtime/bridge/src/server.mjs"),
        "missing bridge/src/server.mjs"
    );
    if copy_panel {
        collect(repo, "plugins/claude-worker-panel", tree)?;
    }
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("missing executable directory")?;
    let mut missing = Vec::new();
    for &name in BINS {
        let file = binary(name);
        let path = if name == "wf" {
            exe.clone()
        } else {
            files::under(dir, &file)?
        };
        if let Some(bytes) = files::read(&path)? {
            tree.insert(format!("runtime/bin/{file}"), bytes);
        } else {
            missing.push(name);
        }
    }
    if !missing.is_empty() {
        eprintln!("warning: missing sibling binaries: {}", missing.join(", "));
    }
    Ok(())
}
