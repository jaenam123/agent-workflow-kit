use super::*;
use serde_json::{json, Value};

pub(super) const PLUGIN: &str = ".gemini/config/plugins/agent-workflow-kit";

pub(super) fn hook_executable(home: &Path, roots: &Roots) -> Result<String> {
    const HARNESS: &str = ".wf/bin/wf-harness.exe";
    let (root, relative) = roots.split(home, HARNESS);
    let path = root.join(relative);
    let path = path.to_str().context("non-UTF-8 harness path")?;
    // A forward slash is also a Windows separator and survives unquoted sh parsing.
    let path = path.replace(std::path::MAIN_SEPARATOR, "/");
    ensure!(
        !path.chars().any(|c| c.is_whitespace() || c.is_control())
            && !path.contains(|c| r#"&()@^%!'";`$|<>,=*?[]{}\“”‘’"#.contains(c)),
        "cannot register Antigravity hooks: choose a WF_HOME whose WF_HOME/bin path contains no whitespace or shell-special characters (got {path:?})"
    );
    roots.path(home, HARNESS)?; // Check for linked components before registration.
    Ok(path)
}

pub(super) fn plugin_file(relative: &str) -> bool {
    matches!(relative, "plugin.json" | "rules/AGENTS.md")
        || relative
            .strip_prefix("agents/")
            .is_some_and(|name| !name.contains('/') && name.ends_with(".md"))
        || relative
            .strip_prefix("skills/")
            .is_some_and(|rest| rest.contains('/'))
}

pub(super) fn directory(key: &str) -> bool {
    key == PLUGIN
        || key.strip_prefix(PLUGIN).is_some_and(|rel| {
            matches!(rel, "/skills" | "/agents" | "/rules") || rel.starts_with("/skills/")
        })
}

pub(super) struct Registration {
    pub key: &'static str,
    /// Manifest target that owns the entry.
    pub host: &'static str,
    container: Option<&'static str>,
    name: &'static str,
}

/// The same hook group and MCP server under a given Antigravity config root.
const fn registrations(
    host: &'static str,
    hooks: &'static str,
    mcp: &'static str,
) -> [Registration; 2] {
    [
        Registration {
            key: hooks,
            host,
            container: None,
            name: "agent-workflow-kit",
        },
        Registration {
            key: mcp,
            host,
            container: Some("mcpServers"),
            name: "pipeline_workers",
        },
    ]
}

pub(super) const REGISTRATIONS: [Registration; 2] = registrations(
    "antigravity",
    ".gemini/config/hooks.json",
    ".gemini/config/mcp_config.json",
);

/// T3 Code's private profile reads hooks and MCP only from `<profile>/config`.
pub(super) const T3_REGISTRATIONS: [Registration; 2] = registrations(
    super::t3_antigravity::HOST,
    ".t3-antigravity/config/hooks.json",
    ".t3-antigravity/config/mcp_config.json",
);

impl Registration {
    pub fn for_key(key: &str) -> Result<&'static Self> {
        REGISTRATIONS
            .iter()
            .chain(&T3_REGISTRATIONS)
            .find(|reg| reg.key == key)
            .context("unknown Antigravity registration")
    }

    pub fn parse(&self, bytes: &[u8]) -> Result<Value> {
        // Antigravity creates an empty mcp_config.json on first run.
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(json!({}));
        }
        let doc = hooks::parse(bytes)?;
        if let Some(parent) = self.container {
            ensure!(
                doc.get(parent).is_none_or(Value::is_object),
                "{parent} must be an object"
            );
        }
        Ok(doc)
    }

    fn get<'a>(&self, doc: &'a Value) -> Option<&'a Value> {
        let parent = match self.container {
            Some(key) => doc.get(key)?,
            None => doc,
        };
        parent.get(self.name)
    }

    fn desired(&self, repo: &Path, home: &Path, roots: &Roots, harness: &str) -> Result<Value> {
        let name = files::name(Path::new(self.key))?;
        let template = files::under(repo, &format!("dist/antigravity/{name}"))?;
        let doc =
            self.parse(&fs::read(&template).with_context(|| template.display().to_string())?)?;
        let mut value = self.get(&doc).cloned().context("missing template entry")?;
        if self.container.is_some() {
            ensure!(
                value
                    == json!({"command": "node", "args": ["<WF_HOME>/bridge/src/server.mjs"], "env": {"WF_HOME": "<WF_HOME>"}}),
                "unexpected Antigravity MCP template"
            );
            let node =
                on_path("node").context("node missing from PATH; install Node 22 or later")?;
            value["command"] = serde_json::to_value(node)?;
            value["args"] = serde_json::to_value([roots.path(home, runtime::SERVER)?])?;
            value["env"]["WF_HOME"] =
                serde_json::to_value(roots.workflow.clone().unwrap_or_else(|| home.join(".wf")))?;
        } else {
            let events = value.as_object_mut().context("invalid hook group")?;
            ensure!(events.len() == 3, "unexpected Antigravity hook events");
            for (event, command) in [
                ("SessionStart", "session-start"),
                ("PreInvocation", "prompt"),
                ("Stop", "stop"),
            ] {
                let handlers = events
                    .get_mut(event)
                    .and_then(Value::as_array_mut)
                    .context("missing hook event")?;
                let [handler] = handlers.as_mut_slice() else {
                    anyhow::bail!("unexpected {event} handlers")
                };
                let tail = format!("hook {command} --host antigravity");
                ensure!(
                    handler["type"] == "command"
                        && handler["command"] == format!("wf-harness.exe {tail}"),
                    "unexpected {event} command"
                );
                handler["command"] = format!("{harness} {tail}").into();
            }
        }
        Ok(value)
    }

    fn check(&self, entry: &Entry, value: &Value) -> Result<()> {
        let hash = files::hash(&files::json(value)?);
        ensure!(
            entry.block_sha256.as_ref() == Some(&hash),
            "{} has user edits; reconcile {} first",
            self.name,
            self.key
        );
        Ok(())
    }

    pub fn healthy(&self, entry: &Entry, bytes: &[u8]) -> bool {
        self.parse(bytes)
            .is_ok_and(|doc| self.get(&doc).is_some_and(|v| self.check(entry, v).is_ok()))
    }

    pub fn install(
        &self,
        repo: &Path,
        home: &Path,
        harness: &str,
        m: &mut Manifest,
        plan: &mut Vec<Change>,
    ) -> Result<()> {
        let before = files::read(&m.roots.path(home, self.key)?)?;
        let mut doc = before
            .as_deref()
            .map(|bytes| self.parse(bytes))
            .transpose()?
            .unwrap_or_else(|| json!({}));
        let desired = self.desired(repo, home, &m.roots, harness)?;
        let entry = m
            .entries
            .entry(self.key.into())
            .or_insert_with(|| Entry::new(Kind::AntigravityRegistration));
        let fresh = entry.targets.is_empty();
        if let Some(existing) = self.get(&doc) {
            ensure!(
                !fresh,
                "{} already defines {} outside wf ownership",
                self.key,
                self.name
            );
            self.check(entry, existing)?;
            if existing == &desired {
                return Ok(());
            }
        }
        if fresh {
            entry.created = before.is_none();
        }
        entry.targets.insert(self.host.into());
        entry.block_sha256 = Some(files::hash(&files::json(&desired)?));
        match self.container {
            Some(parent) => doc[parent][self.name] = desired,
            None => doc[self.name] = desired,
        }
        let after = files::json(&doc)?;
        entry.sha256 = files::hash(&after);
        let save = fresh && before.is_some();
        Change::push(plan, self.key, before, Some(after), save);
        Ok(())
    }

    pub fn remove(&self, home: &Path, entry: &Entry, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut doc = self.parse(bytes)?;
        let Some(value) = self.get(&doc) else {
            eprintln!("warning: {} already absent from {}", self.name, self.key);
            return Ok(Some(bytes.into()));
        };
        self.check(entry, value)?;
        let original = entry.original(home)?;
        let previous = original.as_deref().map(|b| self.parse(b)).transpose()?;
        if let Some(parent) = self.container {
            let servers = doc[parent]
                .as_object_mut()
                .context("invalid MCP container")?;
            servers.remove(self.name);
            if servers.is_empty() && previous.as_ref().is_none_or(|v| v.get(parent).is_none()) {
                doc.as_object_mut().unwrap().remove(parent);
            }
        } else {
            doc.as_object_mut().unwrap().remove(self.name);
        }
        if entry.created && doc == json!({}) {
            return Ok(None);
        }
        if previous.as_ref() == Some(&doc) {
            return Ok(original);
        }
        Ok(Some(files::json(&doc)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_host_files_parse_as_empty_objects() {
        for reg in REGISTRATIONS.iter().chain(&T3_REGISTRATIONS) {
            assert!(reg.key.starts_with(if reg.host == "antigravity" {
                ".gemini/config/"
            } else {
                ".t3-antigravity/config/"
            }));
            assert_eq!(reg.parse(b"").unwrap(), json!({}));
            assert_eq!(reg.parse(b" \r\n").unwrap(), json!({}));
        }
    }

    #[test]
    fn unsafe_workflow_paths_report_how_to_relocate_the_hook() {
        let home = std::env::temp_dir();
        let mut roots = Roots::defaults(&home).unwrap();
        for c in " \t\n\u{2003}&()@^%!'\";`$|<>,*?[]{}".chars() {
            roots.workflow = Some(home.join(format!("work{c}flow")));
            let error = hook_executable(&home, &roots).unwrap_err().to_string();
            assert!(error.contains("WF_HOME/bin"), "{c:?}: {error}");
        }
    }
}
