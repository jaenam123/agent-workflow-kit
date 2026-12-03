#[cfg(windows)]
mod acl;
pub mod backups;
pub use transaction::{abandon, recover};
mod antigravity;
mod codex;
mod compaction;
mod effects;
mod hooks;
mod privacy;
mod roots;
mod rules;
mod runtime;
mod shortcut;
mod t3_antigravity;
mod t3code;
mod transaction;
use crate::{build, files, preset, Target};
use anyhow::{ensure, Context, Result};
use roots::Roots;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
pub use t3_antigravity::locate as locate_t3_antigravity;
pub(crate) use t3code::{
    configured as t3_home, install_dir as t3_install_dir, EXE_NAMES as T3_EXE_NAMES,
};
use transaction::{check_pending, Change};

const MANIFEST: &str = ".wf/install-manifest.json";
const CLEAN_RECEIPT: &str = ".wf/clean-uninstall.json";
const MANIFEST_VERSION: u32 = 4;
const PANEL: &str = ".wf/panel/preset.json";
const MODES: &str = ".wf/modes/";
const PRESETS: &str = ".wf/presets/";

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Content {
    #[default]
    Files,
    Plugin,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Rules,
    Agent,
    Skill,
    ModeData,
    PresetDefinition,
    Preset,
    Runtime,
    Hooks,
    CodexMcp,
    PanelShortcut,
    T3Shortcut,
    T3Settings,
    AntigravityPlugin,
    AntigravityRegistration,
    T3AntigravityRules,
    T3AntigravitySkill,
}

#[derive(Serialize, Deserialize)]
struct Backup {
    path: String,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    privacy: Option<privacy::ClaudeOwnership>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compaction_added: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shortcut: Option<shortcut::Properties>,
    #[serde(default, skip_serializing_if = "hooks::Ownership::empty")]
    hooks: hooks::Ownership,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    block_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    replaced: Vec<Backup>,
    kind: Kind,
    targets: BTreeSet<String>,
    sha256: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    created: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    separator: bool,
}
#[derive(Serialize, Deserialize)]
struct Manifest {
    // Earlier manifests identify a Claude root but cannot attest that wf selected it for T3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    t3_claude_profile: Option<PathBuf>,
    #[serde(default)]
    content: BTreeMap<String, Content>,
    #[serde(default)]
    external: effects::Ownership,
    version: u32,
    roots: Roots,
    entries: BTreeMap<String, Entry>,
    #[serde(default)]
    directories: BTreeSet<String>,
}

fn rules_path(t: &str) -> &'static str {
    if t == "claude" {
        ".claude/CLAUDE.md"
    } else {
        ".codex/AGENTS.md"
    }
}
fn skills_dir(t: &str) -> &'static str {
    if t == "claude" {
        ".claude/skills/"
    } else {
        ".agents/skills/"
    }
}
fn skill_subpath(p: &str, t: &str) -> bool {
    p.strip_prefix(skills_dir(t))
        .is_some_and(|s| s.contains('/'))
}

impl Manifest {
    fn content_for(&self, host: &str) -> Content {
        self.content.get(host).copied().unwrap_or_default()
    }

    fn load(home: &Path) -> Result<Self> {
        let Some(bytes) = files::read(&files::under(home, MANIFEST)?)? else {
            let roots = Roots::configured(home)?;
            roots.validate(home)?;
            return Ok(Self {
                t3_claude_profile: None,
                content: BTreeMap::new(),
                version: MANIFEST_VERSION,
                external: Default::default(),
                roots,
                entries: BTreeMap::new(),
                directories: BTreeSet::new(),
            });
        };
        let mut manifest = Self::parse(home, &bytes)?;
        // Keep the original version when parsing journal images for hash verification.
        manifest.version = MANIFEST_VERSION;
        Ok(manifest)
    }

    fn parse(home: &Path, bytes: &[u8]) -> Result<Self> {
        #[derive(Deserialize)]
        struct Header {
            version: u32,
        }
        let Header { version } =
            serde_json::from_slice(bytes).context("corrupt install manifest")?;
        ensure!(
            version <= MANIFEST_VERSION,
            "manifest version {version} requires a newer wf"
        );
        ensure!(version >= 2, "unsupported manifest version {version}");
        let m: Self = serde_json::from_slice(bytes).context("corrupt install manifest")?;
        m.roots.validate(home)?;
        for (p, e) in &m.entries {
            for component in p.split('/') {
                files::safe_part(component)?;
            }
            ensure!(
                !e.targets.is_empty()
                    && e.sha256.len() == 64
                    && e.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid manifest entry"
            );
            for backup in &e.replaced {
                let suffix = backup
                    .path
                    .strip_prefix(".wf/backups/")
                    .and_then(|s| s.strip_prefix("originals/").unwrap_or(s).split_once('/'));
                ensure!(
                    suffix
                        .is_some_and(|(stamp, path)| files::safe_part(stamp).is_ok() && path == p),
                    "invalid original backup path"
                );
            }
            for t in &e.targets {
                ensure!(
                    matches!(
                        t.as_str(),
                        "claude" | "codex" | "antigravity" | t3_antigravity::HOST
                    ) || (t == "t3code" && matches!(e.kind, Kind::T3Settings | Kind::T3Shortcut)),
                    "invalid manifest target"
                );
                let valid = match e.kind {
                    Kind::T3Settings => {
                        t == "t3code" && p == t3code::KEY && m.roots.t3code.is_some()
                    }
                    Kind::Rules => matches!(t.as_str(), "claude" | "codex") && p == rules_path(t),
                    Kind::Runtime => runtime::allowed(p, t),
                    Kind::Hooks => {
                        (t == "claude" && p == ".claude/settings.json")
                            || (t == "codex" && p == ".codex/hooks.json")
                    }
                    Kind::CodexMcp => t == "codex" && p == ".codex/config.toml",
                    Kind::PanelShortcut => {
                        p == shortcut::PANEL.key
                            && (m.roots.programs.is_some() || m.roots.appdata.is_some())
                    }
                    Kind::T3Shortcut => {
                        t == "t3code" && p == shortcut::T3.key && m.roots.programs.is_some()
                    }
                    Kind::AntigravityPlugin => {
                        t == "antigravity"
                            && p.strip_prefix(antigravity::PLUGIN)
                                .and_then(|s| s.strip_prefix('/'))
                                .is_some_and(antigravity::plugin_file)
                    }
                    Kind::AntigravityRegistration => antigravity::Registration::for_key(p)
                        .is_ok_and(|r| {
                            r.host == t
                                && (r.host != t3_antigravity::HOST
                                    || m.roots.t3_antigravity.is_some())
                        }),
                    Kind::T3AntigravityRules | Kind::T3AntigravitySkill => {
                        t == t3_antigravity::HOST && t3_antigravity::valid(e.kind, p)
                    }
                    Kind::Skill => matches!(t.as_str(), "claude" | "codex") && skill_subpath(p, t),
                    Kind::ModeData => p.strip_prefix(MODES).is_some_and(|s| s.contains('/')),
                    Kind::Agent => {
                        matches!(t.as_str(), "claude" | "codex")
                            && p.strip_prefix(&format!(".{t}/agents/")).is_some_and(|s| {
                                !s.contains('/')
                                    && s.ends_with(if t == "claude" { ".md" } else { ".toml" })
                            })
                    }
                    Kind::Preset => p == PANEL,
                    Kind::PresetDefinition => p
                        .strip_prefix(PRESETS)
                        .is_some_and(|name| !name.contains('/') && name.ends_with(".toml")),
                };
                ensure!(valid, "invalid manifest destination {p}");
            }
        }
        for p in &m.directories {
            for component in p.split('/') {
                files::safe_part(component)?;
            }
            ensure!(owned_directory(p), "invalid owned directory");
        }
        m.validate_destinations(home)?;
        Ok(m)
    }
}

fn owned_directory(p: &str) -> bool {
    matches!(
        p,
        ".claude"
            | ".t3"
            | ".t3/userdata"
            | ".codex"
            | ".agents"
            | ".claude/agents"
            | ".codex/agents"
            | ".claude/skills"
            | ".agents/skills"
            | ".wf/modes"
            | ".wf/presets"
            | ".wf/panel"
            | ".gemini"
            | ".gemini/config"
            | ".gemini/config/plugins"
    ) || ["claude", "codex"]
        .iter()
        .any(|t| p.starts_with(skills_dir(t)))
        || p.starts_with(MODES)
        || antigravity::directory(p)
        || t3_antigravity::directory(p)
        || runtime::directory(p)
}

fn acquire_lock(home: &Path) -> Result<fs::File> {
    let path = files::under(home, ".wf/install.lock")?;
    fs::create_dir_all(path.parent().unwrap())?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock()
        .context("cannot acquire .wf/install.lock (another operation may be running)")?;
    Ok(file)
}

fn backup_dir(home: &Path) -> Result<PathBuf> {
    let root = files::under(home, ".wf/backups")?;
    create_marked_dir(&root)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    for seq in 0.. {
        let path = root.join(format!("{stamp}-{seq}"));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!()
}
const OWNER_MARKER: &str = ".wf-installer-owner";
const OWNER_BYTES: &[u8] = b"agent-workflow-kit installer v1\n";

fn is_marked_dir(dir: &Path) -> Result<bool> {
    Ok(files::read(&files::under(dir, OWNER_MARKER)?)?.as_deref() == Some(OWNER_BYTES))
}

fn create_marked_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir.parent().context("missing directory parent")?)?;
    match fs::create_dir(dir) {
        Ok(()) => files::atomic_write(&dir.join(OWNER_MARKER), OWNER_BYTES),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        Err(e) => Err(e.into()),
    }
}

// Windows junctions carry FILE_ATTRIBUTE_REPARSE_POINT and may look like directories.
fn remove_tree(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if files::is_link(&meta) {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x10 != 0 {
                return Ok(fs::remove_dir(path)?);
            }
        }
        fs::remove_file(path)?;
    } else if meta.is_dir() {
        // std removes directory links without traversing them, including Windows junctions.
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}
fn replace(path: &Path, bytes: Option<&[u8]>) -> Result<()> {
    match bytes {
        Some(data) => files::atomic_write(path, data),
        None => Ok(fs::remove_file(path)?),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShortcutRequest {
    Keep,
    Disable,
    Enable,
    DefaultOn,
}

impl ShortcutRequest {
    #[cfg(windows)]
    fn enabled(self) -> Option<bool> {
        match self {
            Self::Keep => None,
            Self::Disable => Some(false),
            Self::Enable | Self::DefaultOn => Some(true),
        }
    }
}

pub struct Options<'a> {
    pub verbose: bool,
    pub content: Option<Content>,
    pub dry: bool,
    pub force: bool,
    pub chosen: Option<&'a str>,
    pub no_npm: bool,
    pub set_plugin_env: bool,
    pub panel_autostart: Option<bool>,
    pub panel_shortcut: ShortcutRequest,
    pub t3_shortcut: ShortcutRequest,
    /// Install both Antigravity targets even though Antigravity then loads the kit twice.
    pub allow_overlap: bool,
}
/// Refuse an existing skill directory that wf does not own, once per directory.
fn check_skill_root(
    home: &Path,
    m: &Manifest,
    checked: &mut BTreeSet<String>,
    root: String,
    force: bool,
) -> Result<()> {
    if checked.insert(root.clone()) {
        let owned = m.entries.keys().any(|p| p.starts_with(&format!("{root}/")));
        ensure!(
            force || owned || !m.roots.path(home, &root)?.try_exists()?,
            "unmanaged skill conflict: {root}; use --force"
        );
    }
    Ok(())
}
pub fn install(repo: &Path, home: &Path, target: Target, options: Options<'_>) -> Result<u8> {
    let Options {
        verbose,
        content,
        dry,
        force,
        chosen,
        no_npm,
        set_plugin_env,
        panel_autostart,
        panel_shortcut,
        t3_shortcut,
        allow_overlap,
    } = options;
    check_pending(home)?;
    let baseline = files::read(&files::under(home, MANIFEST)?)?;
    let mut m = Manifest::load(home)?;
    let designate_profile = matches!(target, Target::T3code)
        && std::env::var_os("CLAUDE_CONFIG_DIR").is_none_or(|v| v.is_empty());
    if designate_profile {
        let root = std::path::absolute(home)?.join(".claude-t3");
        ensure!(
            !m.entries.values().any(|entry| entry.kind != Kind::Preset && entry.targets.contains("claude"))
                || files::same_path(&m.roots.claude, &root),
            "another Claude root is installed; uninstall the recorded Claude target before switching to the T3 profile"
        );
        m.configure(home, &[])?;
        m.roots.claude = root;
        m.roots.validate(home)?;
    } else {
        m.configure(home, target.names())?;
    }
    if matches!(target, Target::T3code) {
        ensure!(
            privacy::separate(home, &m.roots)?,
            "T3 requires a separate CLAUDE_CONFIG_DIR such as ~/.claude-t3"
        );
    }
    #[cfg(windows)]
    acl::check(
        &m.roots.path(home, ".wf")?,
        acl::panel_requested([
            (panel_autostart, m.external.owns_autostart()),
            (
                panel_shortcut.enabled(),
                m.entries.contains_key(shortcut::PANEL.key),
            ),
            (
                t3_shortcut.enabled(),
                m.entries.contains_key(shortcut::T3.key),
            ),
        ]),
        force,
        dry,
    )?;
    for &host in target.names() {
        let mode = content.unwrap_or_else(|| m.content_for(host));
        ensure!(
            !matches!(host, "antigravity" | t3_antigravity::HOST) || mode == Content::Files,
            "Antigravity supports --content files only; remove --content plugin"
        );
        m.content.insert(host.into(), mode);
    }
    for host in ["antigravity", t3_antigravity::HOST] {
        if target.names().contains(&host) {
            t3_antigravity::check_overlap(&m, host, allow_overlap)?;
        }
    }
    let t3_antigravity = target.names().contains(&t3_antigravity::HOST);
    if t3_antigravity {
        t3_antigravity::configure(home, &mut m)?;
    }
    let mut tree = build::render(repo)?;
    let antigravity_harness = if target.names().contains(&"antigravity") {
        tree.insert(
            "antigravity/plugin.json".into(),
            files::json(&crate::plugins::antigravity_manifest())?,
        );
        Some(antigravity::hook_executable(home, &m.roots)?)
    } else if t3_antigravity {
        Some(antigravity::hook_executable(home, &m.roots)?)
    } else {
        None
    };
    let copy_panel =
        target.names().contains(&"claude") && m.content_for("claude") == Content::Files;
    runtime::sources(repo, copy_panel, &mut tree)?;
    let initial_panel = files::read(&m.roots.path(home, PANEL)?)?;
    let chosen = chosen.or_else(|| initial_panel.is_none().then_some("standard"));
    let panel = chosen.map(|name| preset::resolve(repo, name)).transpose()?;
    // A panel can contain arbitrary user edits. A plain reinstall preserves
    // both the selection and host values if it cannot read that selection.
    let selection = if let Some(bytes) = panel.as_deref() {
        Some(serde_json::from_slice(bytes)?)
    } else {
        initial_panel.as_deref().and_then(|bytes| {
            serde_json::from_slice(bytes)
                .map_err(|_| {
                    eprintln!(
                        "note: could not read active preset, preserving host compaction settings"
                    );
                })
                .ok()
        })
    };
    let mut plan = Vec::new();
    let mut checked = BTreeSet::new();
    let plugin_hosts: Vec<_> = target
        .names()
        .iter()
        .copied()
        .filter(|host| m.content_for(host) == Content::Plugin)
        .collect();
    let panel_prefix = format!("{}/", runtime::PLUGIN);
    for (key, entry) in std::mem::take(&mut m.entries) {
        let retire = plugin_hosts.iter().any(|host| {
            skill_subpath(&key, host) || (*host == "claude" && key.starts_with(&panel_prefix))
        });
        if retire {
            if let Some(left) = remove_entry(home, &m.roots, &key, &entry, force, &mut plan)
                .with_context(|| key.clone())?
            {
                eprintln!("warning: {left}");
            }
        } else {
            m.entries.insert(key, entry);
        }
    }
    for (key, source) in &tree {
        let (target_dir, relative) = key.split_once('/').context("missing build target")?;
        let owners = if target_dir == "runtime" && relative.starts_with("plugins/") {
            &["claude"][..]
        } else if matches!(target_dir, "shared" | "runtime") {
            target.names()
        } else if target.names().contains(&target_dir) {
            std::slice::from_ref(&target_dir)
        } else if target_dir == "antigravity" && t3_antigravity {
            &[t3_antigravity::HOST][..]
        } else {
            continue;
        };
        let (path, kind) = if target_dir == "runtime" {
            (format!(".wf/{relative}"), Kind::Runtime)
        } else if target_dir == "antigravity" && t3_antigravity {
            // Agents and plugin.json belong to the ~/.gemini/config plugin only.
            let Some((path, kind)) = t3_antigravity::destination(relative) else {
                continue;
            };
            if kind == Kind::T3AntigravityRules {
                ensure!(
                    source.len() <= build::ANTIGRAVITY_RULES_LIMIT,
                    "{key} is {} bytes and exceeds the {}-byte Antigravity rules limit",
                    source.len(),
                    build::ANTIGRAVITY_RULES_LIMIT
                );
            } else {
                let name = relative.split('/').nth(1).context("missing skill name")?;
                let root = format!("{}/{name}", t3_antigravity::SKILLS);
                check_skill_root(home, &m, &mut checked, root, force)?;
            }
            (path, kind)
        } else if target_dir == "antigravity" {
            ensure!(
                antigravity::plugin_file(relative),
                "unexpected plugin file: {key}"
            );
            (
                format!("{}/{relative}", antigravity::PLUGIN),
                Kind::AntigravityPlugin,
            )
        } else {
            match relative.split_once('/') {
                Some(("presets", file)) if target_dir == "shared" => {
                    (format!("{PRESETS}{file}"), Kind::PresetDefinition)
                }
                Some(("modes", file)) if target_dir == "shared" => {
                    (format!("{MODES}{file}"), Kind::ModeData)
                }
                Some(("skills", _)) if plugin_hosts.contains(&target_dir) => continue,
                Some(("skills", file)) => {
                    let prefix = skills_dir(target_dir);
                    let root = format!("{prefix}{}", file.split('/').next().unwrap());
                    check_skill_root(home, &m, &mut checked, root, force)?;
                    (format!("{prefix}{file}"), Kind::Skill)
                }
                Some(("agents", _)) => (format!(".{target_dir}/{relative}"), Kind::Agent),
                None => (rules_path(target_dir).into(), Kind::Rules),
                _ => anyhow::bail!("unexpected build output: {key}"),
            }
        };
        let before = files::read(&m.roots.path(home, &path)?)?;
        let prior = m.entries.remove(&path);
        let mut entry = prior.unwrap_or_else(|| Entry::new(kind));
        let managed = !entry.targets.is_empty();
        let mut save_original = false;
        let forced_conflict;
        let after = if kind == Kind::Rules {
            let (data, separator, digest, edited) = rules::render(
                before.as_deref().unwrap_or_default(),
                source,
                managed.then_some(&entry),
                force,
            )
            .with_context(|| path.clone())?;
            entry.separator = separator;
            entry.block_sha256 = Some(digest);
            forced_conflict = edited;
            if edited && before.as_ref() == Some(&data) {
                Change::snapshot(&mut plan, &path, data.clone());
            }
            entry.created = !edited
                && (if managed {
                    entry.created
                } else {
                    before.is_none()
                });
            data
        } else {
            save_original = entry.check_replacement(&path, before.as_deref(), force)?;
            forced_conflict = save_original;
            if !managed {
                entry.created = before.is_none();
            }
            source.clone()
        };
        entry.sha256 = files::hash(&after);
        entry.targets.extend(owners.iter().map(|s| s.to_string()));
        m.entries.insert(path.clone(), entry);
        Change::push_replacement(
            &mut plan,
            &path,
            before,
            Some(after),
            save_original,
            forced_conflict,
        );
    }
    if let Some(data) = panel {
        plan_preset(home, &mut m, &mut plan, data, target.names())?;
    } else if let Some(selection) = m.entries.get_mut(PANEL) {
        selection
            .targets
            .extend(target.names().iter().map(|s| s.to_string()));
    }
    for host in target.names() {
        if matches!(*host, "claude" | "codex") {
            hooks::install(repo, home, &mut m, host, &mut plan)?;
            if *host == "codex" {
                codex::install(repo, home, &mut m, &mut plan)?;
            }
        }
    }
    if let Some(harness) = antigravity_harness {
        let registrations = if t3_antigravity {
            &antigravity::T3_REGISTRATIONS
        } else {
            &antigravity::REGISTRATIONS
        };
        for registration in registrations {
            registration
                .install(repo, home, &harness, &mut m, &mut plan)
                .with_context(|| registration.key)?;
        }
    }
    let mut leftovers = if let Some(selection) = selection {
        compaction::plan(home, &mut m, &mut plan, target.names(), &selection)?
    } else {
        Vec::new()
    };
    if matches!(target, Target::T3code | Target::All) {
        if let Err(err) = t3code::install(home, &mut m, &mut plan, force, dry) {
            leftovers.push(format!("{err:#}"));
        }
    }
    let (mut actions, verified_modules) =
        effects::install(home, &mut m, target, no_npm, set_plugin_env, dry)?;
    if matches!(target, Target::T3code)
        || (matches!(target, Target::All) && m.entries.contains_key(t3code::KEY))
    {
        let profile_check =
            designate_profile.then(|| privacy::distinct_from_user_profile(home, &m.roots));
        match &profile_check {
            Some(Ok(true)) => {
                m.t3_claude_profile = Some(m.roots.claude.clone());
                privacy::plan_claude(home, &mut m, &mut plan, true, &mut leftovers)?;
            }
            Some(Ok(false)) => eprintln!("warning: refusing Claude privacy settings in the user CLAUDE_CONFIG_DIR"),
            Some(Err(_)) => eprintln!("warning: unreadable: cannot verify the user CLAUDE_CONFIG_DIR; skipping registry changes and Claude privacy settings"),
            None if matches!(target, Target::T3code) => eprintln!("warning: refusing Claude privacy settings in the process CLAUDE_CONFIG_DIR; run wf install --tool t3code with that variable unset to select ~/.claude-t3"),
            None => (),
        }
        if !matches!(profile_check, Some(Err(_))) {
            effects::plan_privacy(home, &mut m, &mut actions, &mut leftovers);
        }
    }
    if panel_autostart == Some(true) || panel_shortcut == ShortcutRequest::Enable {
        ensure!(cfg!(windows), "panel integration requires Windows");
        ensure!(
            m.entries.contains_key(".wf/bin/worker-panel-web.exe"),
            "worker-panel-web.exe is missing from the installation bundle"
        );
    }
    if let Some(enable) = panel_autostart {
        ensure!(cfg!(windows), "panel autostart requires Windows");
        effects::plan_autostart(home, &m, enable, dry, &mut actions)?;
    }
    for (spec, enable) in [
        (&shortcut::PANEL, panel_shortcut),
        (&shortcut::T3, t3_shortcut),
    ] {
        leftovers.extend(shortcut::plan(spec, home, &mut m, enable, dry, &mut plan)?);
    }
    let mut failures = Vec::new();
    let dirs = retired_directories(home, &mut m, &mut failures, |p| {
        plugin_hosts
            .iter()
            .any(|host| p.starts_with(skills_dir(host)))
            || (plugin_hosts.contains(&"claude")
                && (p == ".wf/plugins" || p == runtime::PLUGIN || p.starts_with(&panel_prefix)))
    });
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    m.validate_destinations(home)?;
    let _lock = if dry { None } else { Some(acquire_lock(home)?) };
    check_pending(home)?;
    ensure!(
        files::read(&files::under(home, MANIFEST)?)? == baseline,
        "manifest changed during planning; retry"
    );
    if !dry {
        let receipt = files::under(home, CLEAN_RECEIPT)?;
        if receipt.try_exists()? {
            fs::remove_file(receipt)?;
        }
    }
    transaction::with_effects(home, &mut m, plan, dry, &actions, verbose)?;
    if !dry {
        if verified_modules {
            effects::clean_displaced(home, &m.roots, None);
        }
        let state = m
            .roots
            .path(home, ".wf")
            .and_then(|p| files::under(&p, "state"));
        if let Err(e) =
            state.and_then(|p| create_marked_dir(&p).with_context(|| p.display().to_string()))
        {
            eprintln!("warning: could not mark installer state directory: {e:#}");
        }
    }
    remove_directories(dirs, dry, &mut failures);
    backups::auto_prune(home, &m, dry);
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    for message in &leftovers {
        eprintln!("warning: {message}");
    }
    Ok(if leftovers.is_empty() { 0 } else { 3 })
}

impl Entry {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            privacy: None,
            compaction_added: None,
            shortcut: None,
            hooks: Default::default(),
            targets: BTreeSet::new(),
            sha256: String::new(),
            created: false,
            separator: false,
            block_sha256: None,
            replaced: Vec::new(),
        }
    }
    fn check_replacement(&self, path: &str, before: Option<&[u8]>, force: bool) -> Result<bool> {
        let conflict = if self.targets.is_empty() {
            ensure!(
                before.is_none() || force,
                "unmanaged file conflict: {path}; use --force"
            );
            before.is_some()
        } else {
            let edited = before.is_none_or(|b| files::hash(b) != self.sha256);
            ensure!(
                !edited || force,
                "managed file changed or missing: {path}; use --force"
            );
            edited
        };
        Ok(conflict && before.is_some())
    }
    fn original(&self, home: &Path) -> Result<Option<Vec<u8>>> {
        self.replaced.first().map(|b| b.read(home)).transpose()
    }
}

impl Backup {
    fn read(&self, home: &Path) -> Result<Vec<u8>> {
        let bytes = fs::read(files::under(home, &self.path)?)
            .with_context(|| format!("reading original backup {}", self.path))?;
        ensure!(
            files::hash(&bytes) == self.sha256,
            "original backup hash mismatch: {}",
            self.path
        );
        Ok(bytes)
    }
}

#[derive(Debug)]
struct MissingHostFile(PathBuf);

impl std::fmt::Display for MissingHostFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "missing file with a recorded original: {}",
            self.0.display()
        )
    }
}

fn remove_entry(
    home: &Path,
    roots: &Roots,
    path: &str,
    entry: &Entry,
    force: bool,
    plan: &mut Vec<Change>,
) -> Result<Option<String>> {
    let destination = roots.path(home, path)?;
    let before = files::read(&destination)?;
    let mut forced_conflict = false;
    let mut leftovers = Vec::new();
    let after = if entry.kind == Kind::T3Settings {
        t3code::uninstall(home, roots, entry, before.as_deref())?
    } else if matches!(
        entry.kind,
        Kind::Hooks | Kind::CodexMcp | Kind::AntigravityRegistration
    ) {
        let Some(bytes) = before.as_deref() else {
            if !entry.replaced.is_empty() {
                return Err(anyhow::Error::msg(MissingHostFile(destination)));
            }
            eprintln!("warning: {path} already absent");
            if entry.privacy.as_ref().is_some_and(|p| !p.added.is_empty()) {
                return Ok(Some(format!(
                    "owned privacy settings already absent from {path}"
                )));
            }
            return Ok(entry
                .compaction_added
                .map(|_| format!("owned compaction setting already absent from {path}")));
        };
        if entry
            .replaced
            .first()
            .is_some_and(|original| files::hash(bytes) == original.sha256)
        {
            return Ok(None);
        }
        let mut owned = entry.compaction_added;
        let edited = compaction::edit(path, bytes, &mut owned, None, &mut leftovers)?;
        let bytes = edited.as_deref().unwrap_or(bytes);
        let privacy_edit = if let Some(mut ownership) = entry.privacy.clone() {
            privacy::edit_claude(bytes, &mut ownership, false, false, &mut leftovers)?
        } else {
            None
        };
        let bytes = privacy_edit.as_deref().unwrap_or(bytes);
        if entry.kind == Kind::Hooks {
            let destination = roots.path(home, path)?;
            hooks::uninstall(home, entry, bytes).with_context(|| {
                format!(
                    "{}: remove the edited or duplicate kit hook group and retry uninstall",
                    destination.display()
                )
            })?
        } else if entry.kind == Kind::AntigravityRegistration {
            antigravity::Registration::for_key(path)?.remove(home, entry, bytes)?
        } else {
            let text = std::str::from_utf8(bytes)?;
            let rest = match codex::remove(entry, text)? {
                Some(rest) => rest,
                None => {
                    eprintln!("warning: {path} managed block already absent");
                    if edited.is_none() {
                        return Ok(leftovers.pop());
                    }
                    text.to_owned()
                }
            };
            if !entry.replaced.is_empty() && rest.is_empty() {
                entry.original(home)?
            } else if entry.created && rest.is_empty() {
                None
            } else {
                if let Some(backup) = entry.replaced.first() {
                    eprintln!("warning: preserved additional config.toml content; pre-install original at {}", home.join(&backup.path).display());
                }
                Some(rest.into_bytes())
            }
        }
    } else if entry.kind == Kind::Rules {
        let bytes = before.as_deref().unwrap_or_default();
        let range = rules::block(bytes)?;
        let edited = !rules::matches(entry, bytes, range.as_ref());
        forced_conflict = force && edited;
        ensure!(
            force || !edited,
            "managed rules block changed or missing; use --force"
        );
        let Some(mut range) = range else {
            if let Some(bytes) = before {
                Change::snapshot(plan, path, bytes);
            }
            return Ok(None);
        };
        if entry.separator && range.start > 0 && bytes[range.start - 1] == b'\n' {
            range.start -= 1;
        }
        let mut new = bytes.to_vec();
        new.drain(range);
        if entry.created && !edited && new.is_empty() {
            None
        } else {
            Some(new)
        }
    } else if matches!(entry.kind, Kind::PanelShortcut | Kind::T3Shortcut) {
        if before.is_some()
            && shortcut::owned_properties(home, roots, &destination, entry)?.is_none()
        {
            return Ok(Some(format!(
                "keeping modified shortcut: {}",
                destination.display()
            )));
        }
        None
    } else if entry.kind == Kind::Preset {
        if before
            .as_deref()
            .is_some_and(|b| files::hash(b) != entry.sha256)
        {
            return Ok(Some(format!("keeping modified file: {path}")));
        }
        if before.is_none() || (!entry.created && entry.replaced.is_empty()) {
            return Ok(None);
        }
        entry.original(home)?
    } else {
        let edited = before
            .as_deref()
            .is_none_or(|b| files::hash(b) != entry.sha256);
        forced_conflict = force && edited;
        if !force && edited {
            if !entry.created && !entry.replaced.is_empty() {
                let state = if before.is_some() {
                    "keeping modified"
                } else {
                    "missing"
                };
                anyhow::bail!(
                    "{state} file with original backup; use --force to restore the original"
                );
            }
            if before.is_some() {
                return Ok(Some(format!("keeping modified file: {path}")));
            }
            return Ok(None);
        }
        if entry.created {
            None
        } else {
            entry.original(home)?
        }
    };
    Change::push_replacement(plan, path, before, after, false, forced_conflict);
    Ok((!leftovers.is_empty()).then(|| leftovers.join(", ")))
}

#[derive(Default)]
pub struct UninstallOptions {
    pub force: bool,
    pub dry: bool,
    pub verbose: bool,
    pub purge: bool,
    pub yes: bool,
}

pub fn uninstall(home: &Path, target: Target, options: UninstallOptions) -> Result<u8> {
    let UninstallOptions {
        force,
        dry,
        verbose,
        purge,
        yes,
    } = options;
    ensure!(!(purge && force), "--purge cannot be used with --force");
    check_pending(home)?;
    let manifest = files::under(home, MANIFEST)?;
    let receipt = files::under(home, CLEAN_RECEIPT)?;
    let had_manifest = manifest.try_exists()?;
    if !had_manifest && !(purge && receipt.try_exists()?) {
        if purge {
            ensure!(
                !files::under(home, ".wf/backups")?.try_exists()?,
                "purge refused: backups exist without a recorded clean uninstall"
            );
            println!("Purge skipped because there is no recorded clean uninstall.");
        }
        return Ok(0);
    }
    let lock = if dry { None } else { Some(acquire_lock(home)?) };
    check_pending(home)?;
    if !manifest.try_exists()? {
        if purge {
            let bytes = files::read(&receipt)?
                .context("purge refused: clean-uninstall receipt disappeared")?;
            let roots: Roots = serde_json::from_slice(&bytes)?;
            backups::check_receipt_age(home, &receipt)?;
            purge_state(home, &roots, &receipt, yes && !dry, lock)?;
        }
        return Ok(0);
    }
    ensure!(
        !purge || (had_manifest && !receipt.try_exists()?),
        "purge refused: an install manifest exists; retry uninstall without --purge"
    );
    if !dry && receipt.try_exists()? {
        fs::remove_file(&receipt)?;
    }
    let mut m = Manifest::load(home)?;
    for registration in antigravity::REGISTRATIONS
        .iter()
        .chain(&antigravity::T3_REGISTRATIONS)
    {
        if target.uninstall_names().contains(&registration.host)
            && m.entries.contains_key(registration.key)
        {
            if let Some(bytes) = files::read(&m.roots.path(home, registration.key)?)? {
                registration
                    .parse(&bytes)
                    .with_context(|| registration.key)?;
            }
        }
    }
    let mut failures = Vec::new();
    let mut plan = Vec::new();
    let mut restored = Vec::new();
    let mut missing_originals = Vec::new();
    if matches!(target, Target::T3code)
        && privacy::plan_claude(home, &mut m, &mut plan, false, &mut failures).is_err()
    {
        failures.push(
            "unreadable: cannot remove owned Claude privacy settings from settings.json".into(),
        );
    }
    let had_bridge = m.entries.contains_key(".wf/bridge/package.json");
    // T3-specific removal releases its shortcut. Removing the last runtime
    // owner must also release the link before its executable disappears.
    let removing_wf = m.entries.get(".wf/bin/wf.exe").is_some_and(|entry| {
        entry
            .targets
            .iter()
            .all(|t| target.uninstall_names().contains(&t.as_str()))
    });
    for (path, mut entry) in std::mem::take(&mut m.entries) {
        if !(entry.kind == Kind::T3Shortcut && removing_wf)
            && entry
                .targets
                .iter()
                .any(|t| !target.uninstall_names().contains(&t.as_str()))
        {
            entry
                .targets
                .retain(|t| !target.uninstall_names().contains(&t.as_str()));
            m.entries.insert(path, entry);
        } else {
            match remove_entry(home, &m.roots, &path, &entry, force, &mut plan) {
                Ok(Some(left)) => failures.push(left),
                Ok(None) => {
                    if let Some(b) = entry
                        .replaced
                        .first()
                        .filter(|b| b.path.starts_with(".wf/backups/originals/"))
                    {
                        restored.push(backups::BackupToRelease {
                            archive: b.path.clone(),
                            destination: m.roots.path(home, &path)?,
                            digest: b.sha256.clone(),
                        });
                    }
                }
                Err(e) => {
                    match e.downcast::<MissingHostFile>() {
                        Ok(missing) => missing_originals.push((path.clone(), missing.0)),
                        Err(e) => failures.push(format!("{path}: {e:#}")),
                    }
                    m.entries.insert(path, entry);
                }
            }
        }
    }
    for host in target.uninstall_names() {
        if !m.entries.values().any(|e| e.targets.contains(*host)) {
            m.content.remove(*host);
        }
    }
    if (target.uninstall_names().contains(&"t3code")
        || target.uninstall_names().contains(&"claude"))
        && !m
            .entries
            .get(".claude/settings.json")
            .is_some_and(|e| e.privacy.is_some())
    {
        m.t3_claude_profile = None;
    }
    let dirs = retired_directories(home, &mut m, &mut failures, |_| true);
    let actions = effects::uninstall(&mut m, target, &mut failures);
    transaction::uninstall(home, &mut m, plan, dry, &actions, &mut failures, verbose)?;
    // The transaction can move a retained backup into the originals archive.
    for (path, destination) in missing_originals {
        let backup = &m.entries[&path].replaced[0];
        failures.push(format!(
            "{path}: file is missing; restore {} to {} and rerun wf uninstall",
            home.join(&backup.path).display(),
            destination.display()
        ));
    }
    if !dry {
        if had_bridge && !m.entries.contains_key(".wf/bridge/package.json") {
            effects::clean_displaced(home, &m.roots, None);
        }
        for original in &restored {
            if let Err(e) = backups::release_restored(home, original) {
                eprintln!(
                    "warning: could not release restored original {}: {e:#}",
                    original.archive
                );
            }
        }
    }
    remove_directories(dirs, dry, &mut failures);
    let clean =
        failures.is_empty() && m.entries.is_empty() && (!m.external.owns_host_items() || dry);
    if clean && !dry {
        files::atomic_write(&receipt, &files::json(&m.roots)?)?;
    }
    backups::auto_prune(home, &m, dry);
    if failures.is_empty() {
        if purge && clean {
            purge_state(home, &m.roots, &receipt, yes && !dry, lock)?;
        } else if purge {
            println!("Purge skipped because installed items remain.");
        }
        return Ok(0);
    }
    eprintln!(
        "Uninstall {} with {} leftover(s):",
        if dry { "preview" } else { "completed" },
        failures.len()
    );
    for item in failures {
        eprintln!("warning: uninstall left {item}");
    }
    Ok(3)
}

fn purge_state(
    home: &Path,
    roots: &Roots,
    receipt: &Path,
    confirmed: bool,
    lock: Option<fs::File>,
) -> Result<()> {
    roots.validate(home)?;
    let configured = Roots::configured(home)?;
    ensure!(
        roots.claude == configured.claude && roots.codex == configured.codex && roots.workflow == configured.workflow,
        "purge receipt roots differ from the current configuration; use the original host roots and WF_HOME"
    );
    let runtime = roots.path(home, ".wf")?;
    let metadata = files::under(home, ".wf")?;
    if confirmed {
        effects::clean_displaced(home, roots, None);
    }
    let backups = files::under(&metadata, "backups")?;
    for dir in [runtime.join("state"), backups.clone()] {
        let meta = match fs::symlink_metadata(&dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if files::is_link(&meta) || !meta.is_dir() || !is_marked_dir(&dir)? {
            if dir == backups {
                backups::list_protected(home)?;
            }
            println!(
                "Keeping directory without installer ownership: {}",
                dir.display()
            );
            continue;
        }
        let marker = dir.join(OWNER_MARKER);
        let mut kept_backup = false;
        // Keep the marker and receipt available if a running client locks a child.
        for child in files::children(&dir)? {
            if child != marker {
                if dir == backups && backups::force_protected(&child)? {
                    backups::report_protected(&child);
                    kept_backup = true;
                } else if confirmed {
                    remove_tree(&child).with_context(|| {
                        format!(
                            "cannot purge {}; stop the bridge, harness and panel, then retry",
                            child.display()
                        )
                    })?;
                } else if dir == backups {
                    println!("would purge {}", child.display());
                }
            }
        }
        if kept_backup {
            continue;
        }
        if confirmed {
            fs::remove_file(&marker)?;
            if let Err(e) = fs::remove_dir(&dir) {
                files::atomic_write(&marker, OWNER_BYTES)?;
                return Err(e).with_context(|| {
                    format!(
                        "cannot remove {}; stop the bridge, harness and panel, then retry",
                        dir.display()
                    )
                });
            }
        } else {
            println!("would purge {}", dir.display());
        }
    }
    if confirmed {
        fs::remove_file(receipt)?;
        fs::remove_file(files::under(home, ".wf/install.lock")?)?;
    }
    drop(lock);
    let mut failures = Vec::new();
    remove_directories(
        BTreeSet::from([metadata, runtime]).into_iter().collect(),
        !confirmed,
        &mut failures,
    );
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    if !confirmed {
        println!("Use wf uninstall --purge --yes to confirm.");
    }
    Ok(())
}

fn retired_directories(
    home: &Path,
    m: &mut Manifest,
    failures: &mut Vec<String>,
    eligible: impl Fn(&str) -> bool,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for p in std::mem::take(&mut m.directories) {
        if eligible(&p)
            && !m
                .entries
                .keys()
                .any(|key| key.starts_with(&format!("{p}/")))
        {
            match m.roots.path(home, &p) {
                Ok(dir) => dirs.push(dir),
                Err(e) => failures.push(format!("{p}: {e:#}")),
            }
        } else {
            m.directories.insert(p);
        }
    }
    dirs
}

fn remove_directories(mut dirs: Vec<PathBuf>, dry: bool, failures: &mut Vec<String>) {
    dirs.sort_by_cached_key(|dir| dir.components().count());
    for dir in dirs.iter().rev() {
        if dry {
            println!("would remove empty directory {}", dir.display());
            continue;
        }
        match fs::remove_dir(dir) {
            Ok(()) => (),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) => (),
            Err(e) => failures.push(format!("{}: {e}", dir.display())),
        }
    }
}

fn plan_preset(
    home: &Path,
    m: &mut Manifest,
    plan: &mut Vec<Change>,
    data: Vec<u8>,
    owners: &[&str],
) -> Result<()> {
    let before = files::read(&m.roots.path(home, PANEL)?)?;
    let entry = m
        .entries
        .entry(PANEL.into())
        .or_insert_with(|| Entry::new(Kind::Preset));
    let save = entry.targets.is_empty() && before.is_some();
    if entry.targets.is_empty() {
        entry.created = before.is_none();
    }
    entry.targets.extend(owners.iter().map(|s| s.to_string()));
    entry.sha256 = files::hash(&data);
    Change::push(plan, PANEL, before, Some(data), save);
    Ok(())
}

pub fn select_preset(home: &Path, data: Vec<u8>) -> Result<u8> {
    let _lock = acquire_lock(home)?;
    check_pending(home)?;
    let mut m = Manifest::load(home)?;
    let mut plan = Vec::new();
    let owners = if m.entries.contains_key(PANEL) {
        &[][..]
    } else {
        Target::Both.names()
    };
    let selection = serde_json::from_slice(&data)?;
    plan_preset(home, &mut m, &mut plan, data, owners)?;
    let leftovers = compaction::plan(home, &mut m, &mut plan, Target::Both.names(), &selection)?;
    transaction::with_effects(home, &mut m, plan, false, &[], false)?;
    backups::auto_prune(home, &m, false);
    for message in &leftovers {
        eprintln!("warning: {message}");
    }
    Ok(if leftovers.is_empty() { 0 } else { 3 })
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let suffixes: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ".com"]
    } else {
        &[""]
    };
    for dir in std::env::split_paths(&path) {
        for suffix in suffixes {
            let candidate = dir.join(format!("{name}{suffix}"));
            if candidate.is_file() {
                return std::path::absolute(candidate).ok();
            }
        }
    }
    None
}

fn host_command(
    program: &Path,
    args: &[impl AsRef<str>],
    cwd: &Path,
    home: &Path,
    roots: &Roots,
) -> Result<Command> {
    if program
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        ensure!(
            !args
                .iter()
                .any(|arg| hooks::unsafe_shell_arg(arg.as_ref(), true)),
            "unsafe shell characters in argument to batch shim {}",
            program.display()
        );
    }
    let mut cmd = Command::new(program);
    cmd.args(args.iter().map(AsRef::as_ref))
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home);
    for (key, root) in [
        ("CLAUDE_CONFIG_DIR", &roots.claude),
        ("CODEX_HOME", &roots.codex),
    ] {
        if std::env::var_os(key).is_some()
            || (key == "CLAUDE_CONFIG_DIR" && files::same_path(root, &home.join(".claude-t3")))
        {
            cmd.env(key, root);
        }
    }
    Ok(cmd)
}

fn probe(program: &Path, args: &[&str], cwd: &Path, home: &Path, roots: &Roots) -> Option<String> {
    let out = host_command(program, args, cwd, home, roots)
        .ok()?
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let bytes = if out.stdout.is_empty() {
        &out.stderr
    } else {
        &out.stdout
    };
    Some(
        String::from_utf8_lossy(bytes)
            .lines()
            .next()
            .unwrap_or("present")
            .to_owned(),
    )
}

struct ProbeDirectory(PathBuf);
impl ProbeDirectory {
    fn new() -> Result<Self> {
        for seq in 0.. {
            let path = std::env::temp_dir().join(format!("wf-doctor-{}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!()
    }
}
impl Drop for ProbeDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

fn host_version(text: &str) -> Option<((u32, u32, u32), bool)> {
    // Claude prints "2.1.139 (Claude Code)", Codex prints "codex-cli 0.170.0".
    let token = text.split_whitespace().find(|s| {
        s.trim_start_matches('v')
            .starts_with(|c: char| c.is_ascii_digit())
    })?;
    let version = token.trim_start_matches('v').split('+').next()?;
    let (version, release) = version
        .split_once('-')
        .map_or((version, true), |(v, _)| (v, false));
    let mut parts = version.split('.');
    let triple = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some((triple, release))
}

fn doctor_markitdown(scratch: &Path, home: &Path, roots: &Roots) {
    const INSTALL: &str = r#"-m pip install "markitdown[pdf,docx,pptx]""#;
    // Optional converter dependencies imported by MarkItDown 0.1.8.
    const IMPORTS: &str = "import pdfminer.high_level, pdfplumber, mammoth, lxml.etree, pptx";
    let mut attempted = Vec::new();
    for name in ["python", "python3"] {
        let Some(path) = on_path(name) else { continue };
        let run = |args: &[&str]| probe(&path, args, scratch, home, roots);
        if run(&["-E", "-m", "markitdown", "--help"]).is_none() {
            attempted.push((name, path));
            continue;
        }
        let version = run(&[
            "-E",
            "-c",
            "from importlib.metadata import version; print(version('markitdown'))",
        ])
        .unwrap_or_else(|| "present (version unavailable)".into());
        println!("markitdown: {version} ({})", path.display());
        if run(&["-E", "-c", IMPORTS]).is_none() {
            println!(
                "warning: MarkItDown PDF/DOCX/PPTX imports failed for {}. Run: {name} {INSTALL}",
                path.display()
            );
        } else {
            println!("markitdown PDF/DOCX/PPTX imports: ok");
        }
        return;
    }
    if let Some((name, _)) = attempted.first() {
        let paths = attempted
            .iter()
            .map(|(_, p)| p.display().to_string())
            .collect::<Vec<_>>();
        println!(
            "markitdown: unavailable (probed {}). Run: {name} {INSTALL}",
            paths.join(", ")
        );
    } else {
        println!("markitdown: unavailable (python and python3 missing from PATH). Install Python, then run: python {INSTALL}");
    }
}

pub fn doctor(home: &Path) -> Result<u8> {
    if files::under(home, transaction::PENDING)?.try_exists()? {
        println!("{}", transaction::RECOVERY);
        return Ok(3);
    }
    backups::list_protected(home)?;
    let m = Manifest::load(home)?;
    let installed = |host: &str| {
        m.entries
            .values()
            .any(|e| e.kind != Kind::Preset && e.targets.contains(host))
    };
    let scratch = ProbeDirectory::new()?;
    let mut healthy = !m.entries.is_empty();
    let status = t3code::status(home, &m).unwrap_or("unreadable: cannot inspect T3 settings");
    println!("T3 layer: {status}");
    if m.entries.contains_key(t3code::KEY)
        || m.external.privacy_installed
        || m.entries
            .get(".claude/settings.json")
            .is_some_and(|e| e.privacy.is_some())
    {
        privacy::doctor(home, &m);
    }
    if m.entries.contains_key(t3code::KEY) {
        healthy &= status == "installed";
    }
    for name in ["claude", "codex", "node", "git"] {
        let status = on_path(name).map(|p| {
            probe(&p, &["--version"], &scratch.0, home, &m.roots)
                .unwrap_or_else(|| "present (version unavailable)".into())
        });
        println!("{name}: {}", status.as_deref().unwrap_or("unavailable"));
        if installed(name) {
            healthy &= status.is_some();
            let (minimum, tuple, feature) = match name {
                "claude" => ("2.1.139", (2, 1, 139), "exec-form hook args"),
                "codex" => ("0.170.0", (0, 170, 0), "commandWindows"),
                _ => unreachable!(),
            };
            let version = status.as_deref().and_then(host_version);
            if version.is_none_or(|v| v < (tuple, true)) {
                println!(
                    "warning: {name} requires {minimum} or later for {feature} (reported {})",
                    status.as_deref().unwrap_or("unavailable")
                );
            }
        }
        if name == "node" {
            let ok = status
                .as_deref()
                .and_then(|s| {
                    s.trim()
                        .trim_start_matches('v')
                        .split('.')
                        .next()?
                        .parse::<u32>()
                        .ok()
                })
                .is_some_and(|n| n >= 22);
            println!("node >= 22: {}", if ok { "ok" } else { "required" });
            healthy &= ok;
        }
    }
    doctor_markitdown(&scratch.0, home, &m.roots);
    if m.entries.is_empty() {
        println!("manifest: no installed entries");
    } else {
        println!("manifest: {} entries", m.entries.len());
    }
    let mut check = |label: &str, ok: bool| {
        println!("{label}: {}", if ok { "ok" } else { "missing or changed" });
        healthy &= ok;
    };
    for name in runtime::BINS {
        check(
            &format!("binary {name}"),
            m.roots
                .path(home, &format!(".wf/bin/{}", runtime::binary(name)))?
                .is_file(),
        );
    }
    check("bridge", m.roots.path(home, runtime::SERVER)?.is_file());
    let verified = effects::modules_verified(home, &m)?;
    check("bridge node_modules", verified);
    if !verified {
        let t3 = m.entries.contains_key(t3code::KEY);
        let target = match (
            installed("claude"),
            installed("codex"),
            installed("antigravity"),
            installed(t3_antigravity::HOST),
        ) {
            (true, false, false, false) if t3 => "t3code",
            (true, false, ..) => "claude",
            (false, true, ..) => "codex",
            (false, false, true, _) => "antigravity",
            (false, false, false, true) => t3_antigravity::HOST,
            (true, true, ..) if t3 => "all",
            _ => "both",
        };
        println!("Run wf install --tool {target} without --no-npm to repair bridge dependencies.");
    }
    check(
        "preset",
        files::read(&m.roots.path(home, PANEL)?)?.is_some_and(|b| {
            serde_json::from_slice::<serde_json::Value>(&b).is_ok_and(|v| v["name"].is_string())
        }),
    );
    for (host, key) in [
        ("claude", ".claude/settings.json"),
        ("codex", ".codex/hooks.json"),
    ] {
        if !installed(host) && !m.entries.is_empty() {
            continue;
        }
        let settings = m
            .roots
            .path(home, key)
            .and_then(|p| files::read(&p))
            .ok()
            .flatten()
            .and_then(|b| hooks::parse(&b).ok());
        let recorded = settings
            .as_ref()
            .zip(m.entries.get(key))
            .is_some_and(|(v, e)| hooks::healthy(v, e));
        let harness = m.roots.path(home, ".wf/bin/wf-harness.exe")?;
        let ownership = settings
            .as_ref()
            .zip(m.entries.get(key))
            .map(|(v, e)| hooks::check_owned(home, v, e))
            .transpose();
        if let Err(err) = ownership {
            println!("warning: {host}: owned hook modified: {err:#}");
        } else if recorded
            && !hooks::current(
                settings.as_ref().unwrap(),
                host,
                harness.to_str().context("non-UTF-8 harness path")?,
            )
        {
            println!("warning: {host}: legacy hook format; rerun wf install");
        } else {
            check(&format!("{host} hooks"), recorded);
        }
        if host == "claude" {
            let receipt =
                on_path(host).and_then(|p| effects::receipt(&p, home, &m.roots).ok().flatten());
            check(
                "claude MCP",
                receipt.is_some()
                    && m.external
                        .claude_registration
                        .as_ref()
                        .is_none_or(|r| receipt.as_ref().is_some_and(|current| current.matches(r))),
            );
            if m.content_for(host) == Content::Files {
                // CLAUDE_CODE_PLUGIN_DIRS serves Claude Code's own mod loader. A
                // private T3 profile opens the panel through $worker-panel instead.
                if m.t3_claude_profile
                    .as_ref()
                    .is_some_and(|p| files::same_path(p, &m.roots.claude))
                {
                    println!("Claude worker-panel environment: not used by T3 Code (skipped)");
                } else {
                    check(
                        "Claude worker-panel environment",
                        effects::plugin_enabled(
                            &m.roots.path(home, runtime::PLUGIN)?,
                            home,
                            &m.roots,
                        ),
                    );
                }
            }
        } else {
            let key = ".codex/config.toml";
            check(
                "codex MCP",
                files::read(&m.roots.path(home, key)?)?.is_some_and(|b| {
                    std::str::from_utf8(&b).is_ok_and(|s| {
                        m.entries
                            .get(key)
                            .is_some_and(|e| matches!(codex::remove(e, s), Ok(Some(_))))
                    })
                }),
            );
        }
    }
    if let Some(profile) = m.roots.t3_antigravity.as_ref() {
        if installed(t3_antigravity::HOST) {
            println!("T3 Antigravity profile: {}", profile.display());
        }
    }
    for reg in antigravity::REGISTRATIONS
        .iter()
        .chain(&antigravity::T3_REGISTRATIONS)
    {
        if installed(reg.host) {
            check(
                reg.key,
                files::read(&m.roots.path(home, reg.key)?)?.is_some_and(|bytes| {
                    m.entries
                        .get(reg.key)
                        .is_some_and(|e| reg.healthy(e, &bytes))
                }),
            );
        }
    }
    for (path, e) in &m.entries {
        if e.kind == Kind::T3Settings {
            continue;
        }
        if matches!(e.kind, Kind::PanelShortcut | Kind::T3Shortcut) {
            let dest = m.roots.path(home, path)?;
            let hint = if e.kind == Kind::T3Shortcut {
                "rerun install.ps1 -Tool t3 to recreate it or pass -NoT3Shortcut to release it"
            } else {
                "use --panel-shortcut to recreate it or --no-panel-shortcut to release it"
            };
            match dest.try_exists()? {
                false => println!("warning: missing shortcut {}; {hint}", dest.display()),
                true if shortcut::owned_properties(home, &m.roots, &dest, e)?.is_none() => {
                    println!("warning: modified shortcut {}", dest.display());
                    healthy = false;
                }
                _ => (),
            }
            continue;
        }
        match m.roots.path(home, path).and_then(|p| files::read(&p)) {
            Ok(Some(bytes)) if e.kind == Kind::Rules => {
                if !rules::block(&bytes).is_ok_and(|r| rules::matches(e, &bytes, r.as_ref())) {
                    println!("changed: {path}");
                    healthy = false;
                }
            }
            Ok(Some(bytes))
                if matches!(
                    e.kind,
                    Kind::Preset | Kind::Hooks | Kind::CodexMcp | Kind::AntigravityRegistration
                ) || files::hash(&bytes) == e.sha256 => {}
            other => {
                healthy = false;
                println!(
                    "{}: {path}",
                    match other {
                        Ok(None) => "missing",
                        Ok(Some(_)) => "changed",
                        Err(_) => "unreadable",
                    }
                );
            }
        }
    }
    Ok(u8::from(!healthy))
}
