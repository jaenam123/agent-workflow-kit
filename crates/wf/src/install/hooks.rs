use super::*;
use serde_json::{json, Value};

// Value's default map visitor silently keeps the last duplicate. Reject ambiguous
// settings before asking serde_json to reserialize a user's entire document.
struct Unique;
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON with unique object keys")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Unique, A::Error> {
                let mut keys = BTreeSet::new();
                while let Some(k) = map.next_key::<String>()? {
                    if !keys.insert(k) {
                        return Err(serde::de::Error::custom("duplicate JSON key"));
                    }
                    map.next_value::<Unique>()?;
                }
                Ok(Unique)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Unique, A::Error> {
                while seq.next_element::<Unique>()?.is_some() {}
                Ok(Unique)
            }
            fn visit_unit<E>(self) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_str<E>(self, _: &str) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_bool<E>(self, _: bool) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_u64<E>(self, _: u64) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_i64<E>(self, _: i64) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_f64<E>(self, _: f64) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
        }
        d.deserialize_any(Visitor)
    }
}

pub(super) fn unsafe_shell_arg(s: &str, batch: bool) -> bool {
    s.contains(['%', '"', '!', '\n', '\r'])
        || if batch {
            s.contains(['^', '&', '|', '<', '>'])
        } else {
            s.contains(['$', '\u{60}'])
        }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Value> {
    ensure!(
        !bytes.starts_with(&[0xff, 0xfe])
            && !bytes.starts_with(&[0xfe, 0xff])
            && !bytes.contains(&0),
        "UTF-16 or NUL in host JSON"
    );
    let raw = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    serde_json::from_slice::<Unique>(raw).context("invalid host JSON")?;
    let v: Value = serde_json::from_slice(raw)?;
    ensure!(v.is_object(), "host JSON must contain an object");
    Ok(v)
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Ownership {
    groups: BTreeMap<String, Vec<Value>>,
    events: BTreeSet<String>,
    container: bool,
    // Older manifests recorded only the command string.
    expected: BTreeMap<String, Vec<Value>>,
}

fn same_fields(candidate: &Value, group: &Value) -> bool {
    candidate
        .as_object()
        .zip(group.as_object())
        .is_some_and(|(obj, fields)| {
            obj.len() == fields.len()
                && fields
                    .iter()
                    .all(|(k, v)| k == "hooks" || obj.get(k) == Some(v))
        })
}

fn locations<'a>(
    groups: &'a [Value],
    group: &'a Value,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    groups
        .iter()
        .enumerate()
        .filter(move |(_, g)| same_fields(g, group))
        .flat_map(move |(i, g)| {
            g["hooks"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter(move |(_, hook)| **hook == group["hooks"][0])
                .map(move |(j, _)| (i, j))
        })
}

fn command_group(command: &Value) -> Value {
    let hook = if command.is_string() {
        json!({"type":"command","command":command})
    } else {
        command.clone()
    };
    json!({"hooks":[hook]})
}

// Group metadata and the owned hook must still match. Other hooks added to
// the same group belong to the user and keep their relative positions.
fn owned_location(
    groups: &[Value],
    group: &Value,
    event: &str,
    original: Option<(&Path, &Backup)>,
) -> Result<Option<(usize, usize)>> {
    let hook = &group["hooks"][0];
    ensure!(hook.is_object(), "invalid recorded hook group");
    let mut matches = locations(groups, group);
    let found = matches.next();
    ensure!(
        matches.next().is_none(),
        "owned {event} hook did not match exactly once"
    );
    if found.is_none() {
        let mut possible = groups
            .iter()
            .filter(|g| {
                same_fields(g, group)
                    || g["hooks"]
                        .as_array()
                        .is_some_and(|hooks| hooks.contains(hook))
            })
            .peekable();
        if possible.peek().is_some() {
            let before = original
                .map(|(home, b)| parse(&b.read(home)?))
                .transpose()?;
            let prior = before.as_ref().and_then(|v| v["hooks"][event].as_array());
            ensure!(
                possible.all(|g| prior.is_some_and(|p| p.contains(g))),
                "owned {event} hook group may have user edits"
            );
        }
        eprintln!("warning: owned {event} hook group already absent");
    }
    Ok(found)
}

fn remove_at(groups: &mut Vec<Value>, i: usize, j: usize) {
    let list = groups[i]["hooks"].as_array_mut().unwrap();
    list.remove(j);
    if list.is_empty() {
        groups.remove(i);
    }
}

fn migrate_owned(
    dest: &mut Vec<Value>,
    owned: &mut Vec<Value>,
    event: &str,
    legacy: &str,
    replacement: &Value,
    original: Option<(&Path, &Backup)>,
) -> Result<()> {
    let Some(idx) = owned
        .iter()
        .position(|g| g["hooks"][0]["command"] == legacy)
    else {
        return Ok(());
    };
    if let Some((i, j)) = owned_location(dest, &owned[idx], event, original)? {
        if locations(dest, &command_group(replacement))
            .next()
            .is_none()
        {
            dest[i]["hooks"][j] = replacement.clone();
            owned[idx]["hooks"][0] = replacement.clone();
            return Ok(());
        }
        remove_at(dest, i, j);
    }
    owned.remove(idx);
    Ok(())
}

impl Ownership {
    pub(super) fn empty(&self) -> bool {
        self.expected.is_empty()
    }
}

pub(super) fn check_owned(home: &Path, v: &Value, e: &Entry) -> Result<()> {
    for (event, owned) in &e.hooks.groups {
        if let Some(groups) = v["hooks"][event].as_array() {
            for group in owned {
                owned_location(groups, group, event, e.replaced.first().map(|b| (home, b)))?;
            }
        }
    }
    Ok(())
}

pub(super) fn healthy(v: &Value, e: &Entry) -> bool {
    !e.hooks.expected.is_empty()
        && e.hooks.expected.iter().all(|(event, cmds)| {
            v["hooks"][event].as_array().is_some_and(|a| {
                cmds.iter()
                    .all(|c| locations(a, &command_group(c)).next().is_some())
            })
        })
}

pub(super) fn current(settings: &Value, host: &str, harness: &str) -> bool {
    [
        ("SessionStart", "session-start"),
        ("UserPromptSubmit", "prompt"),
        ("Stop", "stop"),
    ]
    .iter()
    .all(|(event, sub)| {
        settings["hooks"][event].as_array().is_some_and(|groups| {
            locations(
                groups,
                &command_group(&build::command_hook(host, harness, sub)),
            )
            .next()
            .is_some()
        })
    })
}

pub(super) fn install(
    repo: &Path,
    home: &Path,
    m: &mut Manifest,
    host: &str,
    plan: &mut Vec<Change>,
) -> Result<()> {
    let filename = if host == "claude" {
        "settings.json"
    } else {
        "hooks.json"
    };
    let key = format!(".{host}/{filename}");
    let path = m.roots.path(home, &key)?;
    let before = files::read(&path)?;
    let mut settings = before
        .as_deref()
        .map(parse)
        .transpose()
        .with_context(|| path.display().to_string())?
        .unwrap_or_else(|| json!({}));
    let original = settings.clone();
    let template = parse(&fs::read(files::under(
        repo,
        &format!("dist/{host}/{filename}"),
    )?)?)?;
    let harness = m.roots.path(home, ".wf/bin/wf-harness.exe")?;
    let harness = harness.to_str().context("non-UTF-8 harness path")?;
    ensure!(
        !unsafe_shell_arg(harness, false),
        "harness path contains shell expansion characters"
    );
    let entry = m
        .entries
        .entry(key.clone())
        .or_insert_with(|| Entry::new(Kind::Hooks));
    let fresh = entry.targets.is_empty();
    if fresh {
        entry.created = before.is_none();
    }
    if !settings.as_object().unwrap().contains_key("hooks") {
        entry.hooks.container = true;
        settings["hooks"] = json!({});
    }
    let hooks = settings["hooks"]
        .as_object_mut()
        .context("hooks must be an object")?;
    entry.hooks.expected.clear();
    for (event, groups) in template["hooks"]
        .as_object()
        .context("missing template hooks")?
    {
        if !hooks.contains_key(event) {
            entry.hooks.events.insert(event.clone());
        }
        let dest = hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .context("hook event must be an array")?;
        for group in groups.as_array().context("invalid template event")? {
            for hook in group["hooks"]
                .as_array()
                .context("invalid template group")?
            {
                let permitted = match event.as_str() {
                    "SessionStart" => "session-start",
                    "UserPromptSubmit" => "prompt",
                    "Stop" => "stop",
                    _ => anyhow::bail!("unknown hook event {event}"),
                };
                let suffix = if host == "codex" { " --host codex" } else { "" };
                let tail = format!("hook {permitted}{suffix}");
                // An existing source bundle may still carry the previous template.
                let old_template =
                    json!({"type":"command","command":format!("wf-harness.exe {tail}")});
                ensure!(
                    *hook == crate::build::command_hook(host, "wf-harness.exe", permitted)
                        || *hook == old_template,
                    "unexpected hook arguments"
                );
                let command = crate::build::command_hook(host, harness, permitted);
                let legacy = format!("\"{harness}\" {tail}");
                if let Some(owned) = entry.hooks.groups.get_mut(event) {
                    migrate_owned(
                        dest,
                        owned,
                        event,
                        &legacy,
                        &command,
                        entry.replaced.first().map(|b| (home, b)),
                    )
                    .with_context(|| format!(
                        "{}: inspect {event}, remove the edited or duplicate kit group, then rerun wf install",
                        path.display()
                    ))?;
                }
                let expected = entry.hooks.expected.entry(event.clone()).or_default();
                if !expected.contains(&command) {
                    expected.push(command.clone());
                }
                let mut group = group.clone();
                group["hooks"] = json!([command]);
                if locations(dest, &group).next().is_none() {
                    if entry
                        .hooks
                        .groups
                        .get(event)
                        .is_some_and(|owned| owned.contains(&group))
                    {
                        owned_location(
                            dest,
                            &group,
                            event,
                            entry.replaced.first().map(|b| (home, b)),
                        )
                        .with_context(|| {
                            format!("{}: inspect {event} before reinstalling", path.display())
                        })?;
                    }
                    dest.push(group.clone());
                    let owned = entry.hooks.groups.entry(event.clone()).or_default();
                    if !owned.contains(&group) {
                        owned.push(group);
                    }
                }
            }
        }
    }
    ensure!(!entry.hooks.expected.is_empty(), "empty hook registration");
    entry.targets.insert(host.into());
    if original != settings {
        let after = files::json(&settings)?;
        entry.sha256 = files::hash(&after);
        let save = fresh && before.is_some();
        Change::push(plan, &key, before, Some(after), save);
        if host == "codex" {
            println!("Trust the installed Codex hooks in /hooks.");
        }
    } else {
        entry.sha256 = files::hash(before.as_deref().unwrap_or_default());
    }
    Ok(())
}

pub(super) fn uninstall(home: &Path, e: &Entry, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut v = parse(bytes)?;
    let old = v.clone();
    if !e.hooks.groups.is_empty() && v.get("hooks").is_none() {
        eprintln!("warning: owned hook groups already absent");
        return Ok(Some(bytes.into()));
    }
    if let Some(container) = v.get_mut("hooks") {
        let hooks = container
            .as_object_mut()
            .context("edited hooks container")?;
        for (event, owned) in &e.hooks.groups {
            let Some(value) = hooks.get_mut(event) else {
                eprintln!("warning: owned {event} hook group already absent");
                continue;
            };
            let groups = value
                .as_array_mut()
                .with_context(|| format!("edited {event} hook event"))?;
            for group in owned {
                if let Some((i, j)) =
                    owned_location(groups, group, event, e.replaced.first().map(|b| (home, b)))?
                {
                    remove_at(groups, i, j);
                }
            }
            if groups.is_empty() && e.hooks.events.contains(event) {
                hooks.remove(event);
            }
        }
        if hooks.is_empty() && e.hooks.container {
            v.as_object_mut().unwrap().remove("hooks");
        }
    }
    if v == old {
        return Ok(Some(bytes.into()));
    }
    if e.created && v == json!({}) {
        return Ok(None);
    }
    if let Some(original) = e.original(home)? {
        if parse(&original)? == v {
            return Ok(Some(original));
        }
    }
    Ok(Some(files::json(&v)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_paths_refuse_double_quotes_and_line_breaks() {
        for c in ['"', '\n', '\r'] {
            assert!(unsafe_shell_arg(&format!("path{c}name"), false));
        }
    }
}
