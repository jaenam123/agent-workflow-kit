use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub fn write(path: &Path, data: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

pub fn shim(dir: &Path, name: &str, windows: &str, posix: &str) -> PathBuf {
    let file = dir.join(if cfg!(windows) {
        format!("{name}.cmd")
    } else {
        name.into()
    });
    if cfg!(windows) {
        write(
            &file,
            format!("@echo off\r\n{}\r\n", windows.replace('\n', "\r\n")),
        );
    } else {
        write(&file, format!("#!/bin/sh\n{posix}\n"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    file
}

pub fn runtime(repo: &Path) {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for key in [
        "dist/claude/mcp-add.txt",
        "dist/claude/settings.json",
        "dist/codex/hooks.json",
        "dist/codex/config.toml",
    ] {
        write(&repo.join(key), fs::read(project.join(key)).unwrap());
    }
    for (key, body) in [
        ("bridge/src/server.mjs", "// fixture"),
        ("bridge/package.json", "{}"),
        ("bridge/package-lock.json", "{}"),
        ("bridge/README.md", "fixture"),
        (
            "plugins/claude-worker-panel/.claude-plugin/plugin.json",
            "{}",
        ),
    ] {
        write(&repo.join(key), body);
    }
    shim(&repo.join("path"), "node", "echo v22.1.0", "echo v22.1.0");
}

pub fn linked_exe(repo: &Path, source: &Path) -> PathBuf {
    let dest = repo.join("tools").join(format!(
        "wf-install-fixture{}",
        std::env::consts::EXE_SUFFIX
    ));
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::hard_link(source, &dest)
        .or_else(|_| fs::copy(source, &dest).map(|_| ()))
        .unwrap();
    dest
}

pub fn fixture_command(exe: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(exe);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("WF_")
        {
            cmd.env_remove(key);
        }
    }
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home.join("roaming"))
        .env("LOCALAPPDATA", home.join("local"));
    cmd
}
