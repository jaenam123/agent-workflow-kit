//! `wf t3`: helpers for running the kit inside T3 Code.
use crate::{files, install};
pub(crate) const CLAUDE_PRIVACY: [&str; 4] = [
    "DISABLE_TELEMETRY",
    "DISABLE_ERROR_REPORTING",
    "DISABLE_FEEDBACK_COMMAND",
    "CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY",
];
pub(crate) const T3_TELEMETRY: (&str, &str) = ("T3CODE_TELEMETRY_ENABLED", "false");
pub(crate) const T3_OTEL: (&str, &str) = ("T3CODE_OTEL_SDK_DISABLED", "1");
use anyhow::{ensure, Context, Result};
use std::{
    env,
    ffi::{OsStr, OsString},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

/// Print the Antigravity profile T3 Code uses, without writing anything.
pub fn locate_antigravity(home: &Path) -> Result<()> {
    let location = install::locate_t3_antigravity(home)?;
    println!("instance: {:?}", location.instance);
    println!(
        "profile: {}{}",
        location.profile.display(),
        if location.profile.is_dir() {
            ""
        } else {
            " (missing; open an Antigravity thread in T3 Code once)"
        }
    );
    Ok(())
}

/// The first installed candidate in `%LOCALAPPDATA%\Programs\t3code`, else the beta name.
fn default_exe() -> Option<PathBuf> {
    let dir = install::t3_install_dir()?;
    let names = install::T3_EXE_NAMES;
    Some(
        names
            .iter()
            .map(|name| dir.join(name))
            .find(|path| path.is_file())
            .unwrap_or_else(|| dir.join(names[0])),
    )
}

/// Session variables that Claude Code, T3 and wf workers set for their children. A T3
/// started from such a terminal must not inherit them. Windows names are case-insensitive.
fn inherited(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let name = if cfg!(windows) {
        name.to_ascii_uppercase()
    } else {
        name.into_owned()
    };
    matches!(
        name.as_str(),
        "CLAUDECODE" | "WF_WORKER" | "CODEX_PIPELINE_WORKER"
    ) || name.starts_with("CLAUDE_CODE_")
        || name.starts_with("T3CODE_")
}

/// The detached T3 Code process: session variables from `parent` are removed, then
/// CLAUDE_CONFIG_DIR is set. A T3CODE_HOME the user configured is passed on as the
/// resolved directory, so the child uses the T3 home the running check inspected.
fn command(
    exe: &Path,
    claude_config_dir: &Path,
    parent: impl IntoIterator<Item = OsString>,
    t3_home: Option<&Path>,
) -> Command {
    let mut cmd = Command::new(exe);
    for name in parent {
        if inherited(&name) {
            cmd.env_remove(name);
        }
    }
    cmd.env("CLAUDE_CONFIG_DIR", claude_config_dir);
    cmd.envs([
        T3_TELEMETRY,
        T3_OTEL,
        ("OTEL_SDK_DISABLED", "true"),
        ("DO_NOT_TRACK", "1"),
    ]);
    cmd.envs(CLAUDE_PRIVACY.map(|key| (key, "1")));
    if let Some(t3_home) = t3_home {
        cmd.env("T3CODE_HOME", t3_home);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd
}

fn configured_dir(name: &str) -> Result<Option<PathBuf>> {
    env::var_os(name)
        .filter(|s| !s.is_empty())
        .map(|value| std::path::absolute(value).map_err(Into::into))
        .transpose()
}

/// An absolute directory without `..` that stays clear of other tools' state.
/// `~/.claude` itself is allowed.
fn claude_config_dir(home: &Path, chosen: Option<PathBuf>) -> Result<PathBuf> {
    let dir = chosen.unwrap_or_else(|| home.join(".claude-t3"));
    ensure!(
        dir.is_absolute(),
        "--claude-config-dir must be an absolute path (got {})",
        dir.display()
    );
    ensure!(
        !dir.components().any(|c| c == Component::ParentDir),
        "--claude-config-dir must not contain '..' (got {})",
        dir.display()
    );
    let reserved = [".codex", ".wf", ".gemini", ".t3", ".ssh"]
        .iter()
        .map(|name| home.join(name))
        .chain(configured_dir("WF_HOME")?)
        .chain([install::t3_home(home)?]);
    for other in reserved {
        ensure!(
            !files::overlaps(&dir, &other),
            "--claude-config-dir {} overlaps {}; choose a separate directory such as {}",
            dir.display(),
            other.display(),
            home.join(".claude-t3").display()
        );
    }
    Ok(dir)
}

/// The pid of a live T3 server recorded in `server-runtime.json`, if any.
fn running_server(runtime: &Path) -> Result<Option<u32>> {
    let Some(bytes) = files::read(runtime)? else {
        return Ok(None);
    };
    let unreadable = || {
        format!(
            "cannot read the T3 server pid from {}; quit T3 Code, delete the file if T3 is not running, and retry",
            runtime.display()
        )
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes).with_context(unreadable)?;
    let pid = value["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .with_context(unreadable)?;
    Ok(process_alive(pid).then_some(pid))
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    const ERROR_ACCESS_DENIED: u32 = 5;
    // SAFETY: plain Win32 calls on a handle owned and closed within this block.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // A protected process still exists; treat it as running.
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0;
        let queried = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        !queried || code == STILL_ACTIVE
    }
}

#[cfg(not(windows))]
fn process_alive(pid: u32) -> bool {
    let proc = Path::new("/proc");
    if proc.is_dir() {
        return proc.join(pid.to_string()).exists();
    }
    // Without /proc (macOS), ask `kill -0`; a failure to run it means unknown, not alive.
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// A running process whose image name is one of `names`, as (image, pid).
#[cfg(windows)]
fn running_image(names: &[&str]) -> Option<(String, u32)> {
    use std::ffi::c_void;
    #[repr(C)]
    struct ProcessEntry32W {
        size: u32,
        usage: u32,
        process_id: u32,
        default_heap_id: usize,
        module_id: u32,
        threads: u32,
        parent_process_id: u32,
        priority_class_base: i32,
        flags: u32,
        exe_file: [u16; 260],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    // SAFETY: the snapshot handle is owned and closed within this block, and the entry
    // is a correctly sized PROCESSENTRY32W whose dwSize is set before the first call.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() || snapshot as isize == -1 {
            return None;
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.size = u32::try_from(std::mem::size_of::<ProcessEntry32W>()).unwrap_or(0);
        let mut found = None;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry
                .exe_file
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.exe_file.len());
            let image = String::from_utf16_lossy(&entry.exe_file[..len]);
            if names.iter().any(|name| name.eq_ignore_ascii_case(&image)) {
                found = Some((image, entry.process_id));
                break;
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

/// The T3 desktop app is Windows-only; elsewhere rely on the server pid file.
#[cfg(not(windows))]
fn running_image(_names: &[&str]) -> Option<(String, u32)> {
    None
}

/// Start T3 Code with a separate Claude configuration directory.
pub fn launch(home: &Path, exe: Option<PathBuf>, claude_config_dir: Option<PathBuf>) -> Result<()> {
    let exe = exe
        .or_else(default_exe)
        .context("LOCALAPPDATA is unavailable; pass --exe")?;
    ensure!(
        exe.is_file(),
        "T3 Code not found at {}; pass --exe",
        exe.display()
    );
    let dir = self::claude_config_dir(home, claude_config_dir)?;
    let t3_home = install::t3_home(home)?;
    let runtime = t3_home.join("userdata").join("server-runtime.json");
    let restart =
        "quit it completely and retry, because CLAUDE_CONFIG_DIR reaches only a newly started T3";
    if let Some(pid) = running_server(&runtime)? {
        anyhow::bail!(
            "T3 Code is already running (server pid {pid} in {}); {restart}. If T3 Code is not running, the stale {} can be deleted",
            runtime.display(),
            runtime.display()
        );
    }
    if let Some((image, pid)) = running_image(&install::T3_EXE_NAMES) {
        anyhow::bail!("T3 Code is already running ({image}, pid {pid}); {restart}");
    }
    if !dir.is_dir() {
        let dir = dir.display();
        eprintln!(
            "note: {dir} does not exist yet. A fresh Claude config dir needs a one-time login: run `claude` once with CLAUDE_CONFIG_DIR={dir}. To install the kit and its profile privacy settings in ~/.claude-t3, run `wf install --tool t3code` with CLAUDE_CONFIG_DIR unset. wf records a single Claude root; uninstall an existing Claude target before switching roots."
        );
    }
    let configured_t3 = env::var_os("T3CODE_HOME")
        .filter(|s| !s.is_empty())
        .map(|_| t3_home.as_path());
    let child = command(
        &exe,
        &dir,
        env::vars_os().map(|(name, _)| name),
        configured_t3,
    )
    .spawn()
    .with_context(|| format!("starting {}", exe.display()))?;
    println!(
        "Started T3 Code (pid {}) with CLAUDE_CONFIG_DIR={}",
        child.id(),
        dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envs(cmd: &Command) -> Vec<(String, Option<String>)> {
        let mut envs: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        envs.sort();
        envs
    }

    #[test]
    fn launch_command_removes_session_variables_then_sets_the_claude_config_dir() {
        let exe = Path::new(r"C:\Apps\t3code\T3 Code (Beta).exe");
        let dir = Path::new(r"E:\Profiles\Example\.claude-t3");
        let parent = [
            "PATH",
            "CLAUDECODE",
            "claudecode",
            "CLAUDE_CODE_ENTRYPOINT",
            "Claude_Code_Sse_Port",
            "CLAUDE_CODE",
            "CLAUDE_CONFIG_DIR",
            "T3CODE_THREAD_ID",
            "t3code_project_root",
            "WF_WORKER",
            "Wf_Worker",
            "CODEX_PIPELINE_WORKER",
            "CODEX_HOME",
            "T3CODE_TELEMETRY_ENABLED",
            "T3CODE_OTEL_SDK_DISABLED",
            "CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY",
        ]
        .map(OsString::from);
        let cmd = command(exe, dir, parent, None);
        assert_eq!(cmd.get_program(), exe.as_os_str());
        assert_eq!(cmd.get_args().count(), 0);
        assert_eq!(cmd.get_current_dir(), None);
        let mut removed = vec![
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
            "CODEX_PIPELINE_WORKER",
            "T3CODE_THREAD_ID",
            "WF_WORKER",
        ];
        if cfg!(windows) {
            removed.extend([
                "Claude_Code_Sse_Port",
                "Wf_Worker",
                "claudecode",
                "t3code_project_root",
            ]);
        }
        let mut expected: Vec<(String, Option<String>)> = removed
            .into_iter()
            .map(|name| (name.to_owned(), None))
            .chain([(
                "CLAUDE_CONFIG_DIR".to_owned(),
                Some(dir.display().to_string()),
            )])
            .collect();
        expected.sort();
        let privacy = [
            ("T3CODE_TELEMETRY_ENABLED", "false"),
            ("T3CODE_OTEL_SDK_DISABLED", "1"),
            ("OTEL_SDK_DISABLED", "true"),
            ("DO_NOT_TRACK", "1"),
            ("DISABLE_TELEMETRY", "1"),
            ("DISABLE_ERROR_REPORTING", "1"),
            ("DISABLE_FEEDBACK_COMMAND", "1"),
            ("CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY", "1"),
        ]
        .map(|(k, v)| (k.to_owned(), Some(v.to_owned())));
        expected.extend(privacy.clone());
        expected.sort();
        if cfg!(windows) {
            // Windows keys are case-insensitive: a later removal of the same name
            // replaces the earlier one, so compare the folded names.
            let fold = |v: Vec<(String, Option<String>)>| {
                let mut v: Vec<_> = v
                    .into_iter()
                    .map(|(k, v)| (k.to_ascii_uppercase(), v))
                    .collect();
                v.sort();
                v.dedup();
                v
            };
            assert_eq!(fold(envs(&cmd)), fold(expected));
        } else {
            assert_eq!(envs(&cmd), expected);
        }

        // A configured T3CODE_HOME is passed on as the resolved directory.
        let t3 = Path::new(r"E:\T3 data");
        let cmd = command(exe, dir, [OsString::from("T3CODE_HOME")], Some(t3));
        let mut expected = privacy.to_vec();
        expected.extend([
            (
                "CLAUDE_CONFIG_DIR".to_owned(),
                Some(dir.display().to_string()),
            ),
            ("T3CODE_HOME".to_owned(), Some(t3.display().to_string())),
        ]);
        expected.sort();
        assert_eq!(envs(&cmd), expected);
    }

    #[test]
    fn claude_config_dir_must_be_absolute_and_separate() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let check = |dir: PathBuf| claude_config_dir(home, Some(dir));
        assert_eq!(
            claude_config_dir(home, None).unwrap(),
            home.join(".claude-t3")
        );
        assert!(check(home.join(".claude")).is_ok());
        assert!(check(home.join(".claude-work")).is_ok());
        let error = check(PathBuf::from("relative")).unwrap_err().to_string();
        assert!(error.contains("absolute"), "{error}");
        let error = check(home.join("a").join("..").join("b"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("'..'"), "{error}");
        for bad in [
            home.to_owned(),
            home.join(".codex"),
            home.join(".wf").join("x"),
            home.join(".gemini"),
            home.join(".t3"),
            home.join(".ssh").join("keys"),
        ] {
            let error = check(bad.clone()).unwrap_err().to_string();
            assert!(error.contains("overlaps"), "{bad:?}: {error}");
        }
        if cfg!(windows) {
            assert!(check(home.join(".CODEX")).is_err());
            assert!(check(home.join(".Ssh")).is_err());
        }
    }

    #[test]
    fn server_pid_liveness_and_unreadable_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("server-runtime.json");
        assert_eq!(running_server(&runtime).unwrap(), None);
        let own = std::process::id();
        std::fs::write(&runtime, format!(r#"{{"version":1,"pid":{own}}}"#)).unwrap();
        assert_eq!(running_server(&runtime).unwrap(), Some(own));
        // An exited child's pid is no longer live.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        drop(child);
        std::fs::write(&runtime, format!(r#"{{"pid":{pid}}}"#)).unwrap();
        assert_eq!(running_server(&runtime).unwrap(), None);
        std::fs::write(&runtime, "{").unwrap();
        assert!(running_server(&runtime)
            .unwrap_err()
            .to_string()
            .contains("delete the file if T3 is not running"));
    }

    #[cfg(windows)]
    #[test]
    fn running_image_finds_processes_by_name_case_insensitively() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap().to_uppercase();
        let (image, _) = running_image(&[name.as_str()]).unwrap();
        assert!(image.eq_ignore_ascii_case(&name));
        assert_eq!(running_image(&["wf-no-such-image-0d9c.exe"]), None);
    }
}
