use std::{
    fs::{self, File, TryLockError},
    io::{self, Read},
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TTL_SECONDS: u64 = 60;
pub(crate) const SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);

fn now_seconds() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(io::Error::other)
}

// The lock has a stable name because each issue atomically replaces the ticket
// file. Both the CLI and server take it across their whole file transaction.
fn lock_file(dir: &Path) -> io::Result<File> {
    let path = dir.join("open-ticket.lock");
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    options.write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    match options.open(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            match crate::config::create_private_file(&path, true) {
                Ok(file) => Ok(file),
                // Another process can win creation. Reopen using the access
                // needed for locking, including under a restricted Windows token.
                Err(create_error) => options.open(&path).map_err(|_| create_error),
            }
        }
        result => result,
    }
}

fn lock_for_issue(lock: &File, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for open-ticket.lock",
                    ));
                }
                thread::sleep(remaining.min(Duration::from_millis(25)));
            }
        }
    }
}

pub fn issue(profile: &Path) -> io::Result<String> {
    let dir = profile.join("state/panel");
    fs::create_dir_all(&dir)?;
    let lock = lock_file(&dir)?;
    lock_for_issue(&lock, Duration::from_secs(5))?;
    let value = crate::random_hex(32)?;
    let expiry = now_seconds()? + TTL_SECONDS;
    crate::config::write_private_atomic(
        &dir.join("open-ticket"),
        format!("{value} {expiry}\n").as_bytes(),
    )?;
    Ok(value)
}

fn valid_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse(record: &str) -> Option<(&str, u64)> {
    let (value, expiry) = record
        .strip_suffix('\n')
        .unwrap_or(record)
        .split_once(' ')?;
    if !valid_hex(value) || expiry.len() > 20 || !expiry.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((value, expiry.parse().ok()?))
}

#[cfg(unix)]
fn private_ticket(file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let metadata = file.metadata()?;
    // SAFETY: geteuid takes no arguments and returns the effective process UID.
    Ok(metadata.is_file()
        && metadata.uid() == unsafe { geteuid() }
        && metadata.mode() & 0o7777 == 0o600)
}

#[cfg(windows)]
use crate::config::owned_by_process_user as private_ticket;

pub(crate) fn consume(profile: &Path, submitted: &str) -> io::Result<bool> {
    consume_checked(profile, submitted, private_ticket)
}

fn consume_checked(
    profile: &Path,
    submitted: &str,
    private: impl FnOnce(&File) -> io::Result<bool>,
) -> io::Result<bool> {
    if !valid_hex(submitted) {
        return Ok(false);
    }
    let dir = profile.join("state/panel");
    let lock = lock_file(&dir)?;
    // A concurrent issuer is transient. Let the caller retry after it finishes.
    lock.try_lock()?;
    let path = dir.join("open-ticket");
    let mut record = String::new();
    // Longest valid record is 64 hex + space + 20 decimal digits + newline.
    let file = match File::open(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    if !private(&file)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "ticket failed owner or permission check",
        ));
    }
    file.take(87).read_to_string(&mut record)?;
    let Some((expected, expiry)) = parse(&record) else {
        return Ok(false);
    };
    if now_seconds()? >= expiry {
        fs::remove_file(path)?;
        return Ok(false);
    }
    if !crate::auth::token_matches(expected, submitted) {
        return Ok(false);
    }
    fs::remove_file(path)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_replaces_and_redeems_one_private_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = home.join("state/panel/open-ticket");
        let first = issue(home).unwrap();
        let before = now_seconds().unwrap();
        let second = issue(home).unwrap();
        assert_ne!(first, second);
        let record = fs::read_to_string(&path).unwrap();
        let (stored, expiry) = parse(&record).unwrap();
        assert_eq!(stored, second);
        assert!((before + TTL_SECONDS..=now_seconds().unwrap() + TTL_SECONDS).contains(&expiry));
        assert!(!consume(home, &first).unwrap());
        assert!(consume(home, &second).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn rejects_expiry_and_invalid_records() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let value = issue(home).unwrap();
        let path = home.join("state/panel/open-ticket");
        for expiry in [now_seconds().unwrap(), 0] {
            crate::config::write_private_atomic(&path, format!("{value} {expiry}").as_bytes())
                .unwrap();
            assert!(!consume(home, &value).unwrap());
            assert!(!path.exists());
        }
        for record in [
            format!("{value} 9999999999 extra"),
            format!("{value} -1"),
            format!("{value} 000000000000000000009999999999"),
            format!("{value} 9999999999\nextra"),
            "abc 9999999999".into(),
        ] {
            crate::config::write_private_atomic(&path, record.as_bytes()).unwrap();
            assert!(!consume(home, &value).unwrap());
            assert!(path.is_file());
        }
    }

    #[test]
    fn untrusted_owner_cannot_redeem() {
        let dir = tempfile::tempdir().unwrap();
        let value = issue(dir.path()).unwrap();
        let error = consume_checked(dir.path(), &value, |_| Ok(false)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(dir.path().join("state/panel/open-ticket").is_file());
    }

    #[test]
    fn held_lock_times_out_for_issuer() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock_file(dir.path()).unwrap();
        held.try_lock().unwrap();
        let other = lock_file(dir.path()).unwrap();
        let error = lock_for_issue(&other, Duration::from_millis(50)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[cfg(unix)]
    #[test]
    fn unix_files_are_private_and_reject_wide_ticket_permissions() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let value = issue(dir.path()).unwrap();
        let panel = dir.path().join("state/panel");
        for name in ["open-ticket", "open-ticket.lock"] {
            assert_eq!(
                fs::metadata(panel.join(name)).unwrap().mode() & 0o7777,
                0o600
            );
        }
        fs::set_permissions(panel.join("open-ticket"), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            consume(dir.path(), &value).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
