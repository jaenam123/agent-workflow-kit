use super::*;
use crate::t3::CLAUDE_PRIVACY;
use serde_json::{json, Value};

const CLAUDE_SETTINGS: &str = ".claude/settings.json";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Feedback {
    mode: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct FeedbackSettings {
    agent_feedback: Feedback,
}

fn feedback_mode(path: &Path) -> Result<&'static str> {
    let Some(bytes) = files::read(path)? else {
        return Ok("off (default)");
    };
    // Deserialize only agentFeedback.mode. Never echo an unknown value or
    // arbitrary fields from a user's settings into diagnostics.
    let settings: FeedbackSettings =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?;
    Ok(match settings.agent_feedback.mode.as_deref() {
        None => "off (default)",
        Some("off") => "off",
        Some("on-request") => "on-request",
        Some("auto") => "auto",
        Some(_) => "unknown",
    })
}

pub(super) fn doctor(home: &Path, m: &Manifest) {
    println!("T3 privacy:");
    effects::doctor_privacy(home, m);
    if m.t3_claude_profile.as_ref() == Some(&m.roots.claude) {
        let settings = m
            .roots
            .path(home, CLAUDE_SETTINGS)
            .and_then(|p| files::read(&p))
            .and_then(|bytes| bytes.map(|b| hooks::parse(&b)).transpose());
        let receipt = m
            .entries
            .get(CLAUDE_SETTINGS)
            .and_then(|e| e.privacy.as_ref());
        for key in CLAUDE_PRIVACY {
            let state = match &settings {
                Err(_) => "unreadable: cannot read Claude settings.json",
                Ok(settings) => match settings.as_ref().and_then(|s| s["env"].get(key)) {
                    None => "absent",
                    Some(v) if v.as_str() == Some("1") => "present",
                    Some(_) => "user-changed",
                },
            };
            let owner = if receipt.is_some_and(|r| r.added.contains(key)) {
                "owned"
            } else {
                "user-owned or unmanaged"
            };
            println!("  Claude {key}: {state} ({owner})");
        }
    } else {
        println!("  Claude privacy settings require a recorded T3 Claude profile.");
    }
    let Ok(root) = m
        .roots
        .t3code
        .clone()
        .map_or_else(|| t3code::configured(home), Ok)
    else {
        println!("  unreadable: cannot locate T3 user data");
        return;
    };
    let mode = files::under(&root, "userdata/settings.json")
        .and_then(|p| feedback_mode(&p))
        .unwrap_or("unreadable: cannot read T3 settings.json");
    println!("  agentFeedback.mode: {mode}");
    let exists = |name| {
        files::under(&root, &format!("userdata/secrets/{name}"))?
            .try_exists()
            .map_err(anyhow::Error::from)
    };
    let linked = exists("cloud-linked-user-id.bin");
    let publish = exists("cloud-publish-agent-activity.bin");
    match (linked, publish) {
        (Ok(false), Ok(false)) => println!("  T3 Connect: no link or activity marker found"),
        (Err(_), _) | (_, Err(_)) => println!("  T3 Connect: unreadable: cannot inspect activity markers"),
        _ => println!("  warning: T3 Connect appears linked; check Settings → Connections → publish agent activity"),
    }
    println!("  GitHub update checks cannot be disabled.");
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct ClaudeOwnership {
    pub(super) added: BTreeSet<String>,
    container: bool,
}

pub(super) fn separate(home: &Path, roots: &Roots) -> Result<bool> {
    let home = std::path::absolute(home)?;
    Ok(![
        home.join(".claude"),
        home.join(".codex"),
        roots.codex.clone(),
    ]
    .iter()
    .any(|other| files::overlaps(&roots.claude, other)))
}

// Resolve existing ancestors too: the user setting can name a junction or a
// short Windows path, and the dedicated profile might not exist yet.
fn physical(path: &Path) -> Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            ensure!(
                fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound),
                "cannot resolve profile link"
            );
            let parent = path.parent().context("missing profile ancestor")?;
            Ok(physical(parent)?.join(path.file_name().context("invalid profile name")?))
        }
        Err(e) => Err(e.into()),
    }
}

pub(super) fn distinct_from_user_profile(home: &Path, roots: &Roots) -> Result<bool> {
    let candidate = physical(&roots.claude)?;
    for other in [
        Some(std::path::absolute(home)?.join(".claude")),
        effects::user_claude_profile(home, roots)?,
    ]
    .into_iter()
    .flatten()
    {
        ensure!(
            other.is_absolute(),
            "cannot verify a relative Claude profile"
        );
        if files::overlaps(&candidate, &physical(&other)?) {
            return Ok(false);
        }
    }
    Ok(true)
}

// Only an initial install fills missing keys. Once a user removes or edits a
// value, releasing its receipt must not cause a subsequent install to reclaim it.
pub(super) fn edit_claude(
    bytes: &[u8],
    owned: &mut ClaudeOwnership,
    first: bool,
    install: bool,
    warnings: &mut Vec<String>,
) -> Result<Option<Vec<u8>>> {
    let mut settings = hooks::parse(bytes)?;
    let mut changed = false;
    if first && settings.get("env").is_none() {
        settings["env"] = json!({});
        owned.container = true;
    }
    for key in CLAUDE_PRIVACY {
        let current = settings["env"].get(key);
        if owned.added.contains(key) {
            if current.and_then(Value::as_str) != Some("1") {
                warnings.push(format!("keeping user change to {key}, releasing ownership"));
                owned.added.remove(key);
            } else if !install {
                settings["env"].as_object_mut().unwrap().remove(key);
                changed = true;
            }
        } else if first && current.is_none() {
            let env = settings["env"]
                .as_object_mut()
                .context("Claude settings env must be an object")?;
            env.insert(key.into(), "1".into());
            owned.added.insert(key.into());
            changed = true;
        }
    }
    if !install
        && owned.container
        && settings["env"]
            .as_object()
            .is_some_and(|env| env.is_empty())
    {
        settings.as_object_mut().unwrap().remove("env");
        changed = true;
    }
    changed.then(|| files::json(&settings)).transpose()
}

pub(super) fn plan_claude(
    home: &Path,
    m: &mut Manifest,
    plan: &mut Vec<Change>,
    install: bool,
    warnings: &mut Vec<String>,
) -> Result<()> {
    ensure!(
        !install || m.t3_claude_profile.as_ref() == Some(&m.roots.claude),
        "Claude privacy settings require the recorded T3 profile"
    );
    let Some(entry) = m.entries.get_mut(CLAUDE_SETTINGS) else {
        return Ok(());
    };
    if !install && entry.privacy.is_none() {
        return Ok(());
    }
    let pending = plan
        .iter()
        .position(|change| change.path == CLAUDE_SETTINGS);
    let disk;
    let bytes = if let Some(i) = pending {
        plan[i].after.as_deref()
    } else {
        disk = files::read(&m.roots.path(home, CLAUDE_SETTINGS)?)?;
        disk.as_deref()
    };
    let first = entry.privacy.is_none();
    let mut owned = entry.privacy.clone().unwrap_or_default();
    if let Some(bytes) = bytes {
        if let Some(after) = edit_claude(bytes, &mut owned, first, install, warnings)? {
            entry.sha256 = files::hash(&after);
            if let Some(i) = pending {
                plan[i].after = Some(after);
            } else {
                Change::push(
                    plan,
                    CLAUDE_SETTINGS,
                    Some(bytes.to_vec()),
                    Some(after),
                    false,
                );
            }
        }
    } else if !owned.added.is_empty() {
        warnings.push("owned Claude privacy settings already absent".into());
        owned.added.clear();
    }
    entry.privacy = install.then_some(owned);
    Ok(())
}
