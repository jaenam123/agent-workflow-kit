//! Authenticated newline-delimited requests to the local bridge scheduler.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

fn address(state: &Path) -> io::Result<String> {
    let native = fs::canonicalize(state)?;
    let path = native
        .to_str()
        .ok_or_else(|| io::Error::other("non-Unicode state path"))?;
    let path = match path.strip_prefix(r"\\?\UNC\") {
        Some(unc) => format!(r"\\{unc}"),
        None => path.trim_start_matches(r"\\?\").to_owned(),
    };
    let digest = format!("{:x}", Sha256::digest(path.to_lowercase().as_bytes()));
    Ok(format!(r"\\.\pipe\wf-bridge-v1-{}", &digest[..24]))
}

fn authenticated_frame(state: &Path, mut body: Value) -> io::Result<Vec<u8>> {
    let contents = fs::read_to_string(state.join("scheduler.token"))?;
    let token = contents.trim();
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid scheduler token"));
    }
    body["protocol"] = json!(3);
    body["token"] = json!(token);
    let mut frame = serde_json::to_vec(&body)?;
    frame.push(b'\n');
    Ok(frame)
}

fn request(state: &Path, body: Value) -> io::Result<Value> {
    let frame = authenticated_frame(state, body)?;
    // SECURITY_SQOS_PRESENT limits pipe-server impersonation to anonymous.
    let mut pipe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(0x0010_0000)
        .open(address(state)?)?;
    pipe.write_all(&frame)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut ready = 0;
        if unsafe {
            PeekNamedPipe(
                pipe.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut ready,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if ready == 0 {
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        let len = (ready as usize).min(buf.len());
        let n = pipe.read(&mut buf[..len])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        bytes.extend_from_slice(&buf[..n]);
        if bytes.len() > 256 * 1024 {
            return Err(io::Error::other("oversized scheduler response"));
        }
        if let Some(end) = bytes.iter().position(|&b| b == b'\n') {
            let result: Value = serde_json::from_slice(&bytes[..end])?;
            if result["ok"] != true {
                return Err(io::Error::other(
                    result["error"]
                        .as_str()
                        .unwrap_or("invalid scheduler response")
                        .to_owned(),
                ));
            }
            return Ok(result);
        }
    }
}

pub fn control(state: &Path, action: &str, force: bool, yes: bool) -> io::Result<bool> {
    if force {
        let preview = request(state, json!({"type":action,"force":true,"yes":false}))?;
        if preview["requires_yes"] != true {
            return Err(io::Error::other("scheduler did not confirm preview"));
        }
        println!("Jobs affected: {}", preview["jobs"]);
        if !yes {
            eprintln!("Pass --force --yes to confirm.");
            return Ok(false);
        }
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&request(
            state,
            json!({"type":action,"force":force,"yes":yes})
        )?)?
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authenticated_status_frame_uses_fake_bridge_state() {
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::Layout::new(tmp.path().into()).bridge;
        fs::create_dir_all(&state).unwrap();
        let token_path = state.join("scheduler.token");
        fs::write(&token_path, "invalid").unwrap();
        assert!(authenticated_frame(&state, json!({"type":"status"})).is_err());
        let token = "a".repeat(64);
        fs::write(token_path, &token).unwrap();
        let frame = authenticated_frame(&state, json!({"type":"status"})).unwrap();
        assert_eq!(frame.last(), Some(&b'\n'));
        assert_eq!(
            serde_json::from_slice::<Value>(&frame).unwrap(),
            json!({"type":"status","protocol":3,"token":token})
        );
        assert!(address(&state)
            .unwrap()
            .starts_with(r"\\.\pipe\wf-bridge-v1-"));
    }
}
