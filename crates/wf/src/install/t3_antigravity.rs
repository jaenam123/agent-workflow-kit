//! `--tool t3-antigravity`: the kit for Antigravity started by T3 Code.
//!
//! T3 Code runs `agy acp` with a private `GEMINI_HOME` profile. On each launch it
//! links `~/.gemini/config/skills` into that profile and copies `~/.gemini/AGENTS.md`,
//! while hooks and MCP servers are read only from `<profile>/config`. This target
//! therefore writes whole wf-owned rules and skill files under `~/.gemini` and
//! registers hooks and MCP in the profile, whose path is recorded in the manifest.
use super::*;
use serde_json::Value;

pub(super) const HOST: &str = "t3-antigravity";
/// Manifest key prefix for the recorded T3 Antigravity profile (`roots.t3_antigravity`).
pub(super) const ROOT: &str = ".t3-antigravity";
pub(super) const RULES: &str = ".gemini/AGENTS.md";
pub(super) const SKILLS: &str = ".gemini/config/skills";
const DRIVER: &str = "antigravity";

/// T3 Code names a provider instance's profile directory after the SHA-256 of its id.
pub fn instance_dir(instance: &str) -> String {
    files::hash(instance.as_bytes())
}

pub struct Location {
    pub instance: String,
    pub profile: PathBuf,
}

/// Read-only: find the Antigravity profile from `<T3CODE_HOME>/userdata/settings.json`.
pub fn locate(home: &Path) -> Result<Location> {
    locate_in(&t3code::configured(home)?)
}

fn locate_in(root: &Path) -> Result<Location> {
    let settings = root.join("userdata").join("settings.json");
    let hint = "open an Antigravity thread in T3 Code once, then retry";
    let bytes = files::read(&settings)?
        .with_context(|| format!("T3 settings not found at {}; {hint}", settings.display()))?;
    let value = hooks::parse(&bytes)
        .with_context(|| format!("invalid T3 settings {}", settings.display()))?;
    // Instances switched off with "enabled": false are not started by T3.
    let ids: Vec<&String> = value
        .get("providerInstances")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, v)| {
            v.get("driver").and_then(Value::as_str) == Some(DRIVER)
                && v.get("enabled") != Some(&Value::Bool(false))
        })
        .map(|(id, _)| id)
        .collect();
    let instance = match ids.as_slice() {
        [] => anyhow::bail!(
            "no enabled Antigravity provider instance in {}; {hint}",
            settings.display()
        ),
        [id] => (*id).clone(),
        _ => anyhow::bail!(
            "several enabled Antigravity provider instances in {} ({ids:?}); keep one",
            settings.display()
        ),
    };
    let profile = root
        .join("userdata")
        .join("providers")
        .join(DRIVER)
        .join(instance_dir(&instance));
    Ok(Location { instance, profile })
}

fn owned_key(key: &str) -> bool {
    key == ROOT || key.starts_with(&format!("{ROOT}/"))
}

/// Record the located profile, refusing to move one that still holds wf entries.
/// The profile must already exist: wf never creates T3's profile or its parents.
pub(super) fn configure(home: &Path, m: &mut Manifest) -> Result<()> {
    let Location { instance, profile } = locate(home)?;
    let referenced = m.entries.keys().chain(&m.directories).any(|k| owned_key(k));
    let mut chosen = profile.clone();
    if let Some(recorded) = m.roots.t3_antigravity.as_ref().filter(|_| referenced) {
        ensure!(
            files::same_path(recorded, &profile),
            "the T3 Antigravity profile moved from {} to {}; run wf uninstall --tool t3-antigravity first",
            recorded.display(),
            profile.display()
        );
        chosen.clone_from(recorded);
    }
    ensure!(
        profile.is_dir(),
        "the profile {} of Antigravity instance {instance:?} does not exist; open an Antigravity thread in T3 Code once, then retry",
        profile.display()
    );
    m.roots.t3_antigravity = Some(chosen);
    m.roots.validate(home)
}

/// Refuse to install both Antigravity targets unless `--allow-overlap` is given.
pub(super) fn check_overlap(m: &Manifest, installing: &str, allow: bool) -> Result<()> {
    let other = if installing == HOST {
        "antigravity"
    } else {
        HOST
    };
    if !m
        .entries
        .values()
        .any(|e| e.kind != Kind::Preset && e.targets.contains(other))
    {
        return Ok(());
    }
    let why = format!(
        "--tool {other} is also installed, so a standalone Antigravity would load the kit twice: its rules and skills from both the ~/.gemini/config plugin and ~/.gemini/AGENTS.md with ~/.gemini/config/skills"
    );
    ensure!(
        allow,
        "{why}. Uninstall --tool {other} first, or pass --allow-overlap to install both"
    );
    eprintln!("warning: {why} (allowed by --allow-overlap)");
    Ok(())
}

/// Map a build key below `antigravity/` to its destination for this target.
pub(super) fn destination(relative: &str) -> Option<(String, Kind)> {
    if relative == "rules/AGENTS.md" {
        return Some((RULES.into(), Kind::T3AntigravityRules));
    }
    let rest = relative.strip_prefix("skills/")?;
    rest.contains('/')
        .then(|| (format!("{SKILLS}/{rest}"), Kind::T3AntigravitySkill))
}

pub(super) fn valid(kind: Kind, key: &str) -> bool {
    match kind {
        Kind::T3AntigravityRules => key == RULES,
        Kind::T3AntigravitySkill => key
            .strip_prefix(SKILLS)
            .and_then(|s| s.strip_prefix('/'))
            .is_some_and(|s| s.contains('/')),
        _ => false,
    }
}

pub(super) fn directory(key: &str) -> bool {
    key == SKILLS
        || key.starts_with(&format!("{SKILLS}/"))
        || key == ROOT
        || key == format!("{ROOT}/config")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_directory_is_the_sha256_of_the_instance_id() {
        // Observed on a T3 Code 0.1.13 install with providerInstances.antigravity.
        assert_eq!(
            instance_dir("antigravity"),
            "ac0a3dfd6dddb20962cecff6ee5fe65e19d3923be20e52c5ab52ff877f7e4c32"
        );
    }

    #[test]
    fn locate_ignores_disabled_instances_and_quotes_ids() {
        let temp = tempfile::tempdir().unwrap();
        let settings = temp.path().join("userdata/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        let write = |value: serde_json::Value| {
            std::fs::write(&settings, serde_json::to_vec(&value).unwrap()).unwrap();
        };
        write(serde_json::json!({"providerInstances": {
            "old": {"driver": "antigravity", "enabled": false},
            "new": {"driver": "antigravity"}
        }}));
        assert_eq!(locate_in(temp.path()).unwrap().instance, "new");
        write(serde_json::json!({"providerInstances": {
            "a b": {"driver": "antigravity", "enabled": true},
            "c": {"driver": "antigravity"}
        }}));
        let error = locate_in(temp.path()).err().unwrap().to_string();
        assert!(error.contains(r#"["a b", "c"]"#), "{error}");
        write(serde_json::json!({"providerInstances": {
            "old": {"driver": "antigravity", "enabled": false}
        }}));
        let error = locate_in(temp.path()).err().unwrap().to_string();
        assert!(
            error.contains("open an Antigravity thread in T3 Code once"),
            "{error}"
        );
    }

    #[test]
    fn destinations_cover_rules_and_skill_files_only() {
        assert_eq!(
            destination("rules/AGENTS.md"),
            Some((RULES.into(), Kind::T3AntigravityRules))
        );
        assert_eq!(
            destination("skills/example/SKILL.md"),
            Some((
                ".gemini/config/skills/example/SKILL.md".into(),
                Kind::T3AntigravitySkill
            ))
        );
        for skipped in ["agents/critic.md", "plugin.json", "skills/x", "hooks.json"] {
            assert_eq!(destination(skipped), None, "{skipped}");
        }
        assert!(valid(
            Kind::T3AntigravitySkill,
            ".gemini/config/skills/a/SKILL.md"
        ));
        assert!(!valid(
            Kind::T3AntigravitySkill,
            ".gemini/config/skills/SKILL.md"
        ));
        assert!(!valid(Kind::T3AntigravityRules, ".gemini/config/AGENTS.md"));
    }
}
