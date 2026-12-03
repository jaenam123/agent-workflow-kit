use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeSet,
    ffi::{c_void, CStr},
    fs::File,
    io,
    mem::{size_of, size_of_val},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
    slice,
};
use windows_sys::Win32::{
    Foundation::{LocalFree, GENERIC_ALL, GENERIC_WRITE},
    Security::{
        Authorization::{ConvertSidToStringSidA, GetSecurityInfo, SE_FILE_OBJECT},
        GetAce, GetTokenInformation, TokenUser, ACE_HEADER, ACE_INHERITED_OBJECT_TYPE_PRESENT,
        ACE_OBJECT_TYPE_PRESENT, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{
        DELETE, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_DATA,
        READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    },
    System::{
        SystemServices::{
            ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE,
            ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE, ACCESS_ALLOWED_COMPOUND_ACE_TYPE,
            ACCESS_ALLOWED_OBJECT_ACE_TYPE,
        },
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // Both GetSecurityInfo and ConvertSidToStringSidA transfer LocalFree allocations.
        unsafe { LocalFree(self.0) };
    }
}

unsafe fn sid_string(sid: PSID) -> Result<String> {
    let mut ptr = null_mut();
    if ConvertSidToStringSidA(sid, &mut ptr) == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let _string = LocalAllocation(ptr.cast());
    Ok(CStr::from_ptr(ptr.cast()).to_str()?.to_owned())
}

fn current_user() -> Result<String> {
    // TOKEN_USER contains a pointer to a SID in the same output buffer.
    const BYTES: usize = size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize;
    let mut buffer = [0usize; BYTES.div_ceil(size_of::<usize>())];
    let mut handle = null_mut();
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let token = OwnedHandle::from_raw_handle(handle);
        let mut used = 0;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut used,
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        sid_string((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

const WRITE_RIGHTS: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_DELETE_CHILD
    | WRITE_DAC
    | WRITE_OWNER
    | DELETE
    | GENERIC_WRITE
    | GENERIC_ALL;

// Return the offset of the trustee in a write-granting ACE. Object ACEs omit
// absent GUID fields. Include inheritable grants because WF_HOME holds executables.
fn trustee_offset(ace: &[u8]) -> Result<Option<usize>> {
    let dword = |offset| -> Result<u32> {
        Ok(u32::from_le_bytes(
            ace.get(offset..offset + 4)
                .context("short ACE")?
                .try_into()?,
        ))
    };
    let kind = u32::from(*ace.first().context("empty ACE")?);
    if dword(4)? & WRITE_RIGHTS == 0 {
        return Ok(None);
    }
    Ok(match kind {
        ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE => Some(8),
        ACCESS_ALLOWED_COMPOUND_ACE_TYPE => Some(12),
        ACCESS_ALLOWED_OBJECT_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE => {
            let flags = dword(8)? & (ACE_OBJECT_TYPE_PRESENT | ACE_INHERITED_OBJECT_TYPE_PRESENT);
            Some(12 + 16 * flags.count_ones() as usize)
        }
        _ => None,
    })
}

const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

fn classify_writers(owner: &str, user: &str, mut writers: BTreeSet<String>) -> BTreeSet<String> {
    let trusted =
        |sid: &str| sid == user || matches!(sid, "S-1-5-18" | "S-1-5-32-544" | TRUSTED_INSTALLER);
    let trusted_owner = trusted(owner);
    // CREATOR OWNER is an inheritance placeholder. OWNER RIGHTS represents the actual owner.
    writers
        .retain(|sid| !(trusted(sid) || sid == "S-1-3-0" || (trusted_owner && sid == "S-1-3-4")));
    if !trusted_owner {
        writers.insert(format!("owner {owner}"));
    }
    writers
}

fn foreign_writers(directory: &File) -> Result<BTreeSet<String>> {
    let mut owner = null_mut();
    let mut acl = null_mut();
    let mut descriptor = null_mut();
    // The descriptor owns the owner SID, DACL and all ACE pointers until it is freed.
    unsafe {
        let status = GetSecurityInfo(
            directory.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32).into());
        }
        let _descriptor = LocalAllocation(descriptor);
        ensure!(!owner.is_null(), "missing directory owner SID");
        let owner = sid_string(owner)?;
        let user = current_user()?;
        let mut writers = BTreeSet::new();
        if acl.is_null() {
            writers.insert("S-1-1-0 (Everyone, null DACL)".into());
            return Ok(classify_writers(&owner, &user, writers));
        }
        for index in 0..(*acl).AceCount {
            let mut ptr = null_mut();
            if GetAce(acl, index.into(), &mut ptr) == 0 {
                return Err(io::Error::last_os_error().into());
            }
            let ace =
                slice::from_raw_parts(ptr.cast::<u8>(), (*ptr.cast::<ACE_HEADER>()).AceSize.into());
            if let Some(offset) = trustee_offset(ace)? {
                let mut sids = ace.get(offset..).context("missing ACE trustee")?;
                // Compound ACEs store both a server SID and a client SID.
                let count = if u32::from(ace[0]) == ACCESS_ALLOWED_COMPOUND_ACE_TYPE {
                    2
                } else {
                    1
                };
                for _ in 0..count {
                    let len = 8 + 4 * usize::from(*sids.get(1).context("short ACE trustee")?);
                    ensure!(len <= sids.len(), "truncated ACE trustee");
                    writers.insert(sid_string(sids.as_ptr().cast_mut().cast())?);
                    sids = &sids[len..];
                }
            }
        }
        Ok(classify_writers(&owner, &user, writers))
    }
}

fn inspect(root: &Path) -> Result<(&Path, BTreeSet<String>)> {
    for path in root.ancestors() {
        let directory = match File::options()
            .access_mode(READ_CONTROL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("opening {} to check WF_HOME permissions", path.display())
                })
            }
        };
        let writers = foreign_writers(&directory)
            .with_context(|| format!("checking WF_HOME permissions at {}", path.display()))?;
        return Ok((path, writers));
    }
    anyhow::bail!("no existing ancestor for WF_HOME {}", root.display())
}

/// An enabled or retained launcher can execute programs from WF_HOME.
pub(super) fn panel_requested(entries: [(Option<bool>, bool); 3]) -> bool {
    entries
        .into_iter()
        .any(|(enable, owned)| enable.unwrap_or(owned))
}

pub(super) fn check(root: &Path, panel_requested: bool, force: bool, dry: bool) -> Result<()> {
    check_result(root, inspect(root), panel_requested, force, dry)
}

fn check_result(
    root: &Path,
    inspection: Result<(&Path, BTreeSet<String>)>,
    panel_requested: bool,
    force: bool,
    dry: bool,
) -> Result<()> {
    match inspection {
        Ok((_, writers)) if writers.is_empty() => return Ok(()),
        Ok((path, writers)) => eprintln!(
            "warning: WF_HOME {} has write permissions for other accounts at {}: {}",
            root.display(),
            path.display(),
            writers.into_iter().collect::<Vec<_>>().join(", ")
        ),
        Err(error) => eprintln!(
            "warning: WF_HOME {} permissions could not be verified: {error:#}",
            root.display()
        ),
    }
    const ADVICE: &str = "restrict WF_HOME permissions, disable the launchers with --no-panel-autostart, --no-panel-shortcut and --no-t3-shortcut, or run wf install with --force";
    if dry && panel_requested && !force {
        eprintln!(
            "note: an actual install would refuse the panel sign-in entry or shortcut; {ADVICE}"
        );
    }
    ensure!(
        dry || !panel_requested || force,
        "refusing the panel sign-in entry or Start-menu shortcut; {ADVICE}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::{
        Foundation::GENERIC_READ, System::SystemServices::ACCESS_DENIED_ACE_TYPE,
    };

    #[test]
    fn classify_write_grants() {
        let mut ace = [0u8; 12];
        for right in [
            FILE_WRITE_DATA,
            FILE_APPEND_DATA,
            FILE_DELETE_CHILD,
            WRITE_DAC,
            WRITE_OWNER,
            DELETE,
            GENERIC_WRITE,
            GENERIC_ALL,
        ] {
            ace[4..8].copy_from_slice(&right.to_le_bytes());
            assert_eq!(trustee_offset(&ace).unwrap(), Some(8));
        }
        ace[0] = ACCESS_DENIED_ACE_TYPE as u8;
        assert_eq!(trustee_offset(&ace).unwrap(), None);
        for kind in [
            ACCESS_ALLOWED_OBJECT_ACE_TYPE,
            ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE,
        ] {
            ace[0] = kind as u8;
            for (flags, offset) in [(0u32, 12), (1, 28), (2, 28), (3, 44)] {
                ace[8..].copy_from_slice(&flags.to_le_bytes());
                assert_eq!(trustee_offset(&ace).unwrap(), Some(offset));
            }
        }
        ace[0] = ACCESS_ALLOWED_ACE_TYPE as u8;
        ace[4..8].copy_from_slice(&GENERIC_READ.to_le_bytes());
        assert_eq!(trustee_offset(&ace).unwrap(), None);
    }

    #[test]
    fn classify_owner_and_owner_rights() {
        let user = "S-1-5-21-123-456-789-1001";
        let trusted = [user, "S-1-5-18", "S-1-5-32-544", TRUSTED_INSTALLER];
        let grants: BTreeSet<_> = trusted
            .into_iter()
            .chain(["S-1-3-0", "S-1-3-4", "S-1-5-11"])
            .map(String::from)
            .collect();
        for owner in trusted {
            assert_eq!(
                classify_writers(owner, user, grants.clone()),
                BTreeSet::from(["S-1-5-11".into()])
            );
        }
        let foreign = "S-1-5-21-123-456-789-1002";
        assert_eq!(
            classify_writers(foreign, user, BTreeSet::new()),
            BTreeSet::from([format!("owner {foreign}")])
        );
        assert_eq!(
            classify_writers(foreign, user, grants),
            BTreeSet::from([
                format!("owner {foreign}"),
                "S-1-3-4".into(),
                "S-1-5-11".into()
            ])
        );
        for placeholder in ["S-1-3-0", "S-1-3-4"] {
            assert_eq!(
                classify_writers(placeholder, user, BTreeSet::new()),
                BTreeSet::from([format!("owner {placeholder}")])
            );
        }
    }

    #[test]
    fn unreadable_acl_refuses_only_unforced_panel_installs() {
        let root = Path::new(r"C:\wf");
        for panel in [false, true] {
            for force in [false, true] {
                for dry in [false, true] {
                    let failure = Err(anyhow::anyhow!("injected ACL read failure"));
                    let result = check_result(root, failure, panel, force, dry);
                    assert_eq!(result.is_err(), panel && !force && !dry);
                }
            }
        }
    }
    #[test]
    fn owned_panel_entries_count_until_released() {
        use super::panel_requested as requested;
        assert!(!requested([(None, false); 3]));
        for index in 0..3 {
            let mut entries = [(Some(false), true); 3];
            assert!(!requested(entries));
            entries[index] = (None, true);
            assert!(requested(entries));
            entries[index] = (Some(true), false);
            assert!(requested(entries));
        }
    }
}
