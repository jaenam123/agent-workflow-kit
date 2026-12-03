use crate::files;
use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

struct Rule {
    name: String,
    regex: Regex,
    home: bool,
}
impl Rule {
    fn hits(&self, line: &str) -> bool {
        self.regex
            .captures_iter(line)
            .any(|m| !self.home || !matches!(m.get(1).map(|v| v.as_str()), Some("USER" | "you")))
    }
}

fn visit(path: &Path, root_target: &Path, paths: &mut BTreeSet<PathBuf>) -> Result<()> {
    let meta = fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if files::is_link(&meta) {
        return Ok(());
    }
    if path.starts_with(root_target) {
        return Ok(());
    }
    if meta.is_dir() {
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| matches!(n, ".git" | "node_modules"))
        {
            return Ok(());
        }
        for child in files::children(path)? {
            visit(&child, root_target, paths)?;
        }
    } else if meta.is_file() {
        paths.insert(path.to_owned());
    }
    Ok(())
}
fn tracked_files(dir: &Path, paths: &mut BTreeSet<PathBuf>) -> Result<()> {
    ensure!(
        dir.is_dir(),
        "--tracked requires a Git working directory: {}",
        dir.display()
    );
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .output()
        .context("cannot run git for --tracked (is Git installed?)")?;
    ensure!(
        output.status.success(),
        "git ls-files in {} failed: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let dir = fs::canonicalize(dir)?;
    'entry: for raw in output
        .stdout
        .split(|b| *b == 0)
        .filter(|raw| !raw.is_empty())
    {
        #[cfg(unix)]
        let relative =
            Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(raw));
        #[cfg(not(unix))]
        let relative = Path::new(std::str::from_utf8(raw).context("invalid Git path encoding")?);
        let mut path = dir.clone();
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            let std::path::Component::Normal(name) = part else {
                anyhow::bail!("unexpected non-relative Git path");
            };
            path.push(name);
            match fs::symlink_metadata(&path) {
                Ok(meta) if files::is_link(&meta) => continue 'entry,
                Ok(meta) if meta.is_file() && parts.peek().is_none() => {
                    paths.insert(path);
                    continue 'entry;
                }
                Ok(meta) if !meta.is_dir() => continue 'entry,
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue 'entry,
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

pub fn scan(
    repo: &Path,
    paths: &[PathBuf],
    denylist: Option<&Path>,
    tracked: bool,
) -> Result<bool> {
    let mut rules = Vec::new();
    for (name, pattern) in [
        ("api-key", r"sk-[A-Za-z0-9_-]{20,}"),
        ("github-token", r"ghp_[A-Za-z0-9]{30,}"),
        ("github-fine-grained", r"github_pat_[A-Za-z0-9_]{20,}"),
        ("github-access-token", r"gh[ousr]_[A-Za-z0-9]{20,}"),
        ("slack-token", r"xox[abprs]-[A-Za-z0-9-]{10,}"),
        ("google-api-key", r"AIza[0-9A-Za-z_-]{35}"),
        ("aws-key", r"AKIA[0-9A-Z]{16}"),
        ("private-key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
        (
            "home-path",
            r"(?i:(?:[a-z]:[\\/]+Users[\\/]+|/(?:Users|home)/))([\p{L}\p{N}._ -]+)[\\/]",
        ),
    ] {
        rules.push(Rule {
            name: name.into(),
            regex: Regex::new(pattern)?,
            home: name == "home-path",
        });
    }
    if let Some(path) = denylist {
        for (i, line) in fs::read_to_string(repo.join(path))?.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let name = format!("denylist-{}", i + 1);
            let regex = Regex::new(line)
                .map_err(|_| anyhow::anyhow!("invalid regex on denylist line {}", i + 1))?;
            rules.push(Rule {
                name,
                regex,
                home: false,
            });
        }
    }
    let mut all = BTreeSet::new();
    let base = fs::canonicalize(repo)?;
    let root_target = base.join("target");
    for path in paths {
        let p = base.join(path);
        if files::is_link(&fs::symlink_metadata(&p)?) {
            continue;
        }
        if tracked {
            tracked_files(&p, &mut all)?;
        } else {
            visit(&fs::canonicalize(p)?, &root_target, &mut all)?;
        }
    }
    let mut clean = true;
    for p in all {
        let label = p.strip_prefix(&base).unwrap_or(&p).to_string_lossy();
        let label = if rules.iter().any(|r| r.hits(&label)) {
            "[redacted-path]"
        } else {
            &label
        };
        let bytes = fs::read(&p)?;
        let Some(text) = std::str::from_utf8(&bytes)
            .ok()
            .filter(|_| !bytes.contains(&0))
        else {
            println!("{label}: skipped-binary-or-non-utf8");
            continue;
        };
        for (i, line) in text.lines().enumerate() {
            for rule in &rules {
                if rule.hits(line) {
                    println!("{label}:{}: {}", i + 1, rule.name);
                    clean = false;
                }
            }
        }
    }
    Ok(clean)
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Fingerprint {
    sha256: String,
    size: u64,
}
fn fingerprint(b: &[u8]) -> Fingerprint {
    Fingerprint {
        sha256: files::hash(b),
        size: b.len() as u64,
    }
}
fn freeze_key(base: &Path, input: &Path, absolute: bool) -> Result<String> {
    if let Ok(p) = input.strip_prefix(base) {
        return Ok(p
            .to_str()
            .context("path must be UTF-8")?
            .replace(std::path::MAIN_SEPARATOR, "/"));
    }
    ensure!(
        absolute,
        "input outside repository; use --absolute to include it"
    );
    let path = input
        .to_str()
        .context("path must be UTF-8")?
        .replace(std::path::MAIN_SEPARATOR, "/");
    #[cfg(windows)]
    let path = if let Some(unc) = path.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else {
        path.trim_start_matches("//?/").to_owned()
    };
    Ok(path)
}

pub fn freeze(repo: &Path, paths: &[PathBuf], out: &Path, absolute: bool) -> Result<()> {
    let base = fs::canonicalize(repo)?;
    let output = fs::canonicalize(out).ok();
    let mut entries = BTreeMap::new();
    for p in paths {
        let input = fs::canonicalize(repo.join(p))?;
        ensure!(
            Some(&input) != output.as_ref(),
            "output cannot also be an input"
        );
        entries.insert(
            freeze_key(&base, &input, absolute)?,
            fingerprint(&fs::read(input)?),
        );
    }
    files::atomic_write(out, &files::json(&entries)?)
}

pub fn check(repo: &Path, manifest: &Path, absolute: bool) -> Result<bool> {
    let base = fs::canonicalize(repo)?;
    let entries: BTreeMap<String, Fingerprint> = serde_json::from_slice(&fs::read(manifest)?)?;
    let mut clean = true;
    for (key, expected) in entries {
        let p = Path::new(&key);
        ensure!(
            absolute
                || (!p.is_absolute()
                    && !p.components().any(|c| matches!(
                        c,
                        std::path::Component::ParentDir
                            | std::path::Component::Prefix(_)
                            | std::path::Component::RootDir
                    ))),
            "external manifest path; use --absolute"
        );
        let matches = match fs::canonicalize(base.join(p)) {
            Ok(input) => {
                freeze_key(&base, &input, absolute)?;
                fingerprint(&fs::read(input)?) == expected
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        if !matches {
            eprintln!("changed or missing: {key}");
            clean = false;
        }
    }
    Ok(clean)
}
