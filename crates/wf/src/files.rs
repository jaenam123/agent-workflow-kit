use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
// Other workspace crates enable serde_json's `preserve_order`, and feature
// unification then changes map order depending on how `wf` was built. Sort
// object keys so generated files are byte-identical in every build.
pub fn json<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    fn sorted(value: serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                Value::Object(entries.into_iter().map(|(k, v)| (k, sorted(v))).collect())
            }
            Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
            other => other,
        }
    }
    let mut bytes = serde_json::to_vec_pretty(&sorted(serde_json::to_value(value)?))?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub fn children(path: &Path) -> Result<Vec<PathBuf>> {
    let mut entries = fs::read_dir(path)
        .with_context(|| format!("reading {}", path.display()))?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}

pub fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

pub fn name(path: &Path) -> Result<&str> {
    path.file_name()
        .and_then(|v| v.to_str())
        .context("filename must be UTF-8")
}

pub fn safe_part(s: &str) -> Result<()> {
    let device = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    ensure!(
        !s.is_empty()
            && !s.ends_with(['.', ' '])
            && !s.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !s.chars().any(char::is_control)
            && !matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            && !(device.len() == 4
                && device.as_bytes()[3].is_ascii_digit()
                && (device.starts_with("COM") || device.starts_with("LPT"))),
        "invalid portable path component: {s:?}"
    );
    Ok(())
}

// Validate manifest paths before following any component under the selected root.
pub fn under(root: &Path, rel: &str) -> Result<PathBuf> {
    let mut p = root.to_owned();
    for part in rel.split('/') {
        safe_part(part)?;
        p.push(part);
        match fs::symlink_metadata(&p) {
            Ok(meta) => ensure!(!is_link(&meta), "refusing linked path {}", p.display()),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(p)
}

pub fn relative(path: &Path) -> Result<String> {
    path.components()
        .map(|c| match c {
            Component::Normal(part) => {
                let s = part.to_str().context("filename must be UTF-8")?;
                safe_part(s)?;
                Ok(s)
            }
            _ => bail!("expected relative path"),
        })
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

/// Path components for comparison. Windows paths compare case-insensitively.
fn folded(path: &Path) -> Vec<String> {
    path.components()
        .filter(|c| *c != Component::CurDir)
        .map(|c| {
            let part = c.as_os_str().to_string_lossy();
            if cfg!(windows) {
                part.to_lowercase()
            } else {
                part.into_owned()
            }
        })
        .collect()
}

/// Whether two paths name the same location (case-insensitive on Windows).
pub fn same_path(a: &Path, b: &Path) -> bool {
    folded(a) == folded(b)
}

/// The path with its existing ancestors resolved to their physical long form,
/// so an 8.3 short name and its long name compare equal. Falls back to the
/// input when nothing can be resolved.
pub fn resolved(path: &Path) -> PathBuf {
    fn inner(path: &Path) -> Option<PathBuf> {
        match fs::canonicalize(path) {
            Ok(p) => Some(without_verbatim(p)),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                Some(inner(path.parent()?)?.join(path.file_name()?))
            }
            Err(_) => None,
        }
    }
    inner(path).unwrap_or_else(|| path.to_path_buf())
}

fn without_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

/// Whether one path equals or contains the other (case-insensitive on Windows).
pub fn overlaps(a: &Path, b: &Path) -> bool {
    let (a, b) = (folded(a), folded(b));
    a.starts_with(&b) || b.starts_with(&a)
}

pub fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

static SERIAL: AtomicU64 = AtomicU64::new(0);

pub fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().context("missing parent directory")?;
    fs::create_dir_all(parent)?;
    let (tmp, mut file): (PathBuf, File) = loop {
        let tmp = parent.join(format!(
            ".wf-tmp-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let result = (|| {
        file.write_all(data)?;
        if let Ok(meta) = fs::metadata(path) {
            file.set_permissions(meta.permissions())?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result.with_context(|| format!("writing {}", path.display()))
}
