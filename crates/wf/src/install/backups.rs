use super::{acquire_lock, check_pending, Manifest};
use crate::files;
use anyhow::{ensure, Result};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

pub(super) const FORCE_MARKER: &str = ".wf-force-backup";

pub(super) fn force_protected(path: &Path) -> Result<bool> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || files::is_link(&meta) {
        return Ok(false);
    }
    match fs::symlink_metadata(path.join(FORCE_MARKER)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn report_protected(path: &Path) {
    println!("Keeping force backup {}. Review its contents and delete the directory manually when ready.", path.display());
}

pub(super) fn list_protected(home: &Path) -> Result<()> {
    for path in sets(home, true)? {
        if force_protected(&path)? {
            report_protected(&path);
        }
    }
    Ok(())
}

pub(super) fn auto_prune(home: &Path, m: &Manifest, dry: bool) {
    if !dry {
        if let Err(e) = prune_or_list(home, m, Some(3)) {
            eprintln!("warning: could not prune transaction backups: {e:#}");
        }
    }
}

/// A backup set is named by backup_dir's nanosecond timestamp and collision counter.
fn stamp(name: &str) -> Option<(u128, u64)> {
    let (time, seq) = name.split_once('-')?;
    Some((time.parse().ok()?, seq.parse().ok()?))
}

pub fn run(home: &Path, keep: Option<usize>) -> Result<()> {
    let _lock = if keep.is_some() {
        let lock = acquire_lock(home)?;
        check_pending(home)?;
        Some(lock)
    } else {
        None
    };
    let manifest = Manifest::load(home)?;
    prune_or_list(home, &manifest, keep)
}

pub(super) fn prune_or_list(home: &Path, manifest: &Manifest, keep: Option<usize>) -> Result<()> {
    let referenced: BTreeSet<_> = manifest
        .entries
        .values()
        .flat_map(|entry| &entry.replaced)
        .filter_map(|backup| {
            backup
                .path
                .strip_prefix(".wf/backups/")?
                .split_once('/')
                .map(|(dir, _)| dir)
        })
        .collect();
    let mut retained = 0;
    for path in sets(home, keep.is_none())? {
        let name = files::name(&path)?;
        let pinned = referenced.contains(name);
        let protected = force_protected(&path)?;
        let empty = fs::read_dir(&path)?.next().transpose()?.is_none();
        match keep {
            None if !empty || pinned => println!(
                "{name}{}{}",
                if protected {
                    " (force backup; retain for manual review)"
                } else {
                    ""
                },
                if pinned { " (referenced)" } else { "" }
            ),
            Some(n) if !pinned && !protected && (empty || retained >= n) => {
                super::remove_tree(&path)?;
                println!("removed {name}");
            }
            Some(_) if !empty && !protected => retained += 1,
            _ => {}
        }
    }
    Ok(())
}

fn sets(home: &Path, include_unmarked: bool) -> Result<Vec<PathBuf>> {
    let root = files::under(home, ".wf/backups")?;
    let mut sets = Vec::new();
    if root.try_exists()? {
        let own_root = super::is_marked_dir(&root)?;
        for path in files::children(&root)? {
            if let Some(id) = files::name(&path).ok().and_then(stamp) {
                let meta = fs::symlink_metadata(&path)?;
                if meta.is_dir()
                    && !files::is_link(&meta)
                    && (include_unmarked || own_root || super::is_marked_dir(&path)?)
                {
                    sets.push((id, path));
                }
            }
        }
    }
    sets.sort_unstable_by(|a, b| b.cmp(a));
    Ok(sets.into_iter().map(|(_, path)| path).collect())
}

pub(super) fn check_receipt_age(home: &Path, receipt: &Path) -> Result<()> {
    let issued = fs::metadata(receipt)?.modified()?;
    let nanos = issued.duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    for path in sets(home, true)? {
        let created = fs::metadata(&path)?.created();
        ensure!(
            !created.is_ok_and(|time| time > issued)
                && !stamp(files::name(&path)?).is_some_and(|(time, _)| time > nanos),
            "purge refused: backup set {} is newer than the clean-uninstall receipt",
            path.display()
        );
    }
    Ok(())
}

// Publish the new receipt paths with the transaction. The old originals stay
// available until that manifest commits, including across an interrupted write.
pub(super) fn preserve_references(home: &Path, m: &mut Manifest, uninstall: bool) -> Result<()> {
    if m.entries.values().all(|e| e.replaced.is_empty()) {
        return Ok(());
    }
    let retiring = sets(home, false)?
        .into_iter()
        .filter(|p| {
            !p.join(FORCE_MARKER).exists()
                && fs::read_dir(p).is_ok_and(|mut it| it.next().is_some())
        })
        .skip(2)
        .map(|p| Ok(files::name(&p)?.to_owned()))
        .collect::<Result<BTreeSet<_>>>()?;
    for backup in m.entries.values_mut().flat_map(|entry| &mut entry.replaced) {
        let Some(relative) = backup.path.strip_prefix(".wf/backups/") else {
            continue;
        };
        if relative
            .split_once('/')
            .is_some_and(|(stamp, _)| retiring.contains(stamp))
        {
            let archived = format!(".wf/backups/originals/{relative}");
            let Some(bytes) = files::read(&files::under(home, &backup.path)?)? else {
                if uninstall {
                    eprintln!(
                        "warning: missing original backup for retained entry: {}",
                        backup.path
                    );
                    continue;
                }
                anyhow::bail!("missing original backup {}", backup.path);
            };
            ensure!(
                files::hash(&bytes) == backup.sha256,
                "original backup hash mismatch: {}",
                backup.path
            );
            let dest = files::under(home, &archived)?;
            if let Some(existing) = files::read(&dest)? {
                ensure!(existing == bytes, "archived original differs: {archived}");
            } else {
                files::atomic_write(&dest, &bytes)?;
            }
            backup.path = archived;
        }
    }
    Ok(())
}

pub(super) fn release_restored(home: &Path, original: &BackupToRelease) -> Result<()> {
    let base = files::under(home, ".wf/backups/originals")?;
    let archived = files::under(home, &original.archive)?;
    let dest = &original.destination;
    let matches = |path| -> Result<bool> {
        Ok(files::read(path)?.is_some_and(|b| files::hash(&b) == original.digest))
    };
    if archived.starts_with(&base) && matches(dest)? && matches(&archived)? {
        fs::remove_file(&archived)?;
        for dir in archived
            .ancestors()
            .skip(1)
            .take_while(|p| p.starts_with(&base))
        {
            match fs::remove_dir(dir) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => break,
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

pub(super) struct BackupToRelease {
    pub archive: String,
    pub destination: PathBuf,
    pub digest: String,
}
