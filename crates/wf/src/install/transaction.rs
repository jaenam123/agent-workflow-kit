use super::effects::Action;
use super::{backup_dir, replace, Backup, Manifest, MANIFEST};
use crate::files;
#[cfg(test)]
use anyhow::bail;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::{fs, path::Path};

pub(super) const PENDING: &str = ".wf/pending-manifest.json";
pub(super) const RECOVERY: &str =
    "pending transaction: run wf recover with the same --home and host environment";

#[derive(Serialize, Deserialize)]
struct FileRecord {
    path: String,
    before: Option<String>,
    after: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rollback_only: bool,
}

#[derive(Serialize, Deserialize)]
struct Journal {
    state: String,
    old: Option<serde_json::Value>,
    new: Option<serde_json::Value>,
    backup_dir: String,
    changes: Vec<FileRecord>,
    #[serde(default)]
    commands: Vec<Action>,
    #[serde(default)]
    completed_commands: usize,
    #[serde(default)]
    active: Option<usize>,
    #[serde(default)]
    applied: Option<Vec<usize>>,
    #[serde(default)]
    uninstall: bool,
    #[serde(default)]
    rolling_back: bool,
    #[serde(default)]
    created_dirs: BTreeSet<String>,
}

fn serialize(m: &Manifest) -> Result<Option<Vec<u8>>> {
    if m.entries.is_empty() && !m.external.owns_host_items() {
        Ok(None)
    } else {
        Ok(Some(files::json(m)?))
    }
}

pub(super) fn check_pending(home: &Path) -> Result<()> {
    ensure!(!files::under(home, PENDING)?.try_exists()?, "{RECOVERY}");
    Ok(())
}

pub(super) struct Change {
    pub path: String,
    before: Option<Vec<u8>>,
    pub(super) after: Option<Vec<u8>>,
    save_original: bool,
    protected: bool,
}
impl Change {
    pub fn snapshot(plan: &mut Vec<Self>, path: &str, bytes: Vec<u8>) {
        plan.push(Self {
            path: path.into(),
            before: Some(bytes.clone()),
            after: Some(bytes),
            save_original: false,
            protected: false,
        });
    }
    pub fn push(
        plan: &mut Vec<Self>,
        path: &str,
        before: Option<Vec<u8>>,
        after: Option<Vec<u8>>,
        save_original: bool,
    ) {
        Self::push_replacement(plan, path, before, after, save_original, false);
    }

    pub fn push_replacement(
        plan: &mut Vec<Self>,
        path: &str,
        before: Option<Vec<u8>>,
        after: Option<Vec<u8>>,
        save_original: bool,
        forced_conflict: bool,
    ) {
        let protected = forced_conflict && before.is_some() && before != after;
        if before != after || save_original {
            plan.push(Self {
                path: path.into(),
                before,
                after,
                save_original,
                protected,
            });
        }
    }
}

fn apply(home: &Path, m: &Manifest, c: &Change, undo: bool) -> Result<()> {
    let p = m.roots.path(home, &c.path)?;
    let (expected, next) = if undo {
        (&c.after, &c.before)
    } else {
        (&c.before, &c.after)
    };
    ensure!(
        files::read(&p)? == *expected,
        "file changed during transaction: {}",
        c.path
    );
    if expected != next {
        replace(&p, next.as_deref())?;
    }
    Ok(())
}

pub(super) fn with_effects(
    home: &Path,
    m: &mut Manifest,
    plan: Vec<Change>,
    dry: bool,
    actions: &[super::effects::Action],
    verbose: bool,
) -> Result<()> {
    transact(home, m, plan, Report { dry, verbose }, actions, None, apply)
}

pub(super) fn uninstall(
    home: &Path,
    m: &mut Manifest,
    plan: Vec<Change>,
    dry: bool,
    actions: &[Action],
    warnings: &mut Vec<String>,
    verbose: bool,
) -> Result<()> {
    transact(
        home,
        m,
        plan,
        Report { dry, verbose },
        actions,
        Some(warnings),
        apply,
    )
}

#[derive(Default)]
struct Report {
    dry: bool,
    verbose: bool,
}

fn transact(
    home: &Path,
    m: &mut Manifest,
    mut plan: Vec<Change>,
    report: Report,
    actions: &[super::effects::Action],
    mut warnings: Option<&mut Vec<String>>,
    write: impl Fn(&Path, &Manifest, &Change, bool) -> Result<()>,
) -> Result<()> {
    let manifest_path = files::under(home, MANIFEST)?;
    let old = files::read(&manifest_path)?;
    if actions.is_empty() && plan.is_empty() && serialize(m)? == old {
        return Ok(());
    }
    if report.dry {
        for c in plan {
            println!(
                "would {} {}",
                if c.after.is_some() { "write" } else { "remove" },
                m.roots.path(home, &c.path)?.display()
            );
            if report.verbose && c.before.is_some() {
                println!("would back up {}", c.path);
            }
        }
        println!("would acquire install.lock, create transaction backups, write {PENDING}, update {MANIFEST}, and remove the journal");
        return Ok(());
    }
    check_pending(home)?;
    if let Err(e) = super::backups::preserve_references(home, m, warnings.is_some()) {
        // Retained manifest references already pin their sets against pruning.
        if warnings.is_none() {
            return Err(e);
        }
        eprintln!("warning: could not archive retained backup references: {e:#}");
    }
    let backup = backup_dir(home)?;
    // Until the journal is published no destination has been changed.
    struct UnpublishedSet<'a>(Option<&'a Path>);
    impl Drop for UnpublishedSet<'_> {
        fn drop(&mut self) {
            if let Some(path) = self.0 {
                if let Err(e) = fs::remove_dir_all(path) {
                    eprintln!(
                        "warning: could not discard unused backup {}: {e}",
                        path.display()
                    );
                }
            }
        }
    }
    let mut unpublished = UnpublishedSet(Some(&backup));
    let rel = files::relative(backup.strip_prefix(home)?)?;
    let mut created_dirs = BTreeSet::new();
    for c in &plan {
        if c.before.is_none() && c.after.is_some() {
            let mut parent = c.path.as_str();
            while let Some((key, _)) = parent.rsplit_once('/') {
                if !super::owned_directory(key) || m.roots.path(home, key)?.try_exists()? {
                    break;
                }
                created_dirs.insert(key.to_owned());
                parent = key;
            }
        }
        if c.save_original {
            let b = c.before.as_ref().context("missing bytes for original")?;
            m.entries
                .get_mut(&c.path)
                .context("missing original owner")?
                .replaced
                .push(Backup {
                    path: format!("{rel}/{}", c.path),
                    sha256: files::hash(b),
                });
        }
    }
    m.directories.extend(created_dirs.iter().cloned());
    let after = serialize(m)?;
    let previous: Option<serde_json::Value> =
        old.as_deref().map(serde_json::from_slice).transpose()?;
    let next: Option<serde_json::Value> =
        after.as_deref().map(serde_json::from_slice).transpose()?;
    if !actions.is_empty() || old != after {
        plan.push(Change {
            path: MANIFEST.into(),
            before: old,
            after,
            save_original: false,
            protected: false,
        });
    }
    let mut changes = Vec::new();
    let mut saved = 0;
    let mut force_backup = false;
    for c in &plan {
        let dest = m.roots.path(home, &c.path)?;
        ensure!(
            files::read(&dest)? == c.before,
            "file changed during planning: {}",
            c.path
        );
        let before_hash = c.before.as_deref().map(files::hash);
        let mut rollback_only = false;
        if let Some(before) = &c.before {
            let prior = previous.as_ref().and_then(|m| m["entries"].get(&c.path));
            rollback_only = c.path == MANIFEST
                || !c.save_original
                    && prior.is_some_and(|e| {
                        !matches!(
                            e["kind"].as_str(),
                            Some("rules" | "hooks" | "codex_mcp" | "t3_settings")
                        ) && e["sha256"].as_str() == before_hash.as_deref()
                    });
            if rollback_only {
                // atomic_write replaces the destination inode. Keep its former
                // contents reachable for recovery without copying large payloads.
                let p = files::under(&backup, &format!("rollback/{}", c.path))?;
                fs::create_dir_all(p.parent().unwrap())?;
                if fs::hard_link(&dest, &p).is_err() {
                    files::atomic_write(&p, before)?;
                }
            } else {
                let p = files::under(&backup, &c.path)?;
                files::atomic_write(&p, before)?;
                saved += 1;
                force_backup |= c.protected;
                if report.verbose {
                    eprintln!("backup: {}", p.display());
                }
            }
        }
        changes.push(FileRecord {
            path: c.path.clone(),
            before: before_hash,
            after: c.after.as_deref().map(files::hash),
            rollback_only,
        });
    }
    if saved > 0 {
        if !super::is_marked_dir(backup.parent().unwrap())? {
            files::atomic_write(&backup.join(super::OWNER_MARKER), super::OWNER_BYTES)?;
        }
        if force_backup {
            files::atomic_write(&backup.join(super::backups::FORCE_MARKER), b"force\n")?;
        }
        eprintln!("backed up {saved} files to {}", backup.display());
    }
    let journal = files::under(home, PENDING)?;
    let mut record = Journal {
        state: "pending".into(),
        old: previous,
        new: next,
        backup_dir: rel,
        changes,
        commands: actions.to_vec(),
        completed_commands: 0,
        active: None,
        applied: Some(Vec::new()),
        uninstall: warnings.is_some(),
        rolling_back: false,
        created_dirs,
    };
    let checkpoint = |record: &Journal| files::atomic_write(&journal, &files::json(record)?);
    checkpoint(&record)?;
    unpublished.0 = None;
    for i in 0..plan.len() {
        let result = (|| {
            if plan[i].path == MANIFEST {
                for (n, action) in actions.iter().enumerate() {
                    record.active = Some(n);
                    checkpoint(&record)?;
                    let mut partial = false;
                    match action.run(home, m, &mut partial, warnings.as_deref_mut()) {
                        Ok(true) => record.applied.as_mut().unwrap().push(n),
                        Ok(false) => (),
                        Err(e) => {
                            if !partial {
                                record.active = None;
                            }
                            if let Some(list) = warnings.as_mut() {
                                list.push(format!("{}: {e:#}", action.label()));
                            } else {
                                return Err(e.context(action.label()));
                            }
                        }
                    }
                    plan[i].after = serialize(m)?;
                    record.new = plan[i]
                        .after
                        .as_deref()
                        .map(serde_json::from_slice)
                        .transpose()?;
                    record.changes[i].after = plan[i].after.as_deref().map(files::hash);
                    record.completed_commands = n + 1;
                    record.active = None;
                    checkpoint(&record)?;
                }
            }
            write(home, m, &plan[i], false)
        })();
        if let Err(err) = result {
            // Once an uninstall has removed a registration, finish manifest publication
            // on recovery rather than recreating an external item from its digest.
            if record.uninstall && record.completed_commands > 0 {
                return Err(err.context(RECOVERY));
            }
            record.rolling_back = true;
            checkpoint(&record).context(RECOVERY)?;
            let mut failures = Vec::new();
            if let Some(n) = record.active {
                if let Err(e) = actions[n].undo(home, m, true) {
                    failures.push(format!("{}: {e:#}", actions[n].label()));
                }
            }
            for &n in record.applied.as_ref().unwrap().iter().rev() {
                if let Err(e) = actions[n].undo(home, m, false) {
                    failures.push(format!("{}: {e:#}", actions[n].label()));
                }
            }
            for prev in plan[..i].iter().rev() {
                if let Err(e) = write(home, m, prev, true) {
                    failures.push(format!("{}: {e:#}", prev.path));
                }
            }
            cleanup_dirs(home, m, &record, &mut failures)?;
            ensure!(
                failures.is_empty(),
                "{err:#}; rollback failures:\n{}\n{RECOVERY}",
                failures.join("\n")
            );
            release_force_marker(&backup).context(RECOVERY)?;
            fs::remove_file(&journal).context(RECOVERY)?;
            clear_rollback_images(&backup, &record)?;
            return Err(err);
        }
        #[cfg(test)]
        if i == 0 && std::env::var_os("WF_TEST_INTERRUPT_INSTALL").is_some() {
            std::process::exit(86);
        }
    }
    commit_dependencies(home, m, actions);
    fs::remove_file(journal).context(RECOVERY)?;
    clear_rollback_images(&backup, &record)?;
    #[cfg(windows)]
    if record.applied.iter().flatten().any(|&n| {
        matches!(
            actions[n],
            Action::Registry {
                setting: super::effects::Setting::T3Telemetry | super::effects::Setting::T3Otel,
                ..
            }
        )
    }) && super::effects::fixture_executable().is_ok_and(|fixture| !fixture)
    {
        super::effects::broadcast_environment();
    }
    Ok(())
}

fn commit_dependencies(home: &Path, m: &Manifest, actions: &[Action]) {
    if m.external.npm_lock.is_some() {
        for action in actions {
            if let Action::Npm { displaced, .. } = action {
                super::effects::clean_displaced(home, &m.roots, *displaced);
            }
        }
    }
}

fn release_force_marker(backup: &Path) -> Result<()> {
    match fs::remove_file(backup.join(super::backups::FORCE_MARKER)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn clear_rollback_images(backup: &Path, record: &Journal) -> Result<()> {
    if record.changes.iter().any(|c| c.rollback_only) {
        let staging = files::under(backup, "rollback")?;
        if staging.try_exists()? {
            fs::remove_dir_all(staging)?;
        }
    }
    if let Err(e) = fs::remove_dir(backup) {
        if !matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
        ) {
            return Err(e.into());
        }
    }
    Ok(())
}

fn cleanup_dirs(
    home: &Path,
    m: &Manifest,
    record: &Journal,
    failures: &mut Vec<String>,
) -> Result<()> {
    let dirs = record
        .created_dirs
        .iter()
        .map(|key| {
            let prefix = format!("{key}/");
            ensure!(
                super::owned_directory(key)
                    && record.changes.iter().any(|r| r.path.starts_with(&prefix)),
                "invalid journal directory {key}"
            );
            m.roots.path(home, key)
        })
        .collect::<Result<Vec<_>>>()?;
    super::remove_directories(dirs, false, failures);
    Ok(())
}

/// List possible remnants without running journal commands or applying file changes.
pub fn abandon(home: &Path, yes: bool) -> Result<()> {
    let journal = files::under(home, PENDING)?;
    if !journal.try_exists()? {
        println!("No pending transaction.");
        return Ok(());
    }
    let _lock = yes.then(|| super::acquire_lock(home)).transpose()?;
    let record: Journal =
        serde_json::from_slice(&fs::read(&journal)?).context("invalid pending journal")?;
    let roots: super::Roots = serde_json::from_value(
        record
            .new
            .as_ref()
            .or(record.old.as_ref())
            .context("journal missing manifest roots")?["roots"]
            .clone(),
    )?;
    roots.validate(home)?;
    // These paths are displayed only. A missing or replaced destination may
    // itself be the reason automatic recovery failed.
    let display_path = |key: &str| -> Result<std::path::PathBuf> {
        for part in key.split('/') {
            files::safe_part(part)?;
        }
        let (root, suffix) = roots.split(home, key);
        Ok(root.join(suffix.replace('/', std::path::MAIN_SEPARATOR_STR)))
    };
    let backup = journal_backup(home, &record)?;
    println!("Inspect these possible leftovers before manual cleanup:");
    for change in &record.changes {
        let dest = display_path(&change.path)?;
        if change.before.is_some() {
            println!(
                "{}: compare with {} and restore the desired content.",
                dest.display(),
                if change.rollback_only {
                    backup.join("rollback")
                } else {
                    backup.clone()
                }
                .join(&change.path)
                .display()
            );
        } else {
            println!(
                "{}: remove the transaction-created file or its managed entries if present.",
                dest.display()
            );
        }
    }
    for directory in &record.created_dirs {
        println!("{}: remove if empty.", display_path(directory)?.display());
    }
    for action in &record.commands {
        match action {
            Action::AddClaude { .. } | Action::RemoveClaude { .. } => println!(
                "Claude MCP in {}: inspect with claude mcp get pipeline_workers. To remove the kit registration run claude mcp remove pipeline_workers -s user with the recorded Claude configuration.", roots.claude.display()
            ),
            Action::Registry { setting: super::effects::Setting::Plugin, .. } => println!(
                "HKCU\\Environment\\CLAUDE_CODE_PLUGIN_DIRS: in the user environment editor remove only {} if present.", display_path(super::runtime::PLUGIN)?.display()
            ),
            Action::Registry { setting, .. } => println!("Inspect HKCU\\{}\\{} and restore its previous value if unchanged.", setting.key(), setting.name()),
            Action::Npm { displaced, .. } => {
                let modules = display_path(super::runtime::MODULES)?;
                println!("{}: inspect the dependency tree and remove dependencies created by this transaction.", modules.display());
                let mut paths: BTreeSet<_> = displaced.map(|s| super::effects::displaced_path(&modules, s)).into_iter().collect();
                if let Ok(children) = roots.path(home, ".wf/bridge").and_then(|p| files::children(&p)) {
                    paths.extend(children.into_iter().filter(|p| super::effects::displaced_stamp(p).is_some()));
                }
                for path in paths {
                    println!("{}: inspect the displaced tree and restore any desired dependencies manually.", path.display());
                }
            }
        }
    }
    if yes {
        if backup.try_exists()? {
            files::atomic_write(
                &files::under(&backup, super::backups::FORCE_MARKER)?,
                b"abandoned\n",
            )?;
            println!(
                "Keeping abandoned backup set {} for manual review.",
                backup.display()
            );
        }
        fs::remove_file(journal)?;
        println!("Abandoned the pending transaction.");
    } else {
        println!("To clear the journal, run wf recover --abandon --yes with the same --home.");
    }
    Ok(())
}

fn journal_backup(home: &Path, record: &Journal) -> Result<std::path::PathBuf> {
    let stamp = record
        .backup_dir
        .strip_prefix(".wf/backups/")
        .context("invalid journal backup directory")?;
    files::safe_part(stamp)?;
    files::under(home, &record.backup_dir)
}

/// Finish a published transaction or restore verified before-images. All paths and
/// backups are checked before recovery mutates the first item.
pub fn recover(home: &Path) -> Result<()> {
    let _lock = super::acquire_lock(home)?;
    let journal = files::under(home, PENDING)?;
    let Some(bytes) = files::read(&journal)? else {
        println!("No pending transaction.");
        return Ok(());
    };
    let mut record: Journal = serde_json::from_slice(&bytes).context("invalid pending journal")?;
    ensure!(
        record.state == "pending" && record.completed_commands <= record.commands.len(),
        "invalid journal state"
    );
    let backup = journal_backup(home, &record)?;
    let parse = |v: &serde_json::Value| Manifest::parse(home, &serde_json::to_vec(v)?);
    let old = record.old.as_ref().map(parse).transpose()?;
    let new = record.new.as_ref().map(parse).transpose()?;
    let owned = |key: &str| {
        old.iter()
            .chain(new.iter())
            .any(|m| m.entries.contains_key(key))
    };
    let roots = new
        .as_ref()
        .or(old.as_ref())
        .context("journal missing manifest roots")?
        .roots
        .clone();
    let mut undo = Vec::new();
    let mut seen = BTreeSet::new();
    let mut files_done = true;
    let mut manifest_change = None;
    for r in &record.changes {
        ensure!(
            seen.insert(&r.path) && (r.path == MANIFEST || owned(&r.path)),
            "unrecognized or duplicate journal path {}",
            r.path
        );
        let dest = roots.path(home, &r.path)?;
        let current = files::read(&dest)?;
        let hash = current.as_deref().map(files::hash);
        ensure!(
            hash == r.before || hash == r.after,
            "recovery conflict: {} changed; inspect the file and its backup",
            r.path
        );
        let original = if let Some(expected) = &r.before {
            let rel = if r.rollback_only {
                format!("rollback/{}", r.path)
            } else {
                r.path.clone()
            };
            let bytes = fs::read(files::under(&backup, &rel)?)?;
            ensure!(
                &files::hash(&bytes) == expected,
                "backup hash mismatch: {}",
                r.path
            );
            Some(bytes)
        } else {
            None
        };
        if r.path == MANIFEST {
            ensure!(
                original
                    .as_deref()
                    .map(serde_json::from_slice)
                    .transpose()?
                    == record.old,
                "journal old manifest mismatch"
            );
            manifest_change = Some((current.clone(), r.after.clone()));
        } else {
            files_done &= hash == r.after;
        }
        if hash != r.before {
            undo.push(Change {
                path: r.path.clone(),
                before: original,
                after: current,
                save_original: false,
                protected: false,
            });
        }
    }
    let applied = record
        .applied
        .clone()
        .unwrap_or_else(|| (0..record.completed_commands).collect());
    ensure!(
        applied.iter().all(|&n| n < record.completed_commands)
            && record
                .active
                .is_none_or(|n| n == record.completed_commands && n < record.commands.len()),
        "invalid journal command progress"
    );
    let retired: Vec<_> = old
        .iter()
        .flat_map(|m| &m.directories)
        .filter(|d| new.as_ref().is_none_or(|m| !m.directories.contains(*d)))
        .map(|d| roots.path(home, d))
        .collect::<Result<_>>()?;
    let mut m = new
        .or_else(|| {
            old.map(|mut m| {
                m.entries.clear();
                m.directories.clear();
                if record.applied.is_some() || record.completed_commands == record.commands.len() {
                    m.external = Default::default();
                }
                m
            })
        })
        .context("missing recovery manifest")?;
    let uninstall = record.uninstall
        || record
            .commands
            .iter()
            .any(|a| matches!(a, Action::RemoveClaude { .. }));
    if !record.rolling_back
        && files_done
        && (record.completed_commands == record.commands.len() || uninstall)
    {
        if let Some((current, after_hash)) = manifest_change {
            let mut next = serialize(&m)?;
            ensure!(
                (record.applied.is_none() && record.new.is_none() && after_hash.is_none())
                    || next.as_deref().map(files::hash) == after_hash,
                "journal new manifest mismatch"
            );
            for action in &record.commands[record.completed_commands..] {
                if let Err(e) = action.resume_uninstall(home, &mut m) {
                    eprintln!("warning: uninstall left {}: {e:#}", action.label());
                }
            }
            next = serialize(&m)?;
            // Persist the final receipts before publishing the manifest, so a second
            // interruption can finish exactly the same publication.
            record.new = next.as_deref().map(serde_json::from_slice).transpose()?;
            record
                .changes
                .iter_mut()
                .find(|c| c.path == MANIFEST)
                .unwrap()
                .after = next.as_deref().map(files::hash);
            record.active = None;
            record.completed_commands = record.commands.len();
            files::atomic_write(&journal, &files::json(&record)?)?;
            apply(
                home,
                &m,
                &Change {
                    path: MANIFEST.into(),
                    before: current,
                    after: next,
                    save_original: false,
                    protected: false,
                },
                false,
            )?;
        } else {
            ensure!(
                record.commands.is_empty(),
                "missing journal manifest change"
            );
        }
        commit_dependencies(home, &m, &record.commands);
        if uninstall && !m.entries.contains_key(".wf/bridge/package.json") {
            super::effects::clean_displaced(home, &m.roots, None);
        }
        let mut warnings = Vec::new();
        super::remove_directories(retired, false, &mut warnings);
        for warning in warnings {
            eprintln!("warning: recovery left {warning}");
        }
        println!("Completed interrupted transaction.");
    } else {
        // Older journals lack an in-flight marker. A next command could have
        // started only once all host writes had completed.
        record.rolling_back = true;
        files::atomic_write(&journal, &files::json(&record)?)?;
        let active = record.active.or_else(|| {
            (record.applied.is_none()
                && files_done
                && record.completed_commands < record.commands.len())
            .then_some(record.completed_commands)
        });
        if let Some(n) = active {
            record.commands[n].undo(home, &m, true)?;
        }
        for &n in applied.iter().rev() {
            record.commands[n].undo(home, &m, false)?;
        }
        for change in undo.iter().rev() {
            apply(home, &m, change, true)?;
        }
        let mut failures = Vec::new();
        cleanup_dirs(home, &m, &record, &mut failures)?;
        ensure!(failures.is_empty(), "{}", failures.join("\n"));
        release_force_marker(&backup)?;
        println!("Rolled back interrupted transaction.");
    }
    fs::remove_file(journal)?;
    clear_rollback_images(&backup, &record)?;
    if !record.rolling_back {
        super::backups::auto_prune(home, &m, false);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_commit_leaves_both_manifest_states_and_recovery_bytes() {
        for rollback in [true, false] {
            check_interrupted_commit(rollback);
        }
    }

    fn check_interrupted_commit(rollback: bool) {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let mut manifest = Manifest::load(home).unwrap();
        manifest.roots = super::super::Roots::defaults(home).unwrap();
        let key = ".claude/agents/example.md";
        let old = b"old";
        let new = b"new";
        let mut entry = super::super::Entry::new(super::super::Kind::Agent);
        entry.targets.insert("claude".into());
        entry.sha256 = files::hash(old);
        manifest.entries.insert(key.into(), entry);
        files::atomic_write(&home.join(MANIFEST), &files::json(&manifest).unwrap()).unwrap();
        files::atomic_write(&home.join(key), old).unwrap();
        manifest.entries.get_mut(key).unwrap().sha256 = files::hash(new);
        let mut plan = Vec::new();
        Change::push(
            &mut plan,
            key,
            Some(old.to_vec()),
            Some(new.to_vec()),
            false,
        );
        let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            transact(
                home,
                &mut manifest,
                plan,
                Report::default(),
                &[],
                None,
                |home, m, c, undo| {
                    if c.path == MANIFEST {
                        panic!("simulated interruption before manifest publication");
                    }
                    apply(home, m, c, undo)
                },
            )
        }));
        assert!(interrupted.is_err() && check_pending(home).is_err());
        let mut journal: serde_json::Value =
            serde_json::from_slice(&fs::read(home.join(PENDING)).unwrap()).unwrap();
        assert_eq!(journal["old"]["entries"][key]["sha256"], files::hash(old));
        assert_eq!(journal["new"]["entries"][key]["sha256"], files::hash(new));
        assert_eq!(fs::read(home.join(key)).unwrap(), new);
        let backup = home.join(journal["backup_dir"].as_str().unwrap());
        assert_eq!(fs::read(backup.join("rollback").join(key)).unwrap(), old);
        assert_eq!(
            fs::read(backup.join("rollback").join(MANIFEST)).unwrap(),
            fs::read(home.join(MANIFEST)).unwrap()
        );
        fs::write(home.join(key), b"later edit").unwrap();
        assert!(recover(home)
            .unwrap_err()
            .to_string()
            .contains("recovery conflict"));
        assert_eq!(fs::read(home.join(key)).unwrap(), b"later edit");
        fs::write(home.join(key), new).unwrap();
        if rollback {
            journal["rolling_back"] = true.into();
            fs::write(home.join(PENDING), files::json(&journal).unwrap()).unwrap();
        }
        recover(home).unwrap();
        let expected = if rollback { old } else { new };
        assert_eq!(fs::read(home.join(key)).unwrap(), expected);
        assert!(!backup.join("rollback").exists());
        assert_eq!(
            Manifest::load(home).unwrap().entries[key].sha256,
            files::hash(expected)
        );
        check_pending(home).unwrap();
    }
    #[test]
    fn journal_precedes_writes_and_rollback_collects_every_failure() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let mut m = Manifest::load(home).unwrap();
        let mut plan = Vec::new();
        for name in ["one", "two", "three"] {
            Change::push(&mut plan, name, None, Some(vec![1]), false);
        }
        let err = transact(
            home,
            &mut m,
            plan,
            Report::default(),
            &[],
            None,
            |home, m, c, undo| {
                let journal: serde_json::Value =
                    serde_json::from_slice(&fs::read(home.join(PENDING))?)?;
                assert_eq!(journal["state"], "pending");
                if undo {
                    bail!("simulated rollback failure");
                }
                if c.path == "three" {
                    bail!("simulated write failure");
                }
                apply(home, m, c, false)
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("two: simulated rollback") && err.contains("one: simulated rollback"));
        assert!(home.join(PENDING).is_file() && check_pending(home).is_err());
    }
}
