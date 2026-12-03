use serde::{Deserialize, Serialize};

macro_rules! choices {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name { $(#[serde(rename = $value)] $variant),+ }
    };
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    #[serde(
        rename = "general",
        alias = "arch",
        alias = "research",
        alias = "study",
        alias = "ai-review",
        alias = "aireview"
    )]
    General,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Workflow {
    #[serde(
        rename = "revision",
        alias = "crit",
        alias = "code",
        alias = "research",
        alias = "panel",
        alias = "policy"
    )]
    Revision,
}

choices!(Effort { Low => "low", Medium => "medium", High => "high", Xhigh => "xhigh", Max => "max" });
choices!(Trait { Auto => "auto", DebateAttack => "debate-attack", DebateDefense => "debate-defense", ImplMain => "impl-main", ImplSub => "impl-sub", ReviewMain => "review-main", ReviewSub => "review-sub", ResearchMain => "research-main", ResearchSub => "research-sub" });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Main {
    pub model: String,
    pub effort: Effort,
    pub fast: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeSlot {
    pub model: String,
    pub effort: Effort,
    #[serde(rename = "trait")]
    pub role: Trait,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GptSlot {
    pub model: String,
    pub effort: Effort,
    pub fast: bool,
    #[serde(rename = "trait")]
    pub role: Trait,
}

pub(crate) fn legacy_key(key: &str) -> bool {
    matches!(key, "research" | "study" | "air" | "profile_request") || key.ends_with("_options")
}

// With flatten, serde sends only unrecognized fields here. Discard old payloads
// of any shape, while keeping the strict check for other unknown settings.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LegacyFields;

impl<'de> Deserialize<'de> for LegacyFields {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let fields = std::collections::BTreeMap::<String, serde::de::IgnoredAny>::deserialize(d)?;
        if let Some(key) = fields.keys().find(|key| !legacy_key(key)) {
            return Err(serde::de::Error::custom(format!("unknown field {key}")));
        }
        Ok(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub mode: Mode,
    pub workflow: Workflow,
    pub main: Main,
    pub claude: Vec<ClaudeSlot>,
    pub gpt: Vec<GptSlot>,
    #[serde(flatten, skip_serializing)]
    pub(crate) _legacy: LegacyFields,
}

impl Settings {
    pub(crate) fn normalize(
        &mut self,
        models: &crate::models::Models,
        require_known: bool,
    ) -> Result<(), String> {
        models.normalize_key("claude", &mut self.main.model, require_known)?;
        models.slots(&mut self.claude, &mut self.gpt, require_known)
    }

    pub fn validate(&self) -> Result<(), String> {
        self.clone()
            .validate_with(&crate::models::Models::default())
    }

    pub(crate) fn validate_with(&mut self, models: &crate::models::Models) -> Result<(), String> {
        self.normalize(models, true)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        Self::parse_with(bytes, &crate::models::Models::default())
    }

    pub(crate) fn parse_with(bytes: &[u8], models: &crate::models::Models) -> Result<Self, String> {
        let shape: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        check_object(&shape, "settings", &["mode", "workflow"])?;
        check_object(&shape["main"], "main", &["model", "effort"])?;
        for group in ["claude", "gpt"] {
            let slots = shape[group]
                .as_array()
                .ok_or_else(|| format!("{group} must be an array"))?;
            for slot in slots {
                check_object(slot, group, &["model", "effort", "trait"])?;
            }
        }
        // Value collapses duplicate keys. Deserialize the original bytes for all
        // typed field, enum, unknown-key and duplicate-key checks.
        let mut settings: Self = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        settings.validate_with(models)?;
        Ok(settings)
    }
}

pub(crate) fn check_object(
    value: &serde_json::Value,
    name: &str,
    enums: &[&str],
) -> Result<(), String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("{name} must be an object"))?;
    for &field in enums {
        if !object.get(field).is_some_and(serde_json::Value::is_string) {
            return Err(format!("{name}.{field} must be a string"));
        }
    }
    Ok(())
}

pub fn valid_session_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn valid_open_session(id: &str) -> bool {
    id == "default" || valid_session_id(id)
}
