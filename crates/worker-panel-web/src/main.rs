#![cfg_attr(windows, windows_subsystem = "windows")]

mod open;
#[path = "../../wf-harness/src/t3_session.rs"]
mod t3_session;

use std::{io, path::PathBuf};
use worker_panel_web::{
    config::{Config, load_token},
    server::{App, Logger},
};

#[cfg(windows)]
struct Instance(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl Instance {
    fn acquire(profile: &std::path::Path) -> io::Result<Self> {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
            System::Threading::CreateMutexW,
        };
        let name = worker_panel_web::config::instance_mutex_name(profile)?;
        // SAFETY: the NUL-terminated UTF-16 name lives through the call; no security attributes.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: read the creating thread's last error immediately and close our own handle on conflict.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "worker-panel-web is already running",
            ));
        }
        Ok(Self(handle))
    }
}
#[cfg(windows)]
impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: this handle is owned by this guard and closed once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn canonical_profile_mutex_is_shared_by_aliases_and_isolates_profiles() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let child = first.path().join("child");
    std::fs::create_dir(&child).unwrap();
    let guard = Instance::acquire(first.path()).unwrap();
    let _other = Instance::acquire(second.path()).unwrap();
    let alias = child.join("..");
    assert!(
        matches!(Instance::acquire(&alias), Err(e) if e.kind() == io::ErrorKind::AlreadyExists)
    );
    drop(guard);
    assert!(Instance::acquire(&alias).is_ok());
}

const USAGE: &str = "usage: worker-panel-web [serve|token-path|check|open [--session <id>|--t3-thread] [--print-url] [--no-browser]]";

fn run(command: &str, flags: &[String]) -> io::Result<()> {
    let mut session = None;
    let mut print_url = false;
    let mut no_browser = false;
    match command {
        "serve" | "token-path" | "check" if flags.is_empty() => (),
        "open" => {
            let mut args = flags.iter();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--print-url" => print_url = true,
                    "--no-browser" => no_browser = true,
                    "--session" if session.is_none() => {
                        let id = args
                            .next()
                            .filter(|id| worker_panel_web::settings::valid_open_session(id))
                            .ok_or_else(|| {
                                io::Error::other("expected a valid session id after --session")
                            })?;
                        session = Some(id.clone());
                    }
                    "--t3-thread" if session.is_none() => {
                        session = Some(t3_session::from_env().ok_or_else(|| {
                            io::Error::other("T3CODE_THREAD_ID is empty or unset")
                        })?);
                    }
                    _ => return Err(io::Error::other(USAGE)),
                }
            }
        }
        _ => return Err(io::Error::other(USAGE)),
    }
    let profile = std::env::var_os("WF_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".wf")))
        .ok_or_else(|| io::Error::other("cannot determine workflow home"))?;
    std::fs::create_dir_all(&profile)?;
    let profile = std::path::absolute(profile)?;
    let log_path = profile.join("state/panel/worker-panel-web.log");
    let logger = Logger::new(log_path.clone());
    let result = (|| {
        // Cover mutex/config/bind failures with the same error logging path.
        #[cfg(windows)]
        let _instance = if command == "serve" {
            Some(Instance::acquire(&profile)?)
        } else {
            None
        };
        let config = Config::load(&profile)?;
        match command {
            "open" => open::run(
                &config,
                &log_path,
                print_url,
                no_browser,
                session.as_deref(),
            ),
            "token-path" => {
                println!("{}", config.token_file.display());
                Ok(())
            }
            "check" => {
                println!("bind={}", config.address()?);
                Ok(())
            }
            "serve" => {
                let token = load_token(&config.token_file)?;
                if token.regenerated {
                    logger.event("token regenerated: existing file was empty or corrupt")?;
                }
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .max_blocking_threads(32)
                    .enable_all()
                    .build()?;
                runtime.block_on(async {
                    App::new(&config, token.value, log_path.clone())
                        .bind_and_serve(&config)
                        .await
                })
            }
            _ => Err(io::Error::other(USAGE)),
        }
    })();
    if command == "serve"
        && let Err(error) = &result
    {
        let _ = logger.event(&format!("serve failure: {error}"));
    }
    result
}

#[cfg(windows)]
fn attach_parent_console() -> io::Result<()> {
    use std::{fs::OpenOptions, os::windows::io::IntoRawHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType},
        System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
            STD_OUTPUT_HANDLE, SetStdHandle,
        },
    };
    // Save redirected handles because AttachConsole can replace the process standard handles.
    let saved = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|kind| {
        // SAFETY: querying process-owned standard handles; no ownership transfer.
        let handle = unsafe { GetStdHandle(kind) };
        let redirected = !handle.is_null()
            && handle != INVALID_HANDLE_VALUE
            && matches!(
                unsafe { GetFileType(handle) },
                FILE_TYPE_DISK | FILE_TYPE_PIPE
            );
        (kind, handle, redirected)
    });
    // SAFETY: attach only to a parent's existing console; do not allocate a visible window.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
    for (kind, previous, redirected) in saved {
        let handle = if redirected {
            previous
        } else {
            match OpenOptions::new().write(true).open("CONOUT$") {
                Ok(file) => file.into_raw_handle(), // Owned by the process until exit.
                Err(_) => continue,                 // No parent console, e.g. Explorer launch.
            }
        };
        // SAFETY: valid redirected or newly opened console handle, kept alive until exit.
        if unsafe { SetStdHandle(kind, handle) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("serve");
    #[cfg(windows)]
    if command != "serve"
        && let Err(error) = attach_parent_console()
    {
        eprintln!("console setup failed: {error}");
    }
    let result = run(command, args.get(1..).unwrap_or_default());
    if let Err(error) = result {
        eprintln!("worker-panel-web: {error}");
        std::process::exit(1);
    }
}
