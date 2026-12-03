use super::*;
use serde_json::Value;

const CLAUDE: &str = ".claude/settings.json";
const CODEX: &str = ".codex/config.toml";
const JSON_KEY: &str = "autoCompactWindow";
const TOML_KEY: &str = "model_auto_compact_token_limit";

#[derive(Deserialize)]
pub(super) struct Selection {
    #[serde(default)]
    name: String,
    auto_compact_window: Option<u64>,
}

// An added value records that the key was absent. Even a matching pre-existing
// value belongs to the user and never acquires a receipt.
struct Setting {
    added: Option<u64>,
    desired: Option<u64>,
    force: bool,
    removed: bool,
}

impl Setting {
    fn reconcile(
        &mut self,
        key: &str,
        present: bool,
        matches_receipt: bool,
        leftovers: &mut Vec<String>,
    ) -> bool {
        if self.added.is_some() && !matches_receipt {
            self.added = None;
            if present || !self.force {
                self.removed = !present && self.desired.is_some();
                leftovers.push(format!("keeping user change to {key}, releasing ownership"));
                return false;
            }
        }
        if self.added.is_none() && present {
            if self.desired.is_some() {
                eprintln!("note: keeping existing user setting {key}");
            }
            return false;
        }
        let changed = self.added != self.desired;
        self.added = self.desired;
        changed
    }
}

fn json_field(value: u64, comma: bool) -> String {
    format!(
        "\n  \"{JSON_KEY}\": {value}{}",
        if comma { "," } else { "" }
    )
}

fn edit_json(
    bytes: &[u8],
    setting: &mut Setting,
    leftovers: &mut Vec<String>,
) -> Result<Option<Vec<u8>>> {
    let mut obj = hooks::parse(bytes)?;
    let current = obj.get(JSON_KEY);
    let prior = setting.added;
    let matches = current.and_then(Value::as_u64) == prior;
    if !setting.reconcile(JSON_KEY, current.is_some(), matches, leftovers) {
        return Ok(None);
    }
    let mut text = std::str::from_utf8(bytes)?.to_owned();
    let start = text.find('{').context("missing settings object")? + 1;
    let fields = obj.as_object_mut().unwrap();
    fields.remove(JSON_KEY);
    let comma = !fields.is_empty();
    if let Some(old) = prior.filter(|_| matches) {
        let field = json_field(old, comma);
        if text[start..].starts_with(&field) {
            text.replace_range(start..start + field.len(), "");
        } else {
            // A JSON editor may reorder or reformat the whole document.
            if let Some(value) = setting.desired {
                fields.insert(JSON_KEY.into(), value.into());
            }
            return Ok(Some(files::json(&obj)?));
        }
    }
    if let Some(value) = setting.desired {
        text.insert_str(start, &json_field(value, comma));
    }
    Ok(Some(text.into_bytes()))
}

fn toml_line(value: u64) -> String {
    format!("{TOML_KEY} = {value} # wf:compaction")
}

fn edit_toml(
    bytes: &[u8],
    setting: &mut Setting,
    leftovers: &mut Vec<String>,
) -> Result<Option<Vec<u8>>> {
    let raw = std::str::from_utf8(bytes)?;
    let text = raw.trim_start_matches('\u{feff}');
    let current = toml::from_str::<toml::Value>(text)?;
    let mut rest = None;
    if let Some(old) = setting.added {
        let line = toml_line(old);
        // Confirm that removing this exact line removes the root key. A TOML
        // multiline string or a nested table can contain identical text.
        for (i, _) in text.match_indices(&line) {
            if i > 0 && text.as_bytes()[i - 1] != b'\n' {
                continue;
            }
            let suffix = &text[i + line.len()..];
            let Some(tail) = suffix
                .strip_prefix("\r\n")
                .or_else(|| suffix.strip_prefix('\n'))
            else {
                continue;
            };
            let mut candidate = text.to_string();
            candidate.replace_range(i..text.len() - tail.len(), "");
            if toml::from_str::<toml::Value>(&candidate).is_ok_and(|v| v.get(TOML_KEY).is_none())
                && current.get(TOML_KEY).and_then(toml::Value::as_integer)
                    == i64::try_from(old).ok()
            {
                rest = Some(candidate);
                break;
            }
        }
    }
    if !setting.reconcile(
        TOML_KEY,
        current.get(TOML_KEY).is_some(),
        rest.is_some(),
        leftovers,
    ) {
        return Ok(None);
    }
    let mut after = raw[..raw.len() - text.len()].to_owned();
    if let Some(value) = setting.desired {
        after.push_str(&toml_line(value));
        after.push_str(
            if text
                .split_inclusive('\n')
                .next()
                .is_some_and(|line| line.ends_with("\r\n"))
            {
                "\r\n"
            } else {
                "\n"
            },
        );
    }
    after.push_str(rest.as_deref().unwrap_or(text));
    toml::from_str::<toml::Value>(&after).context("invalid merged compaction setting")?;
    Ok(Some(after.into_bytes()))
}

pub(super) fn edit(
    path: &str,
    bytes: &[u8],
    added: &mut Option<u64>,
    desired: Option<u64>,
    leftovers: &mut Vec<String>,
) -> Result<Option<Vec<u8>>> {
    let mut setting = Setting {
        added: *added,
        desired,
        force: false,
        removed: false,
    };
    let after = edit_setting(path, bytes, &mut setting, leftovers)?;
    *added = setting.added;
    Ok(after)
}

fn edit_setting(
    path: &str,
    bytes: &[u8],
    setting: &mut Setting,
    leftovers: &mut Vec<String>,
) -> Result<Option<Vec<u8>>> {
    if setting.added.is_none() && setting.desired.is_none() {
        return Ok(None);
    }
    match path {
        CLAUDE => edit_json(bytes, setting, leftovers),
        CODEX => edit_toml(bytes, setting, leftovers),
        _ => Ok(None),
    }
}

pub(super) fn plan(
    home: &Path,
    m: &mut Manifest,
    changes: &mut Vec<Change>,
    hosts: &[&str],
    selection: &Selection,
) -> Result<Vec<String>> {
    let mut leftovers = Vec::new();
    let removed = &mut m.external.compaction_removed;
    removed.retain(|_, preset| *preset == selection.name);
    // "preset use" and "install" share this planner, but only install can force
    // a deleted threshold back into the host config.
    use clap::Parser;
    let force = selection.auto_compact_window.is_some()
        && matches!(
            crate::Cli::try_parse()?.command,
            crate::Command::Install { force: true, .. }
        );
    for (host, key) in [("claude", CLAUDE), ("codex", CODEX)] {
        let Some(entry) = m.entries.get_mut(key).filter(|_| hosts.contains(&host)) else {
            continue;
        };
        if entry.compaction_added.is_none() && selection.auto_compact_window.is_none() {
            continue;
        }
        if removed.contains_key(key) && !force {
            continue;
        }
        removed.remove(key);
        // Merge with the hook/MCP edit in the same transaction and backup.
        let pending = changes.iter().position(|c| c.path == key);
        let disk;
        let bytes = if let Some(i) = pending {
            changes[i].after.as_deref()
        } else {
            disk = files::read(&m.roots.path(home, key)?)?;
            disk.as_deref()
        };
        let Some(bytes) = bytes else {
            if entry.compaction_added.take().is_some() {
                if selection.auto_compact_window.is_some() {
                    removed.insert(key.into(), selection.name.clone());
                }
                leftovers.push(format!(
                    "owned compaction setting already absent from {key}"
                ));
            }
            continue;
        };
        let mut setting = Setting {
            added: entry.compaction_added,
            desired: selection.auto_compact_window,
            force,
            removed: false,
        };
        let after = edit_setting(key, bytes, &mut setting, &mut leftovers)?;
        entry.compaction_added = setting.added;
        if setting.removed {
            removed.insert(key.into(), selection.name.clone());
        }
        if let Some(after) = after {
            entry.sha256 = files::hash(&after);
            if let Some(i) = pending {
                changes[i].after = Some(after);
            } else {
                Change::push(changes, key, Some(bytes.to_vec()), Some(after), false);
            }
        }
    }
    Ok(leftovers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_line_round_trips_crlf_and_preserves_nested_lookalike() {
        let original =
            b"# personal\r\n[example]\r\nmodel_auto_compact_token_limit = 7 # wf:compaction\r\n";
        let mut added = None;
        let mut notes = Vec::new();
        let full = edit(CODEX, original, &mut added, Some(7), &mut notes)
            .unwrap()
            .unwrap();
        assert!(full.starts_with(b"model_auto_compact_token_limit = 7 # wf:compaction\r\n"));
        let rest = edit(CODEX, &full, &mut added, None, &mut notes)
            .unwrap()
            .unwrap();
        assert_eq!(rest, original);
        assert!(added.is_none() && notes.is_empty());
    }
}
