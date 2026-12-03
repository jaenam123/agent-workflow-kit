# Security notes and known limits

The kit runs on your own Windows account. It changes configuration that belongs to you: Claude Code, Codex and T3 Code settings, plus a Run value and a Start-menu shortcut if you opt in. This page lists what it protects against and what it does not.

## What the installer guarantees

- It records every change in `%USERPROFILE%\.wf\install-manifest.json` and keeps a backup of every file before changing it.
- Uninstall restores a file byte for byte when you have not edited it since install. If you edited it, uninstall removes only the kit's entries, and it leaves items you changed in place and exits with code 3.
- `wf recover` reconciles an interrupted install from its journal. It checks the hash of every backup before it changes anything.
- Purge (`wf uninstall --purge --yes`) runs only after a clean uninstall. It deletes only folders that carry the installer's ownership marker, and never follows junctions or symbolic links.

## Keep `WF_HOME` private

The hooks, the panel and the optional sign-in autostart run programs from `%WF_HOME%\bin`. Only your own account, SYSTEM and Administrators should be able to write there. The default (`%USERPROFILE%\.wf`) meets that.

A custom location such as `C:\wf` usually inherits "Authenticated Users: Modify" from the drive root, so another user of the PC could replace those programs. The installer warns when that is the case, and refuses `--panel-autostart` and `--panel-shortcut` there unless you pass `--force`.

## Known limits

- **Other local users and the panel.** The panel listens on `127.0.0.1` and checks the `Host` header, so web pages cannot reach it, including through DNS rebinding. Another user who is signed in to the same PC is a different matter:
  - They cannot read your login ticket or token.
  - They can keep the password login locked out, because the lockout counts per address and all local users share loopback. One-click ticket login is not affected.
  - While your panel is not running, they can listen on its port and imitate it. Only use the panel on PCs where you trust the other accounts.
- **Release authenticity.** `install.ps1 -Repo ... -Version ...` checks the zip against `SHA256SUMS` from the same release. That protects against corruption, not against a compromised release. To check where a release was built, run:

  ```powershell
  gh attestation verify <zip> --repo <owner/repo>
  ```

- **Bridge dependencies.** When the installer cannot verify an existing `%WF_HOME%\bridge\node_modules`, it moves that folder aside and runs `npm ci`. Once `npm ci` succeeds, the old folder is deleted. Edits you made inside `node_modules` are not kept.
- **Client versions.** The hook formats need Claude Code 2.1.139 or newer and Codex 0.170 or newer. On older clients the hooks fail to run; they do not become unsafe. `wf doctor` warns about older clients.
- **T3 Code.** See [t3code.md](t3code.md#known-limits).
