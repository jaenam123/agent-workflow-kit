#[cfg(any(windows, test))]
mod browser;

use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use worker_panel_web::{config::Config, ticket};

#[cfg(windows)]
fn spawn_windows(exe: &Path, argument: &str, flags: u32) -> io::Result<()> {
    use std::{os::windows::ffi::OsStrExt, ptr::null};
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            CreateProcessW, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
        },
    };

    // The two callers supply a single whitespace-free argument: serve or the
    // app URL built from a SocketAddr and hex. lpApplicationName is explicit.
    let path: Vec<_> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut line: Vec<_> = [b'"' as u16]
        .into_iter()
        .chain(exe.as_os_str().encode_wide())
        .chain("\" ".encode_utf16())
        .chain(argument.encode_utf16())
        .chain(Some(0))
        .collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESTDHANDLES,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: both strings and structures live through CreateProcessW. Null
    // stdio and bInheritHandles=FALSE prevent the child retaining a CLI pipe.
    unsafe {
        if CreateProcessW(
            path.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            flags,
            null(),
            null(),
            &startup,
            &mut process,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(())
}

#[cfg(windows)]
fn spawn_server() -> io::Result<()> {
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, DETACHED_PROCESS,
    };
    spawn_windows(
        &std::env::current_exe()?,
        "serve",
        DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP,
    )
}

#[cfg(not(windows))]
fn spawn_server() -> io::Result<()> {
    use std::process::{Command, Stdio};
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn()?;
    Ok(())
}

fn verify_panel(mut stream: TcpStream, addr: SocketAddr) -> io::Result<()> {
    let timeout = Duration::from_secs(2);
    let deadline = Instant::now() + timeout;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "GET /login HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )?;
    let mut head = Vec::new();
    let mut chunk = [0; 1024];
    while head.len() < 8192 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        stream.set_read_timeout(Some(remaining))?;
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&chunk[..n]);
        if let Some(end) = head.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            if let Ok(text) = std::str::from_utf8(&head[..end]) {
                let mut lines = text.split("\r\n");
                let ok = lines.next().is_some_and(|s| s.starts_with("HTTP/1.1 200 "));
                let mut markers = lines.filter_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("X-Worker-Panel")
                        .then(|| value.trim())
                });
                if ok && markers.next() == Some("1") && markers.next().is_none() {
                    return Ok(());
                }
            }
            break;
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "missing or invalid panel login response",
    ))
}

fn check_listener(stream: TcpStream, addr: SocketAddr) -> io::Result<()> {
    verify_panel(stream, addr).map_err(|e| io::Error::new(e.kind(),
        format!("could not identify worker panel at {addr}; another process may be using the port: {e}")))
}

fn ensure_server(addr: SocketAddr) -> io::Result<()> {
    let probe = Duration::from_millis(100);
    if let Ok(stream) = TcpStream::connect_timeout(&addr, probe) {
        return check_listener(stream, addr);
    }
    spawn_server()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(stream) = TcpStream::connect_timeout(
            &addr,
            probe.min(deadline.saturating_duration_since(Instant::now())),
        ) {
            return check_listener(stream, addr);
        }
        thread::sleep(probe.min(deadline.saturating_duration_since(Instant::now())));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "server did not start within 10 seconds",
    ))
}

pub(super) fn run(
    config: &Config,
    log: &Path,
    print_url: bool,
    no_browser: bool,
    session: Option<&str>,
) -> io::Result<()> {
    let addr = config.address()?;
    if addr.port() == 0 {
        return Err(io::Error::other("open requires a configured nonzero port"));
    }
    ensure_server(addr).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("starting panel: {e}. See {}", log.display()),
        )
    })?;
    let value = ticket::issue(&config.home)?;
    let mut url = format!("http://{addr}/open?ticket={value}");
    if let Some(id) = session {
        url.push_str("&session=");
        url.push_str(id);
    }
    if print_url || (cfg!(not(windows)) && !no_browser) {
        println!(
            "{url}\nExpires in {} seconds and works once.",
            ticket::TTL_SECONDS
        );
    }
    #[cfg(windows)]
    if !no_browser {
        browser::launch(&url)?;
    }
    Ok(())
}
