use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    os::windows::{ffi::OsStringExt, fs::MetadataExt, io::AsRawHandle},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFinalPathNameByHandleW, FILE_ATTRIBUTE_REPARSE_POINT,
};

const COPY_LIMIT: u64 = 50_000_000;
const RETENTION: i64 = 7 * 24 * 3600;

pub(super) fn plain(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => Err(io::Error::other(
            format!("refusing reparse point {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn within(root: &Path, relative: &str) -> io::Result<PathBuf> {
    let mut path = root.to_owned();
    if relative.contains([':', '\0']) {
        return Err(io::Error::other("invalid project-relative path"));
    }
    for part in Path::new(relative).components() {
        match part {
            Component::Normal(name) => path.push(name),
            Component::CurDir => {}
            Component::ParentDir if path != root => {
                path.pop();
            }
            _ => return Err(io::Error::other("outside project")),
        }
    }
    if path == root {
        return Err(io::Error::other("project root not allowed"));
    }
    let real = fs::canonicalize(path)?;
    if real == root || !real.starts_with(root) {
        return Err(io::Error::other("outside project"));
    }
    Ok(real)
}

// Validate the opened handle as well as the original path before reading any bytes.
fn open_inside(root: &Path, path: &Path) -> io::Result<File> {
    let f = File::open(path)?;
    let mut buf = vec![0u16; 512];
    loop {
        let len = unsafe {
            GetFinalPathNameByHandleW(f.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
        } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len >= buf.len() {
            buf.resize(len + 1, 0);
            continue;
        }
        let real = PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]));
        if !real.starts_with(root) {
            return Err(io::Error::other("opened file outside project"));
        }
        return Ok(f);
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Stamp {
    size: u64,
    modified: SystemTime,
    hash: String,
}
pub(super) type Inventory = BTreeMap<PathBuf, Stamp>;

pub(super) fn inventory(root: &Path, allowed: &[String], old: &Inventory) -> io::Result<Inventory> {
    inventory_limited(root, allowed, old, 5000)
}
fn inventory_limited(
    root: &Path,
    allowed: &[String],
    old: &Inventory,
    limit: usize,
) -> io::Result<Inventory> {
    let root = fs::canonicalize(root)?;
    let mut paths = Vec::new();
    for name in allowed {
        match within(&root, name) {
            Ok(path) => paths.push(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound || e.kind() == io::ErrorKind::Other => {}
            Err(e) => return Err(e),
        }
    }
    let mut seen = HashSet::new();
    let mut files = Inventory::new();
    let mut directories: Vec<fs::ReadDir> = Vec::new();
    while files.len() < limit {
        let path = if let Some(dir) = directories.last_mut() {
            match dir.next() {
                Some(entry) => entry?.path(),
                None => {
                    directories.pop();
                    continue;
                }
            }
        } else if let Some(path) = paths.pop() {
            path
        } else {
            break;
        };

        let real = match fs::canonicalize(&path) {
            Ok(real) => real,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if real == root || !real.starts_with(&root) || !seen.insert(real.clone()) {
            continue;
        }
        let m = fs::metadata(&real)?;
        if m.is_dir() {
            directories.push(fs::read_dir(real)?);
        } else if m.is_file() {
            let modified = m.modified()?;
            let size = m.len();
            let stamp = if size > COPY_LIMIT {
                Stamp {
                    size,
                    modified,
                    hash: String::new(),
                }
            } else if let Some(s) = old
                .get(&real)
                .filter(|s| s.size == size && s.modified == modified)
            {
                s.clone()
            } else {
                let mut hash = Sha256::new();
                io::copy(&mut open_inside(&root, &real)?.take(COPY_LIMIT), &mut hash)?;
                Stamp {
                    size,
                    modified,
                    hash: format!("{:x}", hash.finalize()),
                }
            };
            files.insert(real, stamp);
        }
    }
    Ok(files)
}

pub(super) fn snapshot(
    job: &Path,
    root: &Path,
    allowed: &[String],
    nonce: &str,
    now: i64,
) -> io::Result<PathBuf> {
    let root = fs::canonicalize(root)?;
    let base = job.join("snapshots");
    plain(&base)?;
    fs::create_dir_all(&base)?;
    let dir = base.join(nonce);
    fs::create_dir(&dir)?;
    let mut entries = Vec::new();
    for (i, name) in allowed.iter().enumerate() {
        let copy = || -> io::Result<String> {
            let path = within(&root, name)?;
            let m = fs::metadata(&path)?;
            if !m.is_file() {
                return Err(io::Error::other("directory or special file"));
            }
            if m.len() > COPY_LIMIT {
                return Err(io::Error::other("over 50 MB"));
            }
            let source = open_inside(&root, &path)?;
            let stored = format!("file-{i}");
            let target = dir.join(&stored);
            let mut dest = File::create_new(&target)?;
            let bytes = io::copy(&mut source.take(COPY_LIMIT + 1), &mut dest);
            drop(dest);
            match bytes {
                Ok(n) if n <= COPY_LIMIT => Ok(stored),
                other => {
                    fs::remove_file(target)?;
                    Err(other
                        .err()
                        .unwrap_or_else(|| io::Error::other("grew beyond size limit")))
                }
            }
        };
        entries.push(match copy() {
            Ok(file) => json!({"path":name,"stored":file}),
            Err(e) => json!({"path":name,"skipped":e.to_string()}),
        });
    }
    crate::write_json(
        &dir.join("manifest.json"),
        &json!({"nonce":nonce,"created_at":now,"files":entries}),
    )?;
    Ok(dir)
}

pub(super) fn gc(job: &Path, now: i64) -> io::Result<()> {
    let base = job.join("snapshots");
    plain(&base)?;
    if !base.exists() {
        return Ok(());
    }
    for e in fs::read_dir(&base)? {
        let e = e?;
        if !e.file_type()?.is_dir() || plain(&e.path()).is_err() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("wd-") {
            continue;
        }
        let manifest = e.path().join("manifest.json");
        plain(&manifest)?;
        let meta: serde_json::Value = crate::read_json(&manifest);
        if meta["nonce"] == name
            && meta["created_at"]
                .as_i64()
                .is_some_and(|t| now.saturating_sub(t) >= RETENTION)
        {
            fs::remove_dir_all(e.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn inventory_budget_large_files_and_compact_checkpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("many");
    fs::create_dir(&dir).unwrap();
    for i in 0..5 {
        fs::write(dir.join(i.to_string()), "hello").unwrap();
    }
    let list = inventory_limited(tmp.path(), &["many".into()], &Inventory::new(), 3).unwrap();
    assert_eq!(list.len(), 3);
    File::create(tmp.path().join("big"))
        .unwrap()
        .set_len(COPY_LIMIT + 1)
        .unwrap();
    let big = inventory(tmp.path(), &["big".into()], &Inventory::new()).unwrap();
    let stamp = big.values().next().unwrap();
    assert!(stamp.hash.is_empty());
    let wide: Inventory = (0..5000)
        .map(|i| {
            (
                PathBuf::from(format!("{}-{i}", "x".repeat(220))),
                stamp.clone(),
            )
        })
        .collect();
    let (small, digest) = super::compact(wide.clone()).unwrap();
    assert!(small.is_empty());
    assert_eq!(digest.as_ref().unwrap().len(), 64);
    assert_eq!(super::compact(wide).unwrap().1, digest);
}
