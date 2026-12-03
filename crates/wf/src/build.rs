use crate::{files, preset::Models};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

pub type Tree = BTreeMap<String, Vec<u8>>;
const TARGET_RULES: [(&str, &str); 3] = [
    ("claude", "CLAUDE.wf.md"),
    ("codex", "AGENTS.wf.md"),
    ("antigravity", "rules/AGENTS.md"),
];
pub(crate) const ANTIGRAVITY_RULES_LIMIT: usize = 24_000;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Term {
    Shared(String),
    Targets {
        claude: String,
        codex: String,
        antigravity: Option<String>,
    },
}
impl Term {
    fn get(&self, target: &str) -> &str {
        match self {
            Self::Shared(s) => s,
            Self::Targets { claude, .. } if target == "claude" => claude,
            Self::Targets {
                antigravity: Some(s),
                ..
            } if target == "antigravity" => s,
            Self::Targets { codex, .. } => codex,
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Role {
    id: String,
    description: String,
    instructions: String,
    model_alias: Option<Term>,
    effort: Option<String>,
    tools: Option<Vec<String>>,
    sandbox_mode: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    terms: BTreeMap<String, Term>,
    roles: Vec<Role>,
}

fn antigravity_role(role: &Role, description: &str, body: &str) -> Result<String> {
    let alias = role
        .model_alias
        .as_ref()
        .with_context(|| format!("missing model_alias for antigravity agent {}", role.id))?
        .get("antigravity");
    let model = match alias {
        "pro" | "high" | "opus" => "pro",
        "flash" | "mid" | "sonnet" | "low" | "haiku" => "flash",
        _ => bail!(
            "unknown antigravity model alias {alias} for agent {}",
            role.id
        ),
    };
    let search_web = if role.tools.iter().flatten().any(|t| t == "WebSearch") {
        "  - search_web\n"
    } else {
        ""
    };
    Ok(format!(
        "---\nname: {}\ndescription: {}\nmodel: {model}\nmainAgent: false\nsubagent: true\n\
         commandExecutionPolicy: sandbox\ntools:\n  - read_file\n{search_web}  - send_message\n---\n\n{}\n",
        role.id, serde_json::to_string(description)?, body.trim_end_matches('\n')
    ))
}

fn render_text(text: &str, target: &str, config: &Config) -> Result<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut rest = text.as_str();
    let mut out = String::new();
    while let Some((before, tail)) = rest.split_once("{{") {
        out.push_str(before);
        let (key, after) = tail.split_once("}}").context("unclosed placeholder")?;
        let value = config
            .terms
            .get(key.trim())
            .with_context(|| format!("unknown placeholder {{{{{key}}}}}"))?;
        out.push_str(&value.get(target).replace("\r\n", "\n").replace('\r', "\n"));
        rest = after;
    }
    out.push_str(rest);
    Ok(out)
}

fn directories(path: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut result = Vec::new();
    for p in files::children(path)? {
        let meta = fs::symlink_metadata(&p)?;
        ensure!(!files::is_link(&meta), "linked source {}", p.display());
        if meta.is_dir() {
            result.push(p);
        }
    }
    Ok(result)
}

// Kit skill templates declare name and description as top-level frontmatter fields.
fn check_skill_header(text: &str, skill: &str) -> Result<()> {
    let mut lines = text.lines();
    ensure!(
        lines.next() == Some("---"),
        "missing frontmatter for skill {skill}"
    );
    let mut name = None;
    let mut description = false;
    for line in lines {
        if line == "---" {
            ensure!(
                name == Some(skill),
                "skill {skill} frontmatter name must match its folder"
            );
            ensure!(description, "missing description for skill {skill}");
            return Ok(());
        }
        if let Some(value) = line.strip_prefix("name:") {
            ensure!(name.is_none(), "duplicate name for skill {skill}");
            let value = value.trim();
            name = Some(
                value
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                    .unwrap_or(value),
            );
        }
        if let Some(value) = line.strip_prefix("description:") {
            description = !matches!(value.trim(), "" | "\"\"" | "''");
        }
    }
    bail!("unclosed frontmatter for skill {skill}")
}

fn copy_skill(
    path: &Path,
    prefix: &str,
    skill_root: bool,
    target: &str,
    cfg: &Config,
    tree: &mut Tree,
) -> Result<()> {
    for p in files::children(path)? {
        let filename = files::name(&p)?;
        files::safe_part(filename)?;
        let output_name = if skill_root && filename.eq_ignore_ascii_case("SKILL.md") {
            "SKILL.md"
        } else {
            filename
        };
        let key = format!("{prefix}/{output_name}");
        let meta = fs::symlink_metadata(&p)?;
        ensure!(!files::is_link(&meta), "linked skill asset {}", p.display());
        if meta.is_dir() {
            copy_skill(&p, &key, false, target, cfg, tree)?;
        } else {
            ensure!(meta.is_file(), "unsupported skill asset {}", p.display());
            let bytes = if filename.to_ascii_lowercase().ends_with(".md") {
                let text = render_text(&fs::read_to_string(&p)?, target, cfg)?;
                if target == "antigravity" && skill_root && output_name == "SKILL.md" {
                    check_skill_header(&text, files::name(path)?)?;
                }
                text.into_bytes()
            } else {
                let raw = fs::read(&p)?;
                match std::str::from_utf8(&raw) {
                    Ok(s) if !raw.contains(&0) => {
                        s.replace("\r\n", "\n").replace('\r', "\n").into_bytes()
                    }
                    _ => raw,
                }
            };
            ensure!(
                tree.insert(key.clone(), bytes).is_none(),
                "duplicate skill asset: {key}"
            );
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct CodexRole<'a> {
    name: &'a str,
    description: String,
    developer_instructions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_reasoning_effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sandbox_mode: Option<&'a str>,
}

fn copy_mode_data(path: &Path, key: &str, tree: &mut Tree) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(!files::is_link(&meta), "linked mode data: {key}");
    if meta.is_dir() {
        for child in files::children(path)? {
            let name = files::name(&child)?;
            files::safe_part(name)?;
            copy_mode_data(&child, &format!("{key}/{name}"), tree)?;
        }
    } else {
        ensure!(meta.is_file(), "unsupported mode data: {key}");
        let bytes = fs::read(path)?;
        ensure!(
            !bytes.windows(2).any(|pair| pair == b"{{"),
            "placeholder in shared mode data: {key}"
        );
        tree.insert(key.to_owned(), bytes);
    }
    Ok(())
}

pub fn render(repo: &Path) -> Result<Tree> {
    let config: Config =
        toml::from_str(&fs::read_to_string(files::under(repo, "core/roles.toml")?)?)?;
    // Every per-host term needs an Antigravity value; an empty value is allowed
    // only where the other hosts also leave the term empty.
    for (key, term) in &config.terms {
        if let Term::Targets {
            claude,
            codex,
            antigravity,
        } = term
        {
            let empty_elsewhere = claude.is_empty() || codex.is_empty();
            ensure!(
                matches!(antigravity, Some(value) if empty_elsewhere || !value.trim().is_empty()),
                "missing antigravity value for term {key}"
            );
        }
    }
    let models = Models::load(repo)?;
    let rules_dir = files::under(repo, "core/rules")?;
    let mut rules = Vec::new();
    for p in files::children(&rules_dir)? {
        if p.extension().is_some_and(|s| s.eq_ignore_ascii_case("md")) {
            let p = files::under(&rules_dir, files::name(&p)?)?;
            rules.push(
                fs::read_to_string(&p)?
                    .trim_start_matches('\u{feff}')
                    .to_owned(),
            );
        }
    }
    let mut skills = BTreeMap::new();
    let mut tree = Tree::new();
    let presets = files::under(repo, "core/presets")?;
    for path in files::children(&presets)? {
        if path.extension().is_some_and(|ext| ext == "toml") {
            let name = files::name(&path)?;
            tree.insert(
                format!("shared/presets/{name}"),
                fs::read(files::under(&presets, name)?)?,
            );
        }
    }
    for mode in directories(&files::under(repo, "core/modes")?)? {
        let mode_name = files::name(&mode)?;
        files::safe_part(mode_name)?;
        for child in files::children(&mode)? {
            let name = files::name(&child)?;
            files::safe_part(name)?;
            if name != "skills" {
                copy_mode_data(
                    &child,
                    &format!("shared/modes/{mode_name}/{name}"),
                    &mut tree,
                )?;
            }
        }
        let skill_dir = files::under(&mode, "skills")?;
        if !skill_dir.try_exists()? {
            continue;
        }
        for p in directories(&skill_dir)? {
            let skill = files::name(&p)?.to_owned();
            files::safe_part(&skill)?;
            ensure!(
                files::children(&p)?.iter().any(|file| file
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("SKILL.md"))
                    && file.is_file()),
                "missing SKILL.md for {skill}"
            );
            ensure!(
                skills.insert(skill.to_ascii_lowercase(), p).is_none(),
                "duplicate skill name: {skill}"
            );
        }
    }
    for (target, top) in TARGET_RULES {
        let header_path = files::under(repo, &format!("adapters/{target}/rules-header.md"))?;
        let mut fragments = Vec::new();
        if let Some(header) = files::read(&header_path)? {
            fragments.push(String::from_utf8(header)?);
        }
        fragments.extend_from_slice(&rules);
        let rendered = render_text(&fragments.join("\n"), target, &config)?.into_bytes();
        ensure!(
            target != "antigravity" || rendered.len() <= ANTIGRAVITY_RULES_LIMIT,
            "{target}/{top} is {} bytes and exceeds the {ANTIGRAVITY_RULES_LIMIT}-byte limit",
            rendered.len()
        );
        tree.insert(format!("{target}/{top}"), rendered);
        let mut ids = BTreeSet::new();
        for role in &config.roles {
            files::safe_part(&role.id)?;
            ensure!(
                ids.insert(role.id.to_ascii_lowercase()),
                "duplicate role id {}",
                role.id
            );
            let name = role.id.as_str();
            let description = render_text(&role.description, target, &config)?;
            let body = render_text(&role.instructions, target, &config)?;
            if target == "antigravity" {
                tree.insert(
                    format!("{target}/agents/{name}.md"),
                    antigravity_role(role, &description, &body)?.into_bytes(),
                );
                continue;
            }
            let model = role
                .model_alias
                .as_ref()
                .map(|a| {
                    models.id(
                        if target == "claude" { "claude" } else { "gpt" },
                        a.get(target),
                    )
                })
                .transpose()?;
            let (ext, text) = if target == "claude" {
                let mut text = format!(
                    "---\nname: {}\ndescription: {}\n",
                    serde_json::to_string(name)?,
                    serde_json::to_string(&description)?
                );
                if let Some(m) = model {
                    text.push_str(&format!("model: {}\n", serde_json::to_string(&m)?));
                }
                if let Some(effort) = &role.effort {
                    text.push_str(&format!("effort: {}\n", serde_json::to_string(effort)?));
                }
                if let Some(tools) = &role.tools {
                    let list = tools.join(", ");
                    let yaml = if !list.is_empty()
                        && list
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b',' | b' '))
                    {
                        list
                    } else {
                        serde_json::to_string(&list)?
                    };
                    text.push_str(&format!("tools: {yaml}\n"));
                }
                text.push_str(&format!("---\n\n{}\n", body.trim_end_matches('\n')));
                ("md", text)
            } else {
                (
                    "toml",
                    toml::to_string(&CodexRole {
                        name,
                        description,
                        developer_instructions: body,
                        model,
                        model_reasoning_effort: role.effort.as_deref(),
                        sandbox_mode: role.sandbox_mode.as_deref(),
                    })?,
                )
            };
            tree.insert(
                format!("{target}/agents/{}.{ext}", role.id),
                text.into_bytes(),
            );
        }
        for p in skills.values() {
            copy_skill(
                p,
                &format!("{target}/skills/{}", files::name(p)?),
                true,
                target,
                &config,
                &mut tree,
            )?;
        }
    }
    let mut normalized = BTreeMap::new();
    for path in tree.keys() {
        let mut parent = Some(Path::new(path));
        while let Some(p) = parent.filter(|p| !p.as_os_str().is_empty()) {
            let key = files::relative(p)?;
            if normalized
                .insert(key.to_ascii_lowercase(), key.clone())
                .is_some_and(|s| s != key)
            {
                bail!("case-insensitive output collision: {key}");
            }
            parent = p.parent();
        }
    }
    Ok(tree)
}

// Older build indexes tracked files only. Their now-empty directories can
// still be present even after the last file was retired in an earlier build.
fn prune_empty_dirs(dir: &Path) -> Result<()> {
    for child in files::children(dir)? {
        let meta = fs::symlink_metadata(&child)?;
        if meta.is_dir() && !files::is_link(&meta) {
            prune_empty_dirs(&child)?;
        }
    }
    remove_empty_dir(dir)
}

fn remove_empty_dir(dir: &Path) -> Result<()> {
    if fs::read_dir(dir)?.next().transpose()?.is_some() {
        return Ok(());
    }
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn command_hook(host: &str, harness: &str, subcommand: &str) -> serde_json::Value {
    if host == "claude" {
        return serde_json::json!({"type": "command", "command": harness, "args": ["hook", subcommand]});
    }
    let args = format!("hook {subcommand} --host codex");
    let posix = harness.replace('\'', "'\\''");
    // Windows PowerShell also treats typographic single quotes as delimiters.
    let mut windows = String::new();
    for c in harness.chars() {
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            windows.push('\'');
        }
        windows.push(c);
    }
    serde_json::json!({
        "type": "command",
        "command": format!("'{posix}' {args}"),
        "commandWindows": format!("& '{windows}' {args}"),
    })
}

fn registration_snippets() -> Result<Tree> {
    let mut snippets = Tree::new();
    for (target, file) in [("claude", "settings.json"), ("codex", "hooks.json")] {
        let mut hooks = serde_json::Map::new();
        for (event, subcommand) in [
            ("SessionStart", "session-start"),
            ("UserPromptSubmit", "prompt"),
            ("Stop", "stop"),
        ] {
            let hook = command_hook(target, "wf-harness.exe", subcommand);
            hooks.insert(event.into(), serde_json::json!([{"hooks": [hook]}]));
        }
        snippets.insert(
            format!("{target}/{file}"),
            files::json(&serde_json::json!({"hooks": hooks}))?,
        );
    }
    // Replace <WF_HOME> with the destination's absolute workflow home before use.
    let mut hooks = serde_json::Map::new();
    for (event, subcommand) in [
        ("SessionStart", "session-start"),
        ("PreInvocation", "prompt"),
        ("Stop", "stop"),
    ] {
        hooks.insert(event.into(), serde_json::json!([{
            "type": "command", "command": format!("wf-harness.exe hook {subcommand} --host antigravity"), "timeout": 30
        }]));
    }
    snippets.insert(
        "antigravity/hooks.json".into(),
        files::json(&serde_json::json!({"agent-workflow-kit": hooks}))?,
    );
    snippets.insert(
        "antigravity/mcp_config.json".into(),
        files::json(&serde_json::json!({"mcpServers": {"pipeline_workers": {
            "command": "node", "args": ["<WF_HOME>/bridge/src/server.mjs"], "env": {"WF_HOME": "<WF_HOME>"}
        }}}))?,
    );
    snippets.insert(
        "codex/config.toml".into(),
        b"[mcp_servers.pipeline_workers]\ncommand = \"node\"\nargs = [\"<WF_HOME>/bridge/src/server.mjs\"]\nenv_vars = [\"WF_HOME\"]\n".to_vec(),
    );
    snippets.insert(
        "claude/mcp-add.txt".into(),
        br#"# Replace <WF_HOME> with the absolute workflow home before running.
claude mcp add --scope user pipeline_workers -- node "<WF_HOME>\bridge\src\server.mjs"
# For a custom home, use this command instead (replace both placeholders):
# claude mcp add -e "WF_HOME=<WF_HOME>" --scope user pipeline_workers -- node "<WF_HOME>\bridge\src\server.mjs"
"#.to_vec(),
    );
    Ok(snippets)
}

// The index lets rebuilds retire generated files without clearing an arbitrary --out.
pub fn write(out: &Path, tree: &Tree) -> Result<()> {
    let snippets = registration_snippets()?;
    let index = files::under(out, ".wf-build.json")?;
    let previous: BTreeMap<String, String> = files::read(&index)?
        .map(|b| serde_json::from_slice(&b))
        .transpose()?
        .unwrap_or_default();
    let mut obsolete = Vec::new();
    for (key, digest) in &previous {
        if tree.contains_key(key) || snippets.contains_key(key) {
            continue;
        }
        ensure!(
            key.split_once('/')
                .is_some_and(|(prefix, _)| TARGET_RULES.iter().any(|(host, _)| prefix == *host))
                || key.starts_with("shared/modes/")
                || key.starts_with("shared/presets/"),
            "invalid build index"
        );
        let p = files::under(out, key)?;
        if let Some(data) = files::read(&p)? {
            ensure!(
                files::hash(&data) == *digest,
                "obsolete generated file has edits: {key}"
            );
            obsolete.push(p);
        }
    }
    for p in obsolete {
        fs::remove_file(p)?;
    }
    if !previous.is_empty() {
        for (host, _) in TARGET_RULES {
            for subtree in ["skills", "agents"] {
                let dir = files::under(out, &format!("{host}/{subtree}"))?;
                if dir.is_dir() {
                    prune_empty_dirs(&dir)?;
                }
            }
        }
        for prefix in ["antigravity/rules", "shared/modes", "shared/presets"] {
            let dir = files::under(out, prefix)?;
            if dir.is_dir() {
                prune_empty_dirs(&dir)?;
            }
        }
        for prefix in TARGET_RULES
            .map(|(host, _)| host)
            .into_iter()
            .chain(["shared"])
        {
            let dir = files::under(out, prefix)?;
            if dir.is_dir() {
                remove_empty_dir(&dir)?;
            }
        }
    }
    let mut next = BTreeMap::new();
    for (key, data) in tree.iter().chain(&snippets) {
        let p = files::under(out, key)?;
        if files::read(&p)?.as_deref() != Some(data) {
            files::atomic_write(&p, data)?;
        }
        next.insert(key.clone(), files::hash(data));
    }
    let bytes = files::json(&next)?;
    if files::read(&index)?.as_deref() != Some(&bytes) {
        files::atomic_write(&index, &bytes)?;
    }
    Ok(())
}
