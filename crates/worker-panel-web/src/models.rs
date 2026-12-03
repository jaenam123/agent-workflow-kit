use crate::settings::{ClaudeSlot, GptSlot};
use serde::Serialize;
use std::{collections::BTreeMap, fs, io, path::Path};

type Choices = BTreeMap<String, String>;

#[derive(Serialize)]
pub(crate) struct Models {
    pub claude: Choices,
    pub gpt: Choices,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'static str>,
}

impl Default for Models {
    fn default() -> Self {
        Self::parse(include_str!("../../../core/presets/models.toml"))
            .expect("invalid bundled model registry")
    }
}

impl Models {
    fn parse(source: &str) -> Option<Self> {
        let mut tables = BTreeMap::new();
        let mut current = "";
        let trim = |c| matches!(c, ' ' | '\t');
        for raw in source.strip_prefix('\u{feff}').unwrap_or(source).lines() {
            let line = raw.trim_matches(trim);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if matches!(line, "[claude]" | "[gpt]") {
                if tables.insert(line, Choices::new()).is_some() {
                    return None;
                }
                current = line;
                continue;
            }
            let (key, rest) = line.split_once('=')?;
            let key = key.trim_end_matches(trim);
            let (id, tail) = rest
                .trim_start_matches(trim)
                .strip_prefix('"')?
                .split_once('"')?;
            let tail = tail.trim_start_matches(trim);
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                || !id.as_bytes().first()?.is_ascii_alphanumeric()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:[]-".contains(&b))
                || !(tail.is_empty() || tail.starts_with('#'))
            {
                return None;
            }
            if tables
                .get_mut(current)?
                .insert(key.into(), id.into())
                .is_some()
            {
                return None;
            }
        }
        Some(Self {
            claude: tables.remove("[claude]")?,
            gpt: tables.remove("[gpt]")?,
            warning: None,
        })
    }

    pub fn load(home: &Path) -> Self {
        let path = home.join("presets/models.toml");
        let warning = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Self::default(),
            Ok(meta) if meta.is_file() => {
                if let Ok(text) = fs::read_to_string(path)
                    && let Some(registry) = Self::parse(&text)
                {
                    return registry;
                }
                "models.toml을 읽을 수 없거나 형식이 잘못되어 기본 모델 목록을 사용합니다."
            }
            _ => "models.toml을 읽을 수 없어 기본 모델 목록을 사용합니다.",
        };
        Self {
            warning: Some(warning),
            ..Self::default()
        }
    }

    pub fn key<'a>(&'a self, provider: &str, key: &str) -> Result<&'a str, String> {
        let choices = if provider == "claude" {
            &self.claude
        } else {
            &self.gpt
        };
        let canonical = if choices.contains_key(key) {
            key
        } else {
            match (provider, key) {
                ("claude", "fable") => "opus",
                ("gpt", "astra") => "high",
                ("gpt", "sol" | "terra") => "mid",
                ("gpt", "luna") => "low",
                _ => key,
            }
        };
        choices
            .get_key_value(canonical)
            .map(|(k, _)| k.as_str())
            .ok_or_else(|| {
                format!(
                    "unknown {provider} model {key}. Valid keys: {}",
                    choices.keys().cloned().collect::<Vec<_>>().join(", ")
                )
            })
    }

    pub fn normalize_key(
        &self,
        provider: &str,
        key: &mut String,
        require_known: bool,
    ) -> Result<(), String> {
        match self.key(provider, key) {
            Ok(canonical) => *key = canonical.to_owned(),
            Err(e) if require_known => return Err(e),
            Err(_) => (), // Keep the saved key visible so the user can replace it.
        }
        Ok(())
    }

    pub fn slots(
        &self,
        claude: &mut [ClaudeSlot],
        gpt: &mut [GptSlot],
        require_known: bool,
    ) -> Result<(), String> {
        if claude.len() > 6 {
            return Err("claude must contain 0..6 slots".into());
        }
        if gpt.len() > 8 {
            return Err("gpt must contain 0..8 slots".into());
        }
        for slot in claude {
            self.normalize_key("claude", &mut slot.model, require_known)?;
        }
        for slot in gpt {
            self.normalize_key("gpt", &mut slot.model, require_known)?;
        }
        Ok(())
    }
}
