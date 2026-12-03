use crate::files;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[path = "../../wf-harness/src/model_registry.rs"]
mod model_registry;
pub(crate) use model_registry::Registry as Models;

impl Models {
    pub fn load(repo: &Path) -> Result<Self> {
        Self::load_file(&files::under(repo, "core/presets/models.toml")?)
    }
    fn load_file(path: &Path) -> Result<Self> {
        let file = fs::read(path);
        let (models, warning) = Self::from_file(file.as_deref());
        if let Some(warning) = warning {
            eprintln!("{warning}");
        }
        Ok(models)
    }
    pub fn id(&self, provider: &str, alias: &str) -> Result<String> {
        self.lookup(provider, alias)
            .map(|(_, id)| id.clone())
            .with_context(|| format!("unknown {provider} model alias {alias}"))
    }
}

pub fn list(repo: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for p in files::children(&repo.join("core/presets"))? {
        if p.extension().is_some_and(|e| e == "toml") && files::name(&p)? != "models.toml" {
            names.push(files::name(&p)?.trim_end_matches(".toml").into());
        }
    }
    Ok(names)
}
pub fn source(repo: &Path, name: &str) -> Result<String> {
    files::safe_part(name)?;
    ensure!(name != "models", "models is an alias table");
    fs::read_to_string(files::under(repo, &format!("core/presets/{name}.toml"))?)
        .with_context(|| format!("reading preset {name}"))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Preset {
    main_provider: String,
    main_model: String,
    main_effort: String,
    claude_slots: Vec<String>,
    gpt_slots: Vec<String>,
    debate_max_rounds: u32,
    reviewers: u32,
    critic_policy: String,
    study_cross_solve_rate: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_compact_window: Option<u64>,
}

pub fn resolve(repo: &Path, name: &str) -> Result<Vec<u8>> {
    resolved(
        toml::from_str(&source(repo, name)?)?,
        name,
        &Models::load(repo)?,
    )
}

fn resolved(mut p: Preset, name: &str, models: &Models) -> Result<Vec<u8>> {
    p.main_model = models.id(&p.main_provider, &p.main_model)?;
    for (provider, slots) in [("claude", &mut p.claude_slots), ("gpt", &mut p.gpt_slots)] {
        for alias in slots {
            *alias = models.id(provider, alias)?;
        }
    }
    let mut value = serde_json::to_value(p)?;
    value["name"] = name.into();
    files::json(&value)
}

// select_preset uses the manifest's recorded workflow root, even if WF_HOME has since changed.
fn selection_home(home: &Path) -> Result<PathBuf> {
    let manifest = files::under(home, ".wf/install-manifest.json")?;
    let workflow = if let Some(bytes) = files::read(&manifest)? {
        let manifest: Value = serde_json::from_slice(&bytes)?;
        manifest["roots"]["workflow"].as_str().map(PathBuf::from)
    } else {
        env::var_os("WF_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    Ok(std::path::absolute(
        workflow.unwrap_or_else(|| home.join(".wf")),
    )?)
}

fn read_entry(home: &Path, name: &str) -> Result<Option<Value>> {
    let mut path = home.to_owned();
    for part in ["state", "panel", "preset-overrides.json"] {
        path.push(part);
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        ensure!(
            !files::is_link(&meta),
            "refusing linked path {}",
            path.display()
        );
        if part == "preset-overrides.json" {
            ensure!(meta.is_file(), "expected a regular override file");
        } else {
            ensure!(meta.is_dir(), "expected a panel directory");
        }
    }
    let mut store: BTreeMap<String, Value> = serde_json::from_slice(&fs::read(path)?)?;
    Ok(store.remove(name))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelOverride {
    main_provider: String,
    main_model: String,
    main_effort: String,
    claude_slots: Vec<String>,
    gpt_slots: Vec<String>,
}

impl ModelOverride {
    fn apply(self, preset: &mut Preset, models: &Models) -> Result<()> {
        ensure!(
            matches!(self.main_provider.as_str(), "claude" | "gpt"),
            "unknown main provider"
        );
        ensure!(
            matches!(
                self.main_effort.as_str(),
                "low" | "medium" | "high" | "xhigh" | "max"
            ),
            "unknown main effort"
        );
        ensure!(
            !self.claude_slots.is_empty() || !self.gpt_slots.is_empty(),
            "expected a worker slot"
        );
        for (provider, slots, choices) in [
            ("claude", &self.claude_slots, &models.claude),
            ("gpt", &self.gpt_slots, &models.gpt),
        ] {
            ensure!(slots.len() <= 6, "{provider} allows at most 6 worker slots");
            let main = (self.main_provider == provider).then_some(&self.main_model);
            for alias in slots.iter().chain(main) {
                ensure!(
                    choices.contains_key(alias),
                    "unknown {provider} model alias {alias}"
                );
            }
        }
        preset.main_provider = self.main_provider;
        preset.main_model = self.main_model;
        preset.main_effort = self.main_effort;
        preset.claude_slots = self.claude_slots;
        preset.gpt_slots = self.gpt_slots;
        Ok(())
    }
}

pub fn resolve_selection(repo: &Path, home: &Path, name: &str) -> Result<Vec<u8>> {
    files::safe_part(name)?;
    ensure!(name != "models", "models is an alias table");
    let workflow = selection_home(home)?;
    let entry = match read_entry(&workflow, name) {
        Ok(None) => return resolve(repo, name),
        Ok(Some(entry)) => Ok(entry),
        Err(error) => Err(error),
    };
    // A panel edit refers to the installed preset and its registry, which may differ from the checkout.
    let installed = files::under(&workflow, &format!("presets/{name}.toml"))?;
    let (mut preset, models) = if let Some(bytes) = files::read(&installed)? {
        (
            toml::from_slice(&bytes)?,
            Models::load_file(&files::under(&workflow, "presets/models.toml")?)?,
        )
    } else {
        (toml::from_str(&source(repo, name)?)?, Models::load(repo)?)
    };
    let apply = entry.and_then(|value| {
        ensure!(value.is_object(), "expected an override object");
        serde_json::from_value::<ModelOverride>(value)?.apply(&mut preset, &models)
    });
    if let Err(e) = apply {
        eprintln!(
            "Warning: ignoring preset-overrides.json for {name} ({e}). Using preset defaults."
        );
    }
    resolved(preset, name, &models)
}
