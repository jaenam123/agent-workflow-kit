use super::*;
use std::process::Output;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Ownership {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) privacy_installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    t3_telemetry: Option<RegistryChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    t3_otel: Option<RegistryChange>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compaction_removed: BTreeMap<String, String>,
    // Digest only. The CLI response may include environment values.
    pub claude_registration: Option<String>,
    plugin: Option<RegistryChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    autostart: Option<RegistryChange>,
    pub npm_lock: Option<String>,
}

impl Ownership {
    pub(super) fn owns_autostart(&self) -> bool {
        self.autostart.is_some()
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
struct EnvValue {
    value: String,
    kind: String,
}
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct RegistryChange {
    before: Option<EnvValue>,
    after: EnvValue,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(super) enum Action {
    Npm {
        program: PathBuf,
        owners: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        displaced: Option<u64>,
    },
    AddClaude {
        program: PathBuf,
        args: Vec<String>,
    },
    RemoveClaude {
        program: PathBuf,
        expected: String,
    },
    #[serde(alias = "plugin")] // Keep recovery compatible with previous journals.
    Registry {
        #[serde(default)]
        setting: Setting,
        change: RegistryChange,
        restore: bool,
    },
}

const VAR: &str = "CLAUDE_CODE_PLUGIN_DIRS";
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Setting {
    #[default]
    Plugin,
    Autostart,
    T3Telemetry,
    T3Otel,
}

impl Setting {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Plugin | Self::T3Telemetry | Self::T3Otel => "Environment",
            Self::Autostart => r"Software\Microsoft\Windows\CurrentVersion\Run",
        }
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Plugin => VAR,
            Self::Autostart => "wf-worker-panel",
            Self::T3Telemetry => crate::t3::T3_TELEMETRY.0,
            Self::T3Otel => crate::t3::T3_OTEL.0,
        }
    }
    fn receipt(self, external: &mut Ownership) -> &mut Option<RegistryChange> {
        match self {
            Self::Plugin => &mut external.plugin,
            Self::Autostart => &mut external.autostart,
            Self::T3Telemetry => &mut external.t3_telemetry,
            Self::T3Otel => &mut external.t3_otel,
        }
    }
}

const T3_ENV: [(Setting, &str); 2] = [
    (Setting::T3Telemetry, crate::t3::T3_TELEMETRY.1),
    (Setting::T3Otel, crate::t3::T3_OTEL.1),
];

pub(super) fn plan_privacy(
    home: &Path,
    m: &mut Manifest,
    actions: &mut Vec<Action>,
    warnings: &mut Vec<String>,
) {
    if !cfg!(windows) {
        return;
    }
    // Read both before scheduling either change or updating ownership. A later
    // install can retry an unavailable registry without losing prior receipts.
    let current = T3_ENV.map(|(setting, _)| registry(home, &m.roots, setting));
    let [Ok(telemetry), Ok(otel)] = current else {
        eprintln!(
            "warning: unreadable: cannot read HKCU T3 environment; skipping registry changes"
        );
        return;
    };
    let first = !m.external.privacy_installed;
    for ((setting, value), current) in T3_ENV.into_iter().zip([telemetry, otel]) {
        let receipt = setting.receipt(&mut m.external);
        if let Some(change) = receipt {
            if current.as_ref() != Some(&change.after) {
                warnings.push(format!(
                    "keeping user change to {}, releasing ownership",
                    setting.name()
                ));
                *receipt = None;
            }
        } else if first && current.is_none() {
            println!(
                "Set HKCU\\Environment\\{} = {value} if absent",
                setting.name()
            );
            actions.push(Action::Registry {
                setting,
                restore: false,
                change: RegistryChange {
                    before: None,
                    after: EnvValue {
                        value: value.into(),
                        kind: "String".into(),
                    },
                },
            });
        }
    }
    m.external.privacy_installed = true;
}

pub(super) fn doctor_privacy(home: &Path, m: &Manifest) {
    if !cfg!(windows) {
        return;
    }
    for (setting, value) in T3_ENV {
        let owned = match setting {
            Setting::T3Telemetry => m.external.t3_telemetry.is_some(),
            _ => m.external.t3_otel.is_some(),
        };
        let state = match registry(home, &m.roots, setting) {
            Ok(None) => "absent",
            Ok(Some(v)) if v.value == value && v.kind == "String" => "present",
            Ok(Some(_)) => "user-changed",
            Err(_) => "unreadable: cannot read HKCU environment",
        };
        println!(
            "  HKCU\\Environment\\{}: {state} ({})",
            setting.name(),
            if owned {
                "owned"
            } else {
                "user-owned or unmanaged"
            }
        );
    }
}

pub(super) fn plan_autostart(
    home: &Path,
    m: &Manifest,
    enable: bool,
    dry: bool,
    actions: &mut Vec<Action>,
) -> Result<()> {
    let setting = Setting::Autostart;
    if !enable {
        if let Some(change) = m.external.autostart.clone() {
            println!("Restore the previous HKCU Run wf-worker-panel value if unchanged");
            actions.push(Action::Registry {
                setting,
                change,
                restore: true,
            });
        }
        return Ok(());
    }
    let exe = m.roots.path(home, ".wf/bin/worker-panel-web.exe")?;
    let after = EnvValue {
        value: format!("\"{}\" serve", exe.display()),
        kind: "String".into(),
    };
    println!("HKCU Run wf-worker-panel = {}", after.value);
    if !dry {
        let before = registry(home, &m.roots, setting)?;
        if before.as_ref() != Some(&after) {
            ensure!(m.external.autostart.is_none(), "HKCU Run wf-worker-panel changed; use --no-panel-autostart to release its receipt first");
            actions.push(Action::Registry {
                setting,
                change: RegistryChange { before, after },
                restore: false,
            });
        }
    }
    Ok(())
}
const REG_READ: &str = r#"$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($env:WF_REG_KEY)
$n=$env:WF_REG_NAME
if ($k -and $k.GetValueNames() -contains $n) {
 if ($n -eq 'CLAUDE_CONFIG_DIR') {
  @{value=$k.GetValue($n);kind=$k.GetValueKind($n).ToString()} | ConvertTo-Json -Compress
  return
 }
 if ($n -in 'T3CODE_TELEMETRY_ENABLED','T3CODE_OTEL_SDK_DISABLED' -and $k.GetValueKind($n) -notin 'String','ExpandString') {
  @{value='';kind=$k.GetValueKind($n).ToString()} | ConvertTo-Json -Compress
  return
 }
 @{value=$k.GetValue($n,$null,'DoNotExpandEnvironmentNames');kind=$k.GetValueKind($n).ToString()} | ConvertTo-Json -Compress
} else { 'null' }"#;
const REG_WRITE: &str = r#"$ErrorActionPreference='Stop'
$n=$env:WF_REG_NAME
$k=[Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($env:WF_REG_KEY)
$b=ConvertFrom-Json $env:WF_PLUGIN_BEFORE
$a=ConvertFrom-Json $env:WF_PLUGIN_AFTER
if ($k.GetValueNames() -contains $n) {
 if ($null -eq $b -or $k.GetValue($n,$null,'DoNotExpandEnvironmentNames') -cne $b.value -or $k.GetValueKind($n).ToString() -ne $b.kind) { throw 'registry value changed' }
} elseif ($null -ne $b) { throw 'registry value changed' }
if ($null -eq $a) {$k.DeleteValue($n,$false)} else {$k.SetValue($n,$a.value,[Microsoft.Win32.RegistryValueKind]$a.kind)}
$k.Close()"#;

#[cfg(windows)]
fn system_powershell() -> Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }

    let mut buffer = vec![0u16; 260];
    loop {
        // SAFETY: the writable buffer contains exactly the advertised number of UTF-16 units.
        let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error())
                .context("resolving the Windows system directory");
        }
        if len < buffer.len() {
            let dir = std::ffi::OsString::from_wide(&buffer[..len]);
            return Ok(PathBuf::from(dir).join(r"WindowsPowerShell\v1.0\powershell.exe"));
        }
        // For an insufficient buffer the return value includes the terminator.
        buffer.resize(len, 0);
    }
}

#[cfg(not(windows))]
fn system_powershell() -> Result<PathBuf> {
    anyhow::bail!("Windows PowerShell requires Windows")
}

pub(super) fn powershell(script: &str, cwd: &Path, home: &Path, roots: &Roots) -> Result<Command> {
    let exe = if fixture_executable()? {
        std::env::var_os("WF_TEST_POWERSHELL")
            .map(PathBuf::from)
            .context("missing fixture PowerShell")?
    } else {
        system_powershell()?
    };
    ensure!(exe.is_absolute(), "expected an absolute PowerShell path");
    ensure!(exe.is_file(), "PowerShell unavailable at {}", exe.display());
    let mut cmd = host_command(
        &exe,
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Invoke-Expression $env:WF_REGISTRY_SCRIPT",
        ],
        cwd,
        home,
        roots,
    )?;
    // A PowerShell 7 parent puts its own module directories in PSModulePath, and
    // Windows PowerShell 5.1 then fails to load modules such as
    // Microsoft.PowerShell.Security. Without the variable 5.1 uses its defaults.
    cmd.env("WF_REGISTRY_SCRIPT", script)
        .env_remove("PSModulePath")
        .env_remove("WF_REG_KEY")
        .env_remove("WF_REG_NAME")
        .env_remove("WF_PANEL_LINK")
        .env_remove("WF_PANEL_TARGET")
        .env_remove("WF_PLUGIN_BEFORE")
        .env_remove("WF_PLUGIN_AFTER");
    Ok(cmd)
}

// Integration tests launch an explicitly named fixture copy. Ordinary wf
// executables ignore fixture overrides, including in debug builds.
pub(super) fn fixture_executable() -> Result<bool> {
    Ok(std::env::current_exe()?.file_stem() == Some("wf-install-fixture".as_ref()))
}
fn registry(home: &Path, roots: &Roots, setting: Setting) -> Result<Option<EnvValue>> {
    let value = read_registry(home, roots, setting.key(), setting.name())?;
    ensure!(
        matches!(setting, Setting::T3Telemetry | Setting::T3Otel)
            || value
                .as_ref()
                .is_none_or(|v| matches!(v.kind.as_str(), "String" | "ExpandString")),
        "unsupported registry value type for {}",
        setting.name()
    );
    Ok(value)
}

fn read_registry(home: &Path, roots: &Roots, key: &str, name: &str) -> Result<Option<EnvValue>> {
    let scratch = ProbeDirectory::new()?;
    let out = powershell(REG_READ, &scratch.0, home, roots)?
        .env("WF_REG_KEY", key)
        .env("WF_REG_NAME", name)
        .output()?;
    ensure!(out.status.success(), "cannot read HKCU {name}");
    Ok(serde_json::from_slice(&out.stdout)?)
}

pub(super) fn user_claude_profile(home: &Path, roots: &Roots) -> Result<Option<PathBuf>> {
    if !cfg!(windows) {
        return Ok(None);
    }
    let value = read_registry(home, roots, "Environment", "CLAUDE_CONFIG_DIR")?;
    Ok(value
        .filter(|v| !v.value.is_empty())
        .map(|v| v.value.into()))
}
fn plugin_present(value: &str, path: &Path) -> bool {
    value
        .split(';')
        .any(|x| Path::new(x) == path || x.eq_ignore_ascii_case(path.to_string_lossy().as_ref()))
}
pub(super) fn plugin_enabled(path: &Path, home: &Path, roots: &Roots) -> bool {
    std::env::var(VAR).is_ok_and(|v| plugin_present(&v, path))
        || cfg!(windows)
            && registry(home, roots, Setting::Plugin)
                .ok()
                .flatten()
                .is_some_and(|v| plugin_present(&v.value, path))
}

fn claude(program: &Path, args: &[String], home: &Path, roots: &Roots) -> Result<Output> {
    let dir = roots.path(home, runtime::SERVER)?;
    ensure!(
        std::env::var_os("CLAUDE_CONFIG_DIR").is_some()
            || files::same_path(&roots.claude, &home.join(".claude-t3"))
            || roots.claude == Roots::defaults(home)?.claude,
        "set CLAUDE_CONFIG_DIR to the recorded root {} to access this registration",
        roots.claude.display()
    );
    let scratch = ProbeDirectory::new()?;
    host_command(program, args, &scratch.0, home, roots)?
        .env(
            "WF_HOME",
            dir.ancestors().nth(3).context("invalid bridge path")?,
        )
        .output()
        .with_context(|| format!("running {}", program.display()))
}
pub(super) struct Receipt {
    digest: Option<String>,
    legacy: String,
}
impl Receipt {
    pub(super) fn matches(&self, expected: &str) -> bool {
        self.digest.as_deref() == Some(expected) || self.legacy == expected
    }
}

fn digest(command: &str, args: &str, env: &[String]) -> String {
    let data = serde_json::to_vec(&(command, args, env)).expect("string tuple is JSON");
    format!("v2:{}", files::hash(&data))
}

pub(super) fn receipt(program: &Path, home: &Path, roots: &Roots) -> Result<Option<Receipt>> {
    let args = ["mcp", "get", "pipeline_workers"].map(str::to_string);
    let output = claude(program, &args, home, roots)?;
    if !output.status.success() {
        for bytes in [&output.stderr, &output.stdout] {
            if String::from_utf8_lossy(bytes).lines().any(reports_absent) {
                return Ok(None);
            }
        }
        anyhow::bail!("claude mcp get pipeline_workers failed ({})", output.status);
    }
    let text = String::from_utf8(output.stdout)?;
    Ok(Some(parse_receipt(&text)))
}

/// `claude mcp get` failure text for a server that is not registered. Claude Code 2.1.x prints
/// `No MCP server named "pipeline_workers". Configured servers: ...`; the older
/// `No MCP server found with name: pipeline_workers` wording is accepted too.
fn reports_absent(line: &str) -> bool {
    let line = line
        .trim()
        .trim_start_matches("error: ")
        .to_ascii_lowercase();
    line.starts_with("no mcp server named \"pipeline_workers\"")
        || line == "no mcp server found with name: pipeline_workers"
}

fn parse_receipt(text: &str) -> Receipt {
    let stable = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("Status:"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut command = None;
    let mut args = "";
    let mut env = Vec::new();
    let mut env_indent = None;
    for line in text.lines() {
        let field = line.trim();
        if field.is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if env_indent.is_some_and(|n| {
            indent > n
                || field.split_once('=').is_some_and(|(k, _)| {
                    !k.is_empty() && k.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
                })
        }) {
            if let Some((key, value)) = field.split_once(": ") {
                if !key.contains('=') {
                    env.push(format!("{key}={value}"));
                    continue;
                }
            }
            env.push(field.to_owned());
            continue;
        }
        env_indent = None;
        if let Some((label, value)) = field.split_once(':') {
            match label.trim().to_ascii_lowercase().as_str() {
                "command" => command = Some(value.trim()),
                "args" => args = value.trim(),
                "env" | "environment" => {
                    env_indent = Some(indent);
                    if !value.trim().is_empty() {
                        env.push(value.trim().to_owned());
                    }
                }
                _ => (),
            }
        }
    }
    env.sort();
    Receipt {
        digest: command
            .filter(|c| !c.is_empty())
            .map(|c| digest(c, args, &env)),
        legacy: files::hash(stable.as_bytes()),
    }
}

pub(super) fn install(
    home: &Path,
    m: &mut Manifest,
    target: Target,
    no_npm: bool,
    set_env: bool,
    dry: bool,
) -> Result<(Vec<Action>, bool)> {
    let mut actions = Vec::new();
    let modules = m.roots.path(home, ".wf/bridge")?.join("node_modules");
    let linked = fs::symlink_metadata(&modules).is_ok_and(|m| files::is_link(&m));
    for (k, e) in &mut m.entries {
        if k.starts_with(&format!("{}/", runtime::MODULES)) {
            e.targets
                .extend(target.names().iter().map(|s| s.to_string()));
        }
    }
    let verified = !no_npm && !linked && modules_verified(home, m)?;
    if linked {
        eprintln!(
            "warning: keeping linked {}; skipping npm ci",
            modules.display()
        );
    } else if !no_npm && !verified {
        if let Some(program) = on_path("npm") {
            let displaced = if modules.try_exists()? {
                let stamp = module_stamp()?;
                println!(
                    "will move unverified node_modules to {}",
                    displaced_path(&modules, stamp).display()
                );
                Some(stamp)
            } else {
                None
            };
            m.entries
                .retain(|k, _| !k.starts_with(&format!("{}/", runtime::MODULES)));
            m.directories.retain(|k| {
                k != runtime::MODULES && !k.starts_with(&format!("{}/", runtime::MODULES))
            });
            m.external.npm_lock = None;
            println!(
                "{}: npm ci --omit=dev --no-audit --no-fund",
                modules.parent().unwrap().display()
            );
            actions.push(Action::Npm {
                program,
                displaced,
                owners: m.entries[".wf/bridge/package.json"]
                    .targets
                    .iter()
                    .cloned()
                    .collect(),
            });
        } else {
            eprintln!("warning: npm missing; bridge dependencies unavailable");
        }
    }
    if !target.names().contains(&"claude") {
        ensure!(!set_env, "--set-plugin-env requires the Claude target");
        return Ok((actions, verified));
    }
    let node = on_path("node");
    if let Some(program) = on_path("claude") {
        if dry {
            println!("would run claude mcp get pipeline_workers");
        }
        let current = if dry {
            None
        } else {
            receipt(&program, home, &m.roots)?
        };
        if let Some(current) = current {
            if m.external
                .claude_registration
                .as_ref()
                .is_some_and(|r| current.matches(r))
            {
                if let Some(digest) = current.digest {
                    m.external.claude_registration = Some(digest);
                }
            } else if m.external.claude_registration.take().is_some() {
                eprintln!(
                    "warning: preserving changed Claude MCP registration and releasing its receipt"
                );
            }
        } else {
            let exe = node
                .as_deref()
                .context("node missing from PATH; install Node 22 or later")?;
            let args = add_args(home, &m.roots, exe)?;
            println!(
                "if absent: claude {}",
                args.iter()
                    .map(|s| ps_quote(s))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            actions.push(Action::AddClaude { program, args });
        }
    } else {
        let args = add_args(
            home,
            &m.roots,
            node.as_deref().unwrap_or(Path::new("<absolute-node-path>")),
        )?;
        println!(
            "Claude CLI unavailable. Run: claude {}",
            args.iter()
                .map(|s| ps_quote(s))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    if m.content_for("claude") == Content::Plugin {
        if let Some(change) = m.external.plugin.clone() {
            actions.push(Action::Registry {
                setting: Setting::Plugin,
                change,
                restore: true,
            });
        }
        return Ok((actions, verified));
    }
    // T3 opens the panel through $worker-panel; the variable only serves
    // Claude Code's own mod loader.
    if matches!(target, Target::T3code) && !set_env {
        return Ok((actions, verified));
    }
    let plugin = m.roots.path(home, runtime::PLUGIN)?;
    let p = ps_quote(plugin.to_str().context("non-UTF-8 plugin path")?);
    println!("$p={p}; $n='{VAR}'; $v=[Environment]::GetEnvironmentVariable($n,'User'); if (($v -split ';') -notcontains $p) {{ [Environment]::SetEnvironmentVariable($n, $(if ($v) {{ $v+';'+$p }} else {{ $p }}),'User') }}");
    if set_env {
        if dry {
            println!(
                "would read and append {} in HKCU\\\\Environment if missing",
                VAR
            );
        } else {
            let before = registry(home, &m.roots, Setting::Plugin)?;
            let old = before.as_ref().map(|v| v.value.as_str()).unwrap_or("");
            if !plugin_present(old, &plugin) {
                if m.external.plugin.take().is_some() {
                    eprintln!("warning: replacing stale plugin environment receipt");
                }
                let change = RegistryChange {
                    after: EnvValue {
                        value: format!(
                            "{old}{}{}",
                            if old.is_empty() { "" } else { ";" },
                            plugin.display()
                        ),
                        kind: before.as_ref().map_or("String", |v| &v.kind).into(),
                    },
                    before,
                };
                actions.push(Action::Registry {
                    setting: Setting::Plugin,
                    change,
                    restore: false,
                });
            }
        }
    }
    Ok((actions, verified))
}
fn add_args(home: &Path, roots: &Roots, node: &Path) -> Result<Vec<String>> {
    let server = roots.path(home, runtime::SERVER)?;
    let mut args = vec!["mcp".into(), "add".into()];
    if let Some(root) = &roots.workflow {
        args.extend(["-e".into(), format!("WF_HOME={}", root.display())]);
    }
    args.extend(["--scope", "user", "pipeline_workers", "--"].map(str::to_string));
    args.push(node.to_str().context("non-UTF-8 node path")?.into());
    args.push(server.to_str().context("non-UTF-8 server path")?.into());
    Ok(args)
}
fn ps_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', "''"))
    }
}

pub(super) fn uninstall(
    m: &mut Manifest,
    target: Target,
    warnings: &mut Vec<String>,
) -> Vec<Action> {
    let mut actions = Vec::new();
    if target.uninstall_names().contains(&"t3code") {
        m.external.privacy_installed = false;
        for (setting, _) in T3_ENV {
            if let Some(change) = setting.receipt(&mut m.external).clone() {
                actions.push(Action::Registry {
                    setting,
                    change,
                    restore: true,
                });
            }
        }
    }
    if matches!(target, Target::T3code) {
        return actions;
    }
    m.external
        .compaction_removed
        .retain(|key, _| m.entries.contains_key(key));
    if !m.entries.contains_key(".wf/bridge/package.json") {
        m.external.npm_lock = None;
        if let Some(change) = m.external.autostart.clone() {
            println!("Restore the previous HKCU Run wf-worker-panel value if unchanged");
            actions.push(Action::Registry {
                setting: Setting::Autostart,
                change,
                restore: true,
            });
        }
    }
    if target.names().contains(&"claude") {
        if let Some(expected) = m.external.claude_registration.clone() {
            if let Some(program) = on_path("claude") {
                println!("if unchanged: claude mcp remove --scope user pipeline_workers");
                actions.push(Action::RemoveClaude { program, expected });
            } else {
                warnings.push("Claude MCP pipeline_workers: claude missing from PATH".into());
            }
        }
        if let Some(change) = m.external.plugin.clone() {
            println!("restore previous {VAR} in HKCU\\Environment");
            actions.push(Action::Registry {
                setting: Setting::Plugin,
                change,
                restore: true,
            });
        }
    }
    actions
}

impl Ownership {
    pub(super) fn owns_host_items(&self) -> bool {
        self.plugin.is_some()
            || self.autostart.is_some()
            || self.claude_registration.is_some()
            || self.t3_telemetry.is_some()
            || self.t3_otel.is_some()
    }
}

fn inventory(home: &Path, m: &mut Manifest, key: &str, owners: &[String]) -> Result<()> {
    let path = m.roots.path(home, key)?;
    let meta = fs::metadata(&path)?;
    if meta.is_dir() {
        m.directories.insert(key.into());
        for p in files::children(&path)? {
            inventory(home, m, &format!("{key}/{}", files::name(&p)?), owners)?;
        }
    } else {
        ensure!(meta.is_file(), "unsupported npm output {key}");
        let mut entry = Entry::new(Kind::Runtime);
        entry.created = true;
        entry.targets.extend(owners.iter().cloned());
        entry.sha256 = files::hash(&fs::read(path)?);
        m.entries.insert(key.into(), entry);
    }
    Ok(())
}

fn module_stamp() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_nanos()
        .try_into()?)
}

pub(super) fn displaced_path(modules: &Path, stamp: u64) -> PathBuf {
    modules.with_file_name(format!("node_modules.unverified-{stamp}"))
}

const DISPLACED_MARKER: &str = ".wf-displaced-owner";

fn pending_marker(stamp: u64) -> String {
    format!("pending displacement {stamp}\n")
}

pub(super) fn displaced_stamp(path: &Path) -> Option<u64> {
    let suffix = path
        .file_name()?
        .to_str()?
        .strip_prefix("node_modules.unverified-")?;
    suffix
        .parse::<u64>()
        .ok()
        .filter(|n| n.to_string() == suffix)
}

pub(super) fn clean_displaced(home: &Path, roots: &Roots, committed: Option<u64>) {
    let children = roots.path(home, ".wf/bridge").and_then(|bridge| {
        if bridge
            .try_exists()
            .with_context(|| bridge.display().to_string())?
        {
            files::children(&bridge)
        } else {
            Ok(Vec::new())
        }
    });
    match children {
        Ok(paths) => {
            for path in paths {
                if let Some(stamp) = displaced_stamp(&path) {
                    if let Err(e) = clean_displaced_tree(&path, stamp, committed == Some(stamp)) {
                        eprintln!(
                            "warning: could not clean displaced dependencies at {}: {e:#}",
                            path.display()
                        );
                    }
                }
            }
        }
        Err(e) => eprintln!("warning: could not inspect bridge for displaced dependencies: {e:#}"),
    }
}

fn clean_displaced_tree(path: &Path, stamp: u64, committed: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || files::is_link(&meta) {
        return Ok(());
    }
    let marker = files::under(path, DISPLACED_MARKER)?;
    let bytes = files::read(&marker)?;
    if committed && bytes.as_deref() == Some(pending_marker(stamp).as_bytes()) {
        // Only the publishing transaction can release its rollback tree for deletion.
        files::atomic_write(&marker, OWNER_BYTES)?;
    } else if bytes.as_deref() != Some(OWNER_BYTES) {
        return Ok(());
    }
    for child in files::children(path)? {
        if child != marker {
            remove_tree(&child)?;
        }
    }
    fs::remove_file(marker)?;
    fs::remove_dir(path)?;
    Ok(())
}

fn preserve_modules(modules: &Path, stamp: u64) -> Result<()> {
    let saved = displaced_path(modules, stamp);
    ensure!(
        fs::symlink_metadata(&saved).is_err_and(|e| e.kind() == ErrorKind::NotFound),
        "destination already occupied: {}",
        saved.display()
    );
    fs::rename(modules, &saved)?;
    eprintln!(
        "Holding unverified dependencies for rollback at {}",
        saved.display()
    );
    Ok(())
}

fn restore_modules(saved: &Path, modules: &Path, stamp: u64) -> Result<()> {
    let marker = saved.join(DISPLACED_MARKER);
    // Legacy journals have no installer marker. Preserve their contents verbatim.
    if fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file() && !files::is_link(&m))
        && files::read(&marker)?.as_deref() == Some(pending_marker(stamp).as_bytes())
    {
        fs::remove_file(marker)?;
    }
    Ok(fs::rename(saved, modules)?)
}

pub(super) fn modules_verified(home: &Path, m: &Manifest) -> Result<bool> {
    let modules = m.roots.path(home, ".wf/bridge")?.join("node_modules");
    if !fs::symlink_metadata(&modules).is_ok_and(|m| m.is_dir() && !files::is_link(&m))
        || !m.directories.contains(runtime::MODULES)
        || m.external.npm_lock.as_ref().is_none_or(|hash| {
            m.entries
                .get(".wf/bridge/package-lock.json")
                .is_none_or(|e| &e.sha256 != hash)
        })
    {
        return Ok(false);
    }
    let prefix = format!("{}/", runtime::MODULES);
    let expected = m.entries.keys().filter(|k| k.starts_with(&prefix)).count()
        + m.directories
            .iter()
            .filter(|k| k.starts_with(&prefix))
            .count();
    let mut found = 0;
    let mut pending = vec![(modules, runtime::MODULES.to_owned())];
    while let Some((dir, parent)) = pending.pop() {
        for child in files::children(&dir)? {
            let Ok(name) = files::name(&child) else {
                return Ok(false);
            };
            let key = format!("{parent}/{name}");
            let meta = fs::symlink_metadata(&child)?;
            if files::is_link(&meta) {
                return Ok(false);
            }
            if meta.is_dir() && m.directories.contains(&key) {
                pending.push((child, key));
            } else if meta.is_file() {
                let Some(entry) = m.entries.get(&key) else {
                    return Ok(false);
                };
                if files::hash(&fs::read(child)?) != entry.sha256 {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
            found += 1;
        }
    }
    Ok(found == expected)
}

impl Action {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Npm { .. } => "npm ci",
            Self::AddClaude { .. } | Self::RemoveClaude { .. } => "Claude MCP pipeline_workers",
            Self::Registry { setting, .. } => setting.name(),
        }
    }

    // Recovery uses known tools resolved by wf. Never execute a program from a journal.
    pub(super) fn undo(&self, home: &Path, m: &Manifest, active: bool) -> Result<()> {
        match self {
            Self::AddClaude { args, .. } => {
                let exe = on_path("claude").context("claude missing during rollback")?;
                let Some(current) = receipt(&exe, home, &m.roots)? else {
                    return Ok(());
                };
                let expected = if active {
                    // The process may have stopped after add but before it saved a receipt.
                    let (server, prefix) =
                        args.split_last().context("invalid recorded Claude args")?;
                    let node = prefix.last().context("missing recorded node")?;
                    let env = m
                        .roots
                        .workflow
                        .as_ref()
                        .map(|r| format!("WF_HOME={}", r.display()))
                        .into_iter()
                        .collect::<Vec<_>>();
                    digest(node, server, &env)
                } else {
                    m.external
                        .claude_registration
                        .clone()
                        .context("missing Claude receipt")?
                };
                ensure!(
                    current.matches(&expected),
                    "Claude MCP changed during rollback"
                );
                let args =
                    ["mcp", "remove", "--scope", "user", "pipeline_workers"].map(str::to_owned);
                ensure!(
                    claude(&exe, &args, home, &m.roots)?.status.success(),
                    "claude mcp remove failed"
                );
            }
            Self::Registry {
                setting,
                change,
                restore,
            } => {
                let (original, installed) = if *restore {
                    (Some(&change.after), change.before.as_ref())
                } else {
                    (change.before.as_ref(), Some(&change.after))
                };
                if registry(home, &m.roots, *setting)?.as_ref() != original {
                    write_registry(home, &m.roots, *setting, installed, original)?;
                }
            }
            Self::Npm { displaced, .. } => {
                let modules = m.roots.path(home, ".wf/bridge")?.join("node_modules");
                let saved = displaced.map(|stamp| (stamp, displaced_path(&modules, stamp)));
                if let Some((stamp, path)) = &saved {
                    match fs::symlink_metadata(path) {
                        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                        meta => {
                            ensure!(!files::is_link(&meta?), "linked displaced dependency tree")
                        }
                    }
                    if active {
                        // Inventory may be incomplete, or npm may have created links.
                        // Move the partial result as a unit before restoring the old tree.
                        if fs::symlink_metadata(&modules).is_ok() {
                            preserve_modules(&modules, module_stamp()?)?;
                        }
                        restore_modules(path, &modules, *stamp)?;
                        return Ok(());
                    }
                }
                for (key, entry) in m.entries.range(runtime::MODULES.to_owned()..) {
                    if !key.starts_with(&format!("{}/", runtime::MODULES)) {
                        break;
                    }
                    let path = m.roots.path(home, key)?;
                    if let Some(bytes) = files::read(&path)? {
                        ensure!(
                            files::hash(&bytes) == entry.sha256,
                            "npm output changed: {key}"
                        );
                        fs::remove_file(path)?;
                    }
                }
                let mut failures = Vec::new();
                let dirs = m
                    .directories
                    .iter()
                    .filter(|p| {
                        p.as_str() == runtime::MODULES
                            || p.starts_with(&format!("{}/", runtime::MODULES))
                    })
                    .map(|p| m.roots.path(home, p))
                    .collect::<Result<Vec<_>>>()?;
                remove_directories(dirs, false, &mut failures);
                ensure!(failures.is_empty(), "{}", failures.join("\n"));
                if let Some((stamp, saved)) = saved {
                    if modules.try_exists()? {
                        preserve_modules(&modules, module_stamp()?)?;
                    }
                    restore_modules(&saved, &modules, stamp)?;
                } else if active && modules.try_exists()? {
                    eprintln!("warning: retaining unverified output of interrupted npm ci");
                }
            }
            Self::RemoveClaude { .. } => anyhow::bail!("interrupted uninstall must finish forward"),
        }
        Ok(())
    }

    pub(super) fn resume_uninstall(&self, home: &Path, m: &mut Manifest) -> Result<()> {
        match self {
            Self::RemoveClaude { expected, .. } => {
                ensure!(
                    m.external.claude_registration.as_ref() == Some(expected),
                    "journal Claude receipt mismatch"
                );
                let program = on_path("claude").context("claude missing from PATH")?;
                Self::RemoveClaude {
                    program,
                    expected: expected.clone(),
                }
                .run(home, m, &mut false, None)?;
            }
            Self::Registry {
                setting,
                restore: true,
                ..
            } => {
                let change = setting
                    .receipt(&mut m.external)
                    .clone()
                    .context("missing registry receipt")?;
                Self::Registry {
                    setting: *setting,
                    change,
                    restore: true,
                }
                .run(home, m, &mut false, None)?;
            }
            _ => anyhow::bail!("unexpected uninstall command"),
        }
        Ok(())
    }
    pub(super) fn run(
        &self,
        home: &Path,
        m: &mut Manifest,
        partial: &mut bool,
        warnings: Option<&mut Vec<String>>,
    ) -> Result<bool> {
        let leftover = |message: String| {
            if let Some(list) = warnings {
                list.push(message);
            } else {
                eprintln!("warning: {message}");
            }
        };
        match self {
            Self::Npm {
                program,
                owners,
                displaced,
            } => {
                let modules = m.roots.path(home, runtime::MODULES)?;
                if let Some(stamp) = displaced {
                    let meta = fs::symlink_metadata(&modules)?;
                    ensure!(
                        meta.is_dir() && !files::is_link(&meta),
                        "cannot displace {}",
                        modules.display()
                    );
                    ensure!(
                        fs::symlink_metadata(modules.join(DISPLACED_MARKER))
                            .is_err_and(|e| e.kind() == ErrorKind::NotFound),
                        "cannot reserve dependency ownership marker in {}",
                        modules.display()
                    );
                    preserve_modules(&modules, *stamp)?;
                    *partial = true;
                    let marker = displaced_path(&modules, *stamp).join(DISPLACED_MARKER);
                    use std::io::Write;
                    fs::File::create_new(marker)?.write_all(pending_marker(*stamp).as_bytes())?;
                }
                ensure!(
                    !modules.try_exists()?,
                    "node_modules appeared during install; refusing npm ci"
                );
                let result = host_command(
                    program,
                    &["ci", "--omit=dev", "--no-audit", "--no-fund"],
                    modules.parent().unwrap(),
                    home,
                    &m.roots,
                )?
                .env("npm_config_ignore_scripts", "true")
                .env("npm_config_bin_links", "false")
                .status();
                if result.as_ref().is_ok_and(|s| s.success()) && modules.is_dir() {
                    m.external.npm_lock =
                        Some(m.entries[".wf/bridge/package-lock.json"].sha256.clone());
                } else {
                    if displaced.is_some() {
                        if fs::symlink_metadata(&modules).is_ok() {
                            remove_tree(&modules)?;
                        }
                        anyhow::bail!("npm ci failed after displacement: {result:?}; restoring previous node_modules");
                    }
                    m.external.npm_lock = None;
                    eprintln!("warning: npm ci failed: {result:?}");
                }
                if modules.try_exists()? {
                    *partial = true;
                    inventory(home, m, runtime::MODULES, owners)?;
                }
            }
            Self::AddClaude { program, args } => {
                if receipt(program, home, &m.roots)?.is_some() {
                    return Ok(false);
                }
                ensure!(
                    claude(program, args, home, &m.roots)?.status.success(),
                    "claude mcp add failed"
                );
                *partial = true;
                m.external.claude_registration = Some(
                    receipt(program, home, &m.roots)?
                        .and_then(|r| r.digest)
                        .context("cannot verify added Claude MCP registration")?,
                );
            }
            Self::RemoveClaude { program, expected } => {
                let Some(current) = receipt(program, home, &m.roots)? else {
                    m.external.claude_registration = None;
                    eprintln!("warning: Claude MCP pipeline_workers already absent");
                    return Ok(false);
                };
                if !current.matches(expected) {
                    m.external.claude_registration = None;
                    leftover("Claude MCP pipeline_workers changed; kept registration and released receipt".into());
                    return Ok(false);
                }
                let args =
                    ["mcp", "remove", "--scope", "user", "pipeline_workers"].map(str::to_string);
                ensure!(
                    claude(program, &args, home, &m.roots)?.status.success(),
                    "claude mcp remove failed"
                );
                m.external.claude_registration = None;
            }
            Self::Registry {
                setting,
                change,
                restore,
            } => {
                if *restore {
                    let current = registry(home, &m.roots, *setting)?;
                    if current.as_ref() != Some(&change.after) {
                        *setting.receipt(&mut m.external) = None;
                        if matches!(setting, Setting::T3Telemetry | Setting::T3Otel) {
                            leftover(format!(
                                "keeping user change to {}, releasing ownership",
                                setting.name()
                            ));
                            return Ok(false);
                        }
                        if matches!(setting, Setting::Autostart) {
                            leftover(format!(
                                "HKCU Run {} changed; kept current value",
                                setting.name()
                            ));
                            return Ok(false);
                        }
                        let plugin = m.roots.path(home, runtime::PLUGIN)?;
                        if current != change.before
                            && current.is_some_and(|v| plugin_present(&v.value, &plugin))
                        {
                            leftover(format!(
                                "HKCU {VAR} changed; kept value containing {} and released receipt",
                                plugin.display()
                            ));
                        } else {
                            eprintln!("warning: HKCU {VAR} no longer includes the installed change; released receipt");
                        }
                        return Ok(false);
                    }
                }
                let (before, after) = if *restore {
                    (Some(&change.after), change.before.as_ref())
                } else {
                    (change.before.as_ref(), Some(&change.after))
                };
                write_registry(home, &m.roots, *setting, before, after)?;
                *setting.receipt(&mut m.external) =
                    if *restore { None } else { Some(change.clone()) };
            }
        }
        Ok(true)
    }
}

fn write_registry(
    home: &Path,
    roots: &Roots,
    setting: Setting,
    before: Option<&EnvValue>,
    after: Option<&EnvValue>,
) -> Result<()> {
    let scratch = ProbeDirectory::new()?;
    let out = powershell(REG_WRITE, &scratch.0, home, roots)?
        .env("WF_REG_NAME", setting.name())
        .env("WF_REG_KEY", setting.key())
        .env("WF_PLUGIN_BEFORE", serde_json::to_string(&before)?)
        .env("WF_PLUGIN_AFTER", serde_json::to_string(&after)?)
        .output()?;
    ensure!(
        out.status.success(),
        "failed to update HKCU {} (value changed or inaccessible)",
        setting.name()
    );
    Ok(())
}

#[cfg(windows)]
pub(super) fn broadcast_environment() {
    #[link(name = "user32")]
    extern "system" {
        fn SendMessageTimeoutW(
            hwnd: isize,
            msg: u32,
            wparam: usize,
            lparam: isize,
            flags: u32,
            timeout: u32,
            result: *mut usize,
        ) -> isize;
    }
    // The Win32 timeout applies per window. Bound the caller's total wait as
    // well. The sending thread owns the string until the API returns.
    let (done, wait) = std::sync::mpsc::channel();
    if std::thread::Builder::new()
        .spawn(move || {
            let name: Vec<u16> = "Environment\0".encode_utf16().collect();
            unsafe {
                SendMessageTimeoutW(
                    0xffff,
                    0x1a,
                    0,
                    name.as_ptr() as isize,
                    2,
                    200,
                    std::ptr::null_mut(),
                );
            }
            let _ = done.send(());
        })
        .is_ok()
    {
        let _ = wait.recv_timeout(std::time::Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn system_powershell_ignores_process_systemroot() {
        let path = system_powershell().unwrap();
        assert!(path.is_absolute() && path.is_file());
        if let Some(expected) = std::env::var_os("WF_TEST_EXPECTED_SYSTEM_POWERSHELL") {
            let home = std::env::temp_dir();
            let command = powershell("", &home, &home, &Roots::defaults(&home).unwrap()).unwrap();
            assert_eq!(command.get_program(), expected);
            return;
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "install::effects::tests::system_powershell_ignores_process_systemroot",
            ])
            .env("SystemRoot", "untrusted-root")
            .env("PATH", "untrusted-path")
            .env("WF_TEST_POWERSHELL", "untrusted-fixture")
            .env("WF_TEST_EXPECTED_SYSTEM_POWERSHELL", path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn absent_registration_messages() {
        for line in [
            "No MCP server named \"pipeline_workers\". Configured servers: a, b",
            "error: No MCP server found with name: pipeline_workers",
        ] {
            assert!(reports_absent(line), "{line}");
        }
        for line in [
            "No MCP server named \"pipeline_workers_2\". Configured servers: a",
            "Failed to connect",
            "",
        ] {
            assert!(!reports_absent(line), "{line}");
        }
    }

    #[test]
    fn claude_code_2_1_stdio_receipt_uses_command_args_and_environment() {
        let node = r"C:\Program Files\nodejs\node.exe";
        let server = concat!(r"C:\Users", r"\x\.wf\bridge\src\server.mjs");
        for env in [vec![], vec![r"WF_HOME=C:\x".to_owned()]] {
            let expected = digest(node, server, &env);
            let rows = env.iter().map(|v| format!("    {v}\n")).collect::<String>();
            for status in ["Connected", "Failed to connect"] {
                let get = format!("pipeline_workers:\n  Scope: User config (available in all your projects)\n  Status: {status}\n  Type: stdio\n  Command: {node}\n  Args: {server}\n  Environment:\n{rows}\nTo remove this server, run: claude mcp remove \"pipeline_workers\" -s user\n");
                assert_eq!(parse_receipt(&get).digest.as_ref(), Some(&expected));
            }
        }
    }
}
