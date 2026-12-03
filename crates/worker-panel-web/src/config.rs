use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

#[cfg(windows)]
pub fn instance_mutex_name(profile: &Path) -> io::Result<Vec<u16>> {
    use sha2::{Digest, Sha256};
    use std::os::windows::ffi::OsStrExt;
    let canonical = fs::canonicalize(profile)?;
    let mut hash = Sha256::new();
    for unit in canonical.as_os_str().encode_wide() {
        hash.update(unit.to_le_bytes());
    }
    Ok(format!("Local\\worker-panel-web-{:x}\0", hash.finalize())
        .encode_utf16()
        .collect())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub bind: String,
    #[serde(skip)]
    pub home: PathBuf,
    #[serde(skip)]
    pub state_dir: PathBuf,
    #[serde(skip)]
    pub token_file: PathBuf,
    #[serde(default)]
    pub extra_hosts: Vec<String>,
}

impl Config {
    pub fn defaults(profile: &Path) -> Self {
        Self {
            home: profile.to_owned(),
            bind: "127.0.0.1:8765".into(),
            state_dir: profile.join("state/panel/remote"),
            token_file: profile.join("state/panel/access.token"),
            extra_hosts: Vec::new(),
        }
    }

    pub fn load(profile: &Path) -> io::Result<Self> {
        let path = profile.join("state/panel/config.json");
        if !path.exists() {
            fs::create_dir_all(path.parent().unwrap())?;
            let bytes = serde_json::to_vec_pretty(&Self::defaults(profile))?;
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    f.write_all(&bytes)?;
                    f.sync_all()?;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        let mut config: Self = serde_json::from_slice(&fs::read(path)?)?;
        config.address()?;
        if config.extra_hosts.iter().any(|host| !valid_host(host)) {
            return Err(io::Error::other(
                "extra_hosts entries require an IP literal or a .ts.net hostname and an explicit port",
            ));
        }
        let defaults = Self::defaults(profile);
        config.home = defaults.home;
        config.state_dir = defaults.state_dir;
        config.token_file = defaults.token_file;
        Ok(config)
    }

    pub fn address(&self) -> io::Result<SocketAddr> {
        let addr: SocketAddr = self
            .bind
            .parse()
            .map_err(|_| io::Error::other("bind must be a literal IP:port"))?;
        let allowed = match addr.ip() {
            IpAddr::V4(ip) => {
                ip.is_loopback() || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1]))
            }
            IpAddr::V6(ip) => ip.is_loopback() || ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        };
        if !allowed || addr.ip().is_unspecified() {
            return Err(io::Error::other(
                "bind must be a specific loopback or Tailscale address; wildcard binds are refused",
            ));
        }
        Ok(addr)
    }
}

pub(crate) fn valid_host(value: &str) -> bool {
    let Ok(authority) = value.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let host = authority.host();
    if !value
        .strip_prefix(host)
        .and_then(|s| s.strip_prefix(':'))
        .is_some_and(|port| {
            !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        })
    {
        return false;
    }
    if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return ip.parse::<std::net::Ipv6Addr>().is_ok();
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    host.len() <= 253
        && host.to_ascii_lowercase().ends_with(".ts.net")
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub struct LoadedToken {
    pub value: String,
    pub regenerated: bool,
}

// Padding can span multiple reads. Keep at most one incomplete UTF-8 character
// between chunks and never allocate in proportion to the size of the file.
fn read_token(mut file: File) -> io::Result<Option<String>> {
    let mut token = String::with_capacity(64);
    let mut bom = false;
    let mut padding_after_token = false;
    let mut buf = [0; 1024];
    let mut pending = 0;
    loop {
        let n = file.read(&mut buf[pending..])?;
        if n == 0 {
            return Ok((pending == 0 && token.len() == 64).then_some(token));
        }
        let end = pending + n;
        let text = match std::str::from_utf8(&buf[..end]) {
            Ok(text) => text,
            Err(e) if e.error_len().is_none() => {
                std::str::from_utf8(&buf[..e.valid_up_to()]).expect("validated UTF-8 prefix")
            }
            Err(_) => return Ok(None),
        };
        for ch in text.chars() {
            if ch.is_whitespace() {
                padding_after_token |= !token.is_empty();
            } else if ch == '\u{feff}' && token.is_empty() && !bom {
                bom = true;
            } else if ch.is_ascii_hexdigit() && token.len() < 64 && !padding_after_token {
                token.push(ch);
            } else {
                return Ok(None);
            }
        }
        let consumed = text.len();
        buf.copy_within(consumed..end, 0);
        pending = end - consumed;
    }
}

#[cfg(unix)]
pub(crate) fn create_private_file(path: &Path, shared_lock: bool) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(shared_lock)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
type TokenUserBuffer = [usize;
    (size_of::<windows_sys::Win32::Security::TOKEN_USER>()
        + windows_sys::Win32::Security::SECURITY_MAX_SID_SIZE as usize)
        .div_ceil(size_of::<usize>())];

#[cfg(windows)]
fn process_user_sid(
    buffer: &mut TokenUserBuffer,
) -> io::Result<windows_sys::Win32::Security::PSID> {
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_USER, TokenUser};
    let mut returned_len = 0;
    // SAFETY: GetCurrentProcessToken is a pseudo-handle. The aligned buffer
    // holds TOKEN_USER and its SID, and the caller keeps it live while using the SID.
    unsafe {
        if GetTokenInformation(
            -4isize as _,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(buffer) as u32,
            &mut returned_len,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

#[cfg(windows)]
pub(crate) fn owned_by_process_user(file: &File) -> io::Result<bool> {
    use std::{os::windows::io::AsRawHandle, ptr::null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
            EqualSid, OWNER_SECURITY_INFORMATION,
        },
    };
    let mut user = TokenUserBuffer::default();
    let expected = process_user_sid(&mut user)?;
    let mut owner = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: query the open file handle. The returned descriptor owns the
    // owner SID and is released only after the comparison.
    unsafe {
        let status = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let matches = !owner.is_null() && EqualSid(owner, expected) != 0;
        LocalFree(descriptor);
        Ok(matches)
    }
}

#[cfg(windows)]
pub(crate) fn create_private_file(path: &Path, shared_lock: bool) -> io::Result<File> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows_sys::Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{
            ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, InitializeAcl,
            InitializeSecurityDescriptor, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
            SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE, SetSecurityDescriptorControl,
            SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        },
        System::SystemServices::SECURITY_DESCRIPTOR_REVISION,
    };
    let mut path: Vec<_> = path.as_os_str().encode_wide().collect();
    if path.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    path.push(0);
    // Aligned storage for TOKEN_USER and its embedded SID, and a one-entry ACL.
    const SID_BYTES: usize = SECURITY_MAX_SID_SIZE as usize;
    let mut user = TokenUserBuffer::default();
    let owner = process_user_sid(&mut user)?;
    let mut acl =
        [0u32; (size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() + SID_BYTES).div_ceil(4)];
    let acl_len = size_of_val(&acl) as u32;
    let acl = acl.as_mut_ptr().cast::<ACL>();
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let descriptor = (&raw mut descriptor).cast();
    // SAFETY: all pointers reference live, suitably aligned buffers through CreateFileW.
    unsafe {
        if InitializeAcl(acl, acl_len, ACL_REVISION) == 0
            || AddAccessAllowedAce(acl, ACL_REVISION, FILE_ALL_ACCESS, owner) == 0
            || InitializeSecurityDescriptor(descriptor, SECURITY_DESCRIPTOR_REVISION) == 0
            || SetSecurityDescriptorOwner(descriptor, owner, 0) == 0
            || SetSecurityDescriptorDacl(descriptor, 1, acl, 0) == 0
            || SetSecurityDescriptorControl(descriptor, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            path.as_ptr(),
            if shared_lock {
                GENERIC_READ | GENERIC_WRITE
            } else {
                GENERIC_WRITE
            },
            if shared_lock {
                FILE_SHARE_READ | FILE_SHARE_WRITE
            } else {
                0
            },
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(handle))
    }
}

pub fn load_token(path: &Path) -> io::Result<LoadedToken> {
    let regenerated = match File::open(path) {
        Ok(file) => {
            if let Some(value) = read_token(file)? {
                return Ok(LoadedToken {
                    value,
                    regenerated: false,
                });
            }
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error), // Permission/read errors are not corruption.
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let value = crate::random_hex(32)?;
    write_private_atomic(path, value.as_bytes())?;
    Ok(LoadedToken { value, regenerated })
}

pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", crate::random_hex(16)?));
    let mut file = create_private_file(&temp, false)
        .map_err(|e| io::Error::new(e.kind(), format!("creating private token file: {e}")))?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        let installed = fs::rename(&temp, path);
        installed
            .map_err(|e| io::Error::new(e.kind(), format!("installing private token file: {e}")))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
