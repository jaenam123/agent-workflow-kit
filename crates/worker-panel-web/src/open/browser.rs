use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
enum Hive {
    User,
    Machine,
}

trait Lookup {
    fn app_path(&self, hive: Hive, exe: &str) -> Option<PathBuf>;
    fn env_dir(&self, name: &str) -> Option<PathBuf>;
    fn is_file(&self, path: &Path) -> bool;
}

// None selects the OS URL handler. Only launch absolute executable paths.
fn resolve(lookup: &impl Lookup) -> Option<PathBuf> {
    for (exe, vendor, product) in [
        ("msedge.exe", "Microsoft", "Edge"),
        ("chrome.exe", "Google", "Chrome"),
    ] {
        let registry = [Hive::User, Hive::Machine]
            .into_iter()
            .filter_map(|hive| lookup.app_path(hive, exe));
        let installed = ["ProgramFiles(x86)", "ProgramFiles"]
            .into_iter()
            .filter_map(|name| {
                Some(
                    lookup
                        .env_dir(name)?
                        .join(vendor)
                        .join(product)
                        .join("Application")
                        .join(exe),
                )
            });
        if let Some(path) = registry.chain(installed).find(|p| {
            p.is_absolute()
                && p.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                && lookup.is_file(p)
        }) {
            return Some(path);
        }
    }
    None
}

#[cfg(windows)]
struct Windows;

#[cfg(windows)]
impl Lookup for Windows {
    fn app_path(&self, hive: Hive, exe: &str) -> Option<PathBuf> {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_ANY, RegGetValueW,
        };
        let root = match hive {
            Hive::User => HKEY_CURRENT_USER,
            Hive::Machine => HKEY_LOCAL_MACHINE,
        };
        let subkey: Vec<_> =
            format!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe}\0")
                .encode_utf16()
                .collect();
        let mut buf = vec![0u16; 32768];
        let mut bytes = (buf.len() * 2) as u32;
        let mut kind = 0;
        // SAFETY: read only the default string into a live, aligned UTF-16 buffer.
        let result = unsafe {
            RegGetValueW(
                root,
                subkey.as_ptr(),
                std::ptr::null(),
                RRF_RT_ANY,
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if result != 0 || kind != REG_SZ {
            return None;
        }
        let value = buf.get(..bytes as usize / 2)?.strip_suffix(&[0])?;
        if value.contains(&0) {
            return None;
        }
        let quote = [b'"' as u16];
        let value = value
            .strip_prefix(&quote)
            .and_then(|s| s.strip_suffix(&quote))
            .unwrap_or(value);
        Some(OsString::from_wide(value).into())
    }

    fn env_dir(&self, name: &str) -> Option<PathBuf> {
        std::env::var_os(name).map(PathBuf::from)
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
}

#[cfg(windows)]
pub(super) fn launch(url: &str) -> std::io::Result<()> {
    use std::{
        io,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };

    if let Some(exe) = resolve(&Windows) {
        return super::spawn_windows(&exe, &format!("--app={url}"), 0);
    }
    let url: Vec<_> = url.encode_utf16().chain(Some(0)).collect();
    // SAFETY: initialize COM on this calling thread for shell extensions.
    let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    if hr < 0 {
        return Err(io::Error::other(format!(
            "initializing browser COM apartment failed ({hr:#x})"
        )));
    }
    // SAFETY: both strings are NUL-terminated. Balance every successful COM
    // initialization (including S_FALSE) on the same thread after ShellExecuteW.
    let code = unsafe {
        let result = ShellExecuteW(
            null_mut(),
            windows_sys::core::w!("open"),
            url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
        CoUninitialize();
        result
    } as isize;
    if code <= 32 {
        return Err(io::Error::other(format!(
            "opening default browser failed ({code})"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        root: PathBuf,
        files: Vec<PathBuf>,
    }
    impl Lookup for Fake {
        fn app_path(&self, hive: Hive, exe: &str) -> Option<PathBuf> {
            let key = match hive {
                Hive::User => "HKCU",
                Hive::Machine => "HKLM",
            };
            Some(self.root.join(key).join(exe))
        }
        fn env_dir(&self, name: &str) -> Option<PathBuf> {
            Some(self.root.join(name))
        }
        fn is_file(&self, path: &Path) -> bool {
            self.files.iter().any(|file| file == path)
        }
    }

    #[test]
    fn prefers_every_edge_location_before_chrome_then_defaults() {
        let root = std::env::temp_dir();
        let files = [
            "HKCU/msedge.exe",
            "HKLM/msedge.exe",
            "ProgramFiles(x86)/Microsoft/Edge/Application/msedge.exe",
            "ProgramFiles/Microsoft/Edge/Application/msedge.exe",
            "HKCU/chrome.exe",
            "HKLM/chrome.exe",
            "ProgramFiles(x86)/Google/Chrome/Application/chrome.exe",
            "ProgramFiles/Google/Chrome/Application/chrome.exe",
        ]
        .map(|path| root.join(path))
        .to_vec();
        let mut fake = Fake { root, files };
        while !fake.files.is_empty() {
            assert_eq!(resolve(&fake).as_ref(), fake.files.first());
            fake.files.remove(0);
        }
        assert_eq!(resolve(&fake), None);
    }
}
