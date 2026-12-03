use super::*;

pub(super) struct Shortcut {
    pub key: &'static str,
    target: &'static str,
    kind: Kind,
}

pub(super) const PANEL: Shortcut = Shortcut {
    key: "start-menu/Worker Panel.lnk",
    target: ".wf/bin/worker-panel-web.exe",
    kind: Kind::PanelShortcut,
};
pub(super) const T3: Shortcut = Shortcut {
    key: "start-menu/T3 Code (Workflow Kit).lnk",
    target: ".wf/bin/wf.exe",
    kind: Kind::T3Shortcut,
};
// Legacy v3 receipts recorded APPDATA and this suffix.
pub(super) const RELATIVE: &str = "Microsoft/Windows/Start Menu/Programs/Worker Panel.lnk";

impl Shortcut {
    fn arguments(&self, home: &Path, roots: &Roots) -> String {
        if self.kind == Kind::PanelShortcut {
            return "open".into();
        }
        if files::same_path(&roots.claude, &home.join(".claude-t3")) {
            return "t3 launch".into();
        }
        // A validated profile has a parent. Strip any trailing separator so a
        // backslash immediately before the closing quote cannot escape it.
        let profile = roots.claude.to_string_lossy();
        format!(
            r#"t3 launch --claude-config-dir "{}""#,
            profile.trim_end_matches(['\\', '/'])
        )
    }
}

pub(super) fn programs(home: &Path, roots: &Roots) -> Result<PathBuf> {
    static PROGRAMS: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(path) = PROGRAMS.get() {
        return Ok(path.clone());
    }
    let path = if effects::fixture_executable()? {
        PathBuf::from(
            std::env::var_os("WF_TEST_PROGRAMS").context("missing fixture Programs folder")?,
        )
    } else {
        let script = "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)\n[Environment]::GetFolderPath('Programs')";
        let scratch = ProbeDirectory::new()?;
        let output = effects::powershell(script, &scratch.0, home, roots)?.output()?;
        ensure!(
            output.status.success(),
            "cannot resolve the Programs known folder"
        );
        PathBuf::from(std::str::from_utf8(&output.stdout)?.trim_end_matches(['\r', '\n']))
    };
    ensure!(
        path.is_absolute()
            && path.parent().is_some()
            && !path
                .components()
                .any(|p| p == std::path::Component::ParentDir),
        "invalid Programs folder"
    );
    let _ = PROGRAMS.set(path.clone());
    Ok(path)
}

pub(super) fn appdata() -> Result<PathBuf> {
    let root = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .context("APPDATA is required for the Start-menu shortcut")?;
    ensure!(
        root.is_absolute()
            && !root
                .components()
                .any(|c| c == std::path::Component::ParentDir),
        "APPDATA must be an absolute directory"
    );
    Ok(root)
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Properties {
    target: PathBuf,
    arguments: String,
    working_directory: PathBuf,
    #[serde(flatten)]
    appearance: Option<Appearance>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Appearance {
    icon_location: String,
    hotkey: String,
    description: String,
}

// Open the saved link again to capture the values WScript actually persisted.
// A malformed existing link is a user edit.
const LINK: &str = r#"$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$shell=New-Object -ComObject WScript.Shell
if ($env:WF_PANEL_TARGET) {
    $shortcut=$shell.CreateShortcut($env:WF_PANEL_LINK)
    $shortcut.TargetPath=$env:WF_PANEL_TARGET
    $shortcut.Arguments=$env:WF_SHORTCUT_ARGUMENTS
    $shortcut.Save()
}
try {
    $s=$shell.CreateShortcut($env:WF_PANEL_LINK)
    @{target=$s.TargetPath;arguments=$s.Arguments;working_directory=$s.WorkingDirectory
      icon_location=[string]$s.IconLocation;hotkey=[string]$s.Hotkey;description=[string]$s.Description} | ConvertTo-Json -Compress
} catch [System.Runtime.InteropServices.COMException] { 'null' }"#;

fn properties(
    home: &Path,
    roots: &Roots,
    link: &Path,
    launch: Option<(&Path, &str)>,
) -> Result<Option<Properties>> {
    let scratch = ProbeDirectory::new()?;
    let mut cmd = effects::powershell(LINK, &scratch.0, home, roots)?;
    cmd.env("WF_PANEL_LINK", link);
    if let Some((target, arguments)) = launch {
        cmd.env("WF_PANEL_TARGET", target)
            .env("WF_SHORTCUT_ARGUMENTS", arguments);
    }
    let output = cmd.output()?;
    ensure!(
        output.status.success(),
        "reading shortcut {}: {}",
        link.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

pub(super) fn owned_properties(
    home: &Path,
    roots: &Roots,
    dest: &Path,
    entry: &Entry,
) -> Result<Option<Properties>> {
    let actual = properties(home, roots, dest, None)?;
    if let Some(expected) = entry.shortcut.as_ref().filter(|p| p.appearance.is_some()) {
        return Ok(actual.filter(|p| p == expected));
    }
    // Older receipts lack icon, hotkey and description. Only the original bytes
    // establish that none of these properties has been customized.
    if entry.kind != Kind::PanelShortcut || files::hash(&fs::read(dest)?) != entry.sha256 {
        return Ok(None);
    }
    let target = roots.path(home, ".wf/bin/worker-panel-web.exe")?;
    Ok(actual.filter(|p| {
        files::same_path(&files::resolved(&p.target), &files::resolved(&target))
            && p.arguments == "open"
            && p.working_directory.as_os_str().is_empty()
    }))
}

fn stage(
    home: &Path,
    roots: &Roots,
    target: &Path,
    arguments: &str,
) -> Result<(Properties, Vec<u8>)> {
    // Stage and read back the link before the transaction publishes it.
    let scratch = ProbeDirectory::new()?;
    let link = scratch.0.join("shortcut.lnk");
    let saved = properties(home, roots, &link, Some((target, arguments)));
    let bytes = files::read(&link);
    match fs::remove_file(&link) {
        Err(e) if e.kind() == ErrorKind::NotFound => (),
        result => result?,
    }
    let saved = saved?.context("cannot read back the staged shortcut")?;
    ensure!(
        files::same_path(&files::resolved(&saved.target), &files::resolved(target))
            && saved.arguments == arguments
            && saved.appearance.is_some(),
        "unexpected staged shortcut properties"
    );
    Ok((
        saved,
        bytes?.context("PowerShell did not create the shortcut")?,
    ))
}

fn creation_failure(request: ShortcutRequest, err: anyhow::Error) -> Result<Option<String>> {
    if request == ShortcutRequest::DefaultOn {
        Ok(Some(format!("could not create the T3 Code (Workflow Kit) shortcut: {err:#}; start T3 with `wf t3 launch` or rerun with --no-t3-shortcut")))
    } else {
        Err(err)
    }
}

pub(super) fn plan(
    spec: &Shortcut,
    home: &Path,
    m: &mut Manifest,
    request: ShortcutRequest,
    dry: bool,
    plan: &mut Vec<Change>,
) -> Result<Option<String>> {
    let key = spec.key;
    if matches!(request, ShortcutRequest::Keep | ShortcutRequest::Disable)
        && !m.entries.contains_key(key)
    {
        return Ok(None);
    }
    ensure!(cfg!(windows), "the Start-menu shortcut requires Windows");
    let owners = if spec.kind == Kind::T3Shortcut {
        BTreeSet::from(["t3code".to_string()])
    } else {
        m.entries[".wf/bridge/package.json"].targets.clone()
    };
    if let Some(entry) = m.entries.get_mut(key) {
        entry.targets = owners.clone();
        if request == ShortcutRequest::Keep {
            return Ok(None);
        }
        if request == ShortcutRequest::Disable {
            let kept = remove_entry(home, &m.roots, key, entry, false, plan)?;
            m.entries.remove(key);
            return Ok(kept);
        }
    } else {
        // The other shortcut may already have recorded a redirected Programs folder.
        if m.roots.programs.is_none()
            || !m.entries.contains_key(PANEL.key) && !m.entries.contains_key(T3.key)
        {
            match programs(home, &m.roots) {
                Ok(path) => m.roots.programs = Some(path),
                Err(err) => return creation_failure(request, err),
            }
        }
        if spec.kind == Kind::PanelShortcut {
            m.roots.appdata = None;
        }
    }
    let dest = m.roots.path(home, key)?;
    let target = m.roots.path(home, spec.target)?;
    let arguments = spec.arguments(home, &m.roots);
    let mut before = None;
    if dest.try_exists()? {
        let Some(entry) = m.entries.get_mut(key) else {
            if request == ShortcutRequest::DefaultOn {
                return Ok(Some(format!(
                    "keeping unmanaged shortcut {}; delete it to let wf recreate it, or pass --no-t3-shortcut",
                    dest.display()
                )));
            }
            anyhow::bail!(
                "existing shortcut at {} is unmanaged; move it before installing the shortcut",
                dest.display()
            );
        };
        // Snapshot before checking ownership when upgrading older T3 launch arguments.
        let update_arguments = spec.kind == Kind::T3Shortcut
            && entry
                .shortcut
                .as_ref()
                .is_some_and(|p| p.arguments != arguments);
        if update_arguments {
            before = Some(fs::read(&dest)?);
        }
        let Some(saved) = owned_properties(home, &m.roots, &dest, entry)? else {
            return Ok(Some(format!(
                "keeping modified shortcut: {}",
                dest.display()
            )));
        };
        if !update_arguments {
            entry.shortcut = Some(saved);
            return Ok(None);
        }
    }
    println!(
        "Create {} -> \"{}\" {}",
        dest.display(),
        target.display(),
        arguments
    );
    if dry {
        return Ok(None);
    }
    let (saved, bytes) = match stage(home, &m.roots, &target, &arguments) {
        Ok(staged) => staged,
        Err(err) => {
            m.entries.remove(key);
            return creation_failure(request, err);
        }
    };
    let mut entry = Entry::new(spec.kind);
    entry.shortcut = Some(saved);
    entry.created = true;
    entry.targets = owners;
    entry.sha256 = files::hash(&bytes);
    m.entries.insert(key.into(), entry);
    Change::push(plan, key, before, Some(bytes), false);
    Ok(None)
}
