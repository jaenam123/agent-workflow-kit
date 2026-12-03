use super::{Kind, Manifest};
use crate::files;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

/// T3 Code profiles have the shape `…/userdata/providers/antigravity/<64 lowercase hex>`.
fn t3_profile_shape(root: &Path) -> bool {
    let mut parts = root.components().rev().map(|c| match c {
        Component::Normal(part) => part.to_str(),
        _ => None,
    });
    let hex = parts.next().flatten().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    hex && ["antigravity", "providers", "userdata"].iter().all(|want| {
        parts.next().flatten().is_some_and(|s| {
            if cfg!(windows) {
                s.eq_ignore_ascii_case(want)
            } else {
                s == *want
            }
        })
    }) && parts.next().is_some()
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Roots {
    pub claude: PathBuf,
    pub codex: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t3code: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appdata: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programs: Option<PathBuf>,
    /// T3 Code's private Antigravity profile (`GEMINI_HOME`) for `--tool t3-antigravity`.
    /// Keys under `.t3-antigravity/` resolve here, so uninstall uses the recorded path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t3_antigravity: Option<PathBuf>,
}
impl Roots {
    pub fn defaults(home: &Path) -> Result<Self> {
        let home = std::path::absolute(home)?;
        Ok(Self {
            claude: home.join(".claude"),
            codex: home.join(".codex"),
            t3code: None,
            workflow: None,
            appdata: None,
            programs: None,
            t3_antigravity: None,
        })
    }
    pub fn configured(home: &Path) -> Result<Self> {
        let mut roots = Self::defaults(home)?;
        for (key, root) in [
            ("CLAUDE_CONFIG_DIR", &mut roots.claude),
            ("CODEX_HOME", &mut roots.codex),
        ] {
            if let Some(value) = env::var_os(key).filter(|s| !s.is_empty()) {
                *root = std::path::absolute(value)?;
            }
        }
        roots.workflow = env::var_os("WF_HOME")
            .filter(|s| !s.is_empty())
            .map(std::path::absolute)
            .transpose()?;
        if roots.workflow.as_deref() == Some(std::path::absolute(home)?.join(".wf").as_path()) {
            roots.workflow = None;
        }
        Ok(roots)
    }
    pub fn validate(&self, home: &Path) -> Result<()> {
        let home = std::path::absolute(home)?;
        for root in [&self.claude, &self.codex] {
            ensure!(
                root.is_absolute()
                    && root.parent().is_some()
                    && !root.components().any(|c| c == Component::ParentDir),
                "invalid configuration root"
            );
            ensure!(
                !root.starts_with(home.join(".wf")),
                "configuration root overlaps installer state"
            );
        }

        if let Some(root) = &self.workflow {
            ensure!(
                root.is_absolute()
                    && root.parent().is_some()
                    && !root.components().any(|c| c == Component::ParentDir)
                    && ![
                        &self.claude,
                        &self.codex,
                        &home.join(".wf"),
                        &home.join(".agents")
                    ]
                    .iter()
                    .any(|r| root.starts_with(r) || r.starts_with(root)),
                "invalid or overlapping WF_HOME"
            );
        }
        if let Some(root) = &self.t3code {
            ensure!(
                root.is_absolute()
                    && root.parent().is_some()
                    && !root.components().any(|c| c == Component::ParentDir)
                    && ![
                        &self.claude,
                        &self.codex,
                        &home.join(".wf"),
                        &home.join(".agents")
                    ]
                    .into_iter()
                    .chain(self.workflow.iter())
                    .any(|r| root.starts_with(r) || r.starts_with(root)),
                "invalid or overlapping T3CODE_HOME"
            );
        }
        if let Some(root) = &self.t3_antigravity {
            ensure!(
                root.is_absolute()
                    && t3_profile_shape(root)
                    && !root.components().any(|c| c == Component::ParentDir)
                    && ![
                        &self.claude,
                        &self.codex,
                        &home.join(".wf"),
                        &home.join(".agents"),
                        &home.join(".gemini")
                    ]
                    .into_iter()
                    .chain(self.workflow.iter())
                    .any(|r| files::overlaps(root, r)),
                "invalid or overlapping T3 Antigravity profile {}",
                root.display()
            );
        }
        Ok(())
    }
    pub(super) fn split<'a>(&'a self, home: &'a Path, key: &'a str) -> (&'a Path, &'a str) {
        if let Some(root) = &self.t3_antigravity {
            if key == super::t3_antigravity::ROOT {
                return (root, "");
            }
            if let Some(rest) = key
                .strip_prefix(super::t3_antigravity::ROOT)
                .and_then(|s| s.strip_prefix('/'))
            {
                return (root, rest);
            }
        }
        if let Some(root) = &self.t3code {
            if key == ".t3" {
                return (root, "");
            }
            if let Some(rest) = key.strip_prefix(".t3/") {
                return (root, rest);
            }
        }
        if key == super::shortcut::PANEL.key && self.appdata.is_some() {
            (self.appdata.as_deref().unwrap(), super::shortcut::RELATIVE)
        } else if let (Some(programs), Some(filename)) =
            (&self.programs, key.strip_prefix("start-menu/"))
        {
            (programs, filename)
        } else if key == ".wf" && self.workflow.is_some() {
            (self.workflow.as_deref().unwrap(), "")
        } else if key == ".claude" {
            (&self.claude, "")
        } else if key == ".codex" {
            (&self.codex, "")
        } else if let Some(s) = key.strip_prefix(".claude/") {
            (&self.claude, s)
        } else if let Some(s) = key.strip_prefix(".codex/") {
            (&self.codex, s)
        } else if let (Some(root), Some(rest)) = (&self.workflow, key.strip_prefix(".wf/")) {
            if [
                "modes/", "presets/", "panel/", "bridge/", "bin/", "plugins/",
            ]
            .iter()
            .any(|prefix| rest.starts_with(prefix) || rest == prefix.trim_end_matches('/'))
            {
                (root, rest)
            } else {
                (home, key)
            }
        } else {
            (home, key)
        }
    }
    pub fn path(&self, home: &Path, key: &str) -> Result<PathBuf> {
        let profile = super::t3_antigravity::ROOT;
        ensure!(
            self.t3_antigravity.is_some()
                || (key != profile && !key.starts_with(&format!("{profile}/"))),
            "no recorded T3 Antigravity profile for {key}"
        );
        if key.starts_with("start-menu/") {
            ensure!(
                key == super::shortcut::PANEL.key || key == super::shortcut::T3.key,
                "unknown Start-menu shortcut"
            );
            if key == super::shortcut::PANEL.key && self.appdata.is_some() {
                ensure!(
                    self.appdata.as_deref() == Some(super::shortcut::appdata()?.as_path()),
                    "use the recorded APPDATA to manage the Start-menu shortcut"
                );
            } else {
                ensure!(
                    self.programs.as_ref() == Some(&super::shortcut::programs(home, self)?),
                    "use the recorded Programs folder to manage the Start-menu shortcut"
                );
            }
        }
        let (root, rest) = self.split(home, key);
        let home = std::path::absolute(home)?;
        let shared = home.ancestors().find(|p| root.starts_with(p));
        for dir in root.ancestors().take_while(|p| Some(*p) != shared) {
            match fs::symlink_metadata(dir) {
                Ok(meta) => ensure!(
                    !files::is_link(&meta),
                    "refusing linked configuration root {}",
                    dir.display()
                ),
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        if rest.is_empty() {
            Ok(root.to_owned())
        } else {
            files::under(root, rest)
        }
    }
}
impl Manifest {
    pub(super) fn validate_destinations(&self, home: &Path) -> Result<()> {
        let home = std::path::absolute(home)?;
        let mut seen = std::collections::BTreeMap::new();
        for key in self.entries.keys() {
            let (root, rest) = self.roots.split(&home, key);
            let path = root.join(rest);
            // Both supported platforms commonly use case-insensitive filesystems.
            let identity = path
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/")
                .to_lowercase();
            if let Some(other) = seen.insert(identity, key) {
                anyhow::bail!("configuration roots map {other} and {key} to the same file");
            }
        }
        Ok(())
    }
    pub(super) fn configure(&mut self, home: &Path, targets: &[&str]) -> Result<()> {
        let wanted = Roots::configured(home)?;
        ensure!(
            self.entries.is_empty() || self.roots.workflow == wanted.workflow,
            "configured WF_HOME changed; uninstall before moving it"
        );
        self.roots.workflow.clone_from(&wanted.workflow);
        for &t in targets {
            let (active, next) = match t {
                "claude" => (&mut self.roots.claude, &wanted.claude),
                "codex" => (&mut self.roots.codex, &wanted.codex),
                "antigravity" => continue, // Fixed profile-relative config directory.
                // The T3 profile is located from T3 settings by t3_antigravity::configure.
                super::t3_antigravity::HOST => continue,
                _ => anyhow::bail!("unknown host {t}"),
            };
            let installed = self
                .entries
                .values()
                .any(|e| e.kind != Kind::Preset && e.targets.contains(t));
            ensure!(
                !installed || active == next,
                "configured {t} root changed; uninstall the recorded target before moving it"
            );
            active.clone_from(next);
        }
        self.roots.validate(home)
    }
}
