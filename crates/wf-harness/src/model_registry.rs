use std::{collections::BTreeMap, io};

// Independent of the editable registry, including when building wf from source.
pub(crate) const BUILTIN: &[u8] = br#"[claude]
opus = "opus"
sonnet = "sonnet"
haiku = "haiku"
[gpt]
high = "gpt-6.2-astra"
mid = "gpt-6.2-sol"
low = "gpt-6-luna"
"#;
pub(crate) type Models = BTreeMap<String, String>;

pub(crate) struct Registry {
    pub claude: Models,
    pub gpt: Models,
}

impl Registry {
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let source = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
            .map_err(|_| "invalid UTF-8".to_owned())?;
        let mut tables = BTreeMap::new();
        let mut entries = None;
        for (index, raw) in source.lines().enumerate() {
            let line = raw.trim_matches([' ', '\t']);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let invalid = || format!("invalid entry on line {}", index + 1);
            if matches!(line, "[claude]" | "[gpt]") {
                let std::collections::btree_map::Entry::Vacant(table) = tables.entry(line) else {
                    return Err(invalid());
                };
                entries = Some(table.insert(Models::new()));
                continue;
            }
            let table = entries.as_deref_mut().ok_or_else(invalid)?;
            let (key, value) = line.split_once('=').ok_or_else(invalid)?;
            let key = key.trim_end_matches([' ', '\t']);
            let value = value
                .split('#')
                .next()
                .unwrap_or("")
                .trim_matches([' ', '\t']);
            let id = value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .ok_or_else(invalid)?;
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                || !id.starts_with(|c: char| c.is_ascii_alphanumeric())
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._:[]-".contains(&c))
                || table.insert(key.into(), id.into()).is_some()
            {
                return Err(invalid());
            }
        }
        Ok(Self {
            claude: tables.remove("[claude]").ok_or("missing [claude]")?,
            gpt: tables.remove("[gpt]").ok_or("missing [gpt]")?,
        })
    }

    pub fn from_file(file: Result<&[u8], &io::Error>) -> (Self, Option<String>) {
        let error = match file {
            Ok(bytes) => match Self::parse(bytes) {
                Ok(registry) => return (registry, None),
                Err(error) => Some(error),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => Some(error.to_string()),
        };
        (
            Self::parse(BUILTIN).expect("invalid bundled model registry"),
            error.map(|e| format!("Warning: models.toml ({e}). Using built-in model defaults.")),
        )
    }

    pub fn lookup(&self, provider: &str, key: &str) -> Option<(&String, &String)> {
        let models = match provider {
            "claude" => &self.claude,
            "gpt" => &self.gpt,
            _ => return None,
        };
        models.get_key_value(key).or_else(|| {
            models.get_key_value(match (provider, key) {
                ("claude", "fable") => "opus",
                ("gpt", "astra") => "high",
                ("gpt", "sol" | "terra") => "mid",
                ("gpt", "luna") => "low",
                _ => return None,
            })
        })
    }
}
