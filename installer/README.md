# Windows bootstrap installer

Run `install.ps1` from Windows PowerShell 5.1 or PowerShell 7 as the user who runs T3 Code. The default, `-Tool t3`, installs the T3 Claude configuration and adds Gemini support when T3's Antigravity profile exists. Neither standalone CLI is required on PATH. For standalone clients, select `-Tool claude`, `-Tool codex` or `-Tool both`. Node.js 22 or newer enables bridge dependency installation. If Node.js is older, missing or its version probe fails, the script warns and passes `--no-npm` to `wf`.

## Choose where to get the kit

If PowerShell blocks scripts, run `powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -DryRun`. Replace `-DryRun` with your usual installer arguments. This sets the execution policy for that process only. When PowerShell blocks the npm shims `codex.ps1` or `claude.ps1`, run `codex.cmd` or `claude.cmd`.

From an extracted Windows release or a checkout with a local build, run:

```powershell
.\install.ps1 -DryRun
.\install.ps1
```

The script looks for `wf.exe` in `bin`, `target/release` and `target/debug` beside the script, in that order. Use `-BinDir <directory>` to supply prebuilt executables with the kit checkout. Keep all kit executables together.

To build a checkout, install Git and the Rust toolchain and run:

```powershell
.\install.ps1 -FromSource -Tool claude -SetPluginEnv
```

With a standalone copy of the script, substitute the publishing repository. Use `latest` or pin an existing release tag such as `v1.2.3`.

```powershell
.\install.ps1 -Repo 'OWNER/REPOSITORY' -Version latest
```

When `gh auth status --hostname github.com` succeeds, the bootstrap uses the authenticated GitHub CLI to resolve `latest` and download both assets. For a private repository, sign in to `gh` with repository read access first. Without authenticated `gh`, the script resolves `latest` through the public GitHub API and downloads the assets over HTTPS. Both paths validate the tag, check the SHA-256 entry for the exact Windows x64 ZIP and validate archive paths before extraction. The publishing repository controls both assets.

## Verify release provenance before installation

Public releases also provide artifact attestations. Download the ZIP and `SHA256SUMS` into the same directory. From there, run both commands with the actual tag and the repository you trust to publish the kit. After both checks succeed, extract the verified ZIP and run its `install.ps1`. For private repositories the release workflow skips attestation and still verifies the archive checksum before publishing.

```powershell
gh attestation verify agent-workflow-kit-v1.2.3-windows-x64.zip --repo OWNER/REPOSITORY
gh attestation verify SHA256SUMS --repo OWNER/REPOSITORY
```

## Install, preview and remove

The default bootstrap first runs `wf install --tool t3code`. With `CLAUDE_CONFIG_DIR` unset, this selects the private `%USERPROFILE%\.claude-t3` profile. It adds **Worker panel** to the project scripts in `T3CODE_HOME\userdata\settings.json` (default `%USERPROFILE%\.t3\userdata\settings.json`) when T3 is present. It also creates the current user's **T3 Code (Workflow Kit)** Start-menu entry, which runs `<WF_HOME>\bin\wf.exe t3 launch`.

The bootstrap then runs `wf t3 locate-antigravity`. If the profile exists, it runs `wf install --tool t3-antigravity`. If the profile is missing, open a Gemini thread in T3 Code once, then rerun `.\install.ps1 -Tool t3-antigravity`. Select `-Tool t3code` to install only the T3 Claude integration. The explicit `-Tool all` install covers Claude, Codex and T3 project settings.

After installation, quit T3 Code completely, start **T3 Code (Workflow Kit)** from the Start menu, then open a new thread. The shortcut uses the Claude profile recorded by the install. For a profile other than `%USERPROFILE%\.claude-t3`, its arguments include `--claude-config-dir "<absolute profile path>"`. Pass `-NoT3Shortcut` (CLI `--no-t3-shortcut`) to skip the shortcut or remove an owned copy. To launch manually, run `wf t3 launch` or `.\wf.exe t3 launch` from the installed bin directory. Include the same `--claude-config-dir` argument for a custom profile.

Run `wf doctor` to check the T3 project action and shortcut. If an owned shortcut is missing, rerun `.\install.ps1 -Tool t3` to recreate it or add `-NoT3Shortcut` to release its record. If an unmanaged shortcut already has that name, the installer keeps it and completes with exit code 3. Delete the existing link to let the installer recreate it, or rerun with `-NoT3Shortcut`. If the default shortcut cannot be staged, the installer also completes with exit code 3 and you can launch T3 manually.

Use `.\install.ps1 -Uninstall` to remove all targets supported by this bootstrap, including recorded T3 Antigravity rules and registrations. The underlying `wf uninstall --tool t3code` removes T3-specific entries including the shortcut and retains the Claude host files. Edited shortcuts are kept and reported with exit code 3.

`-Preset` accepts `full`, `standard`, `lite`, `solo-claude` and `solo-gpt`. Omit it to keep the current preset on reinstall. On the first install, `wf` defaults to `standard`. After installation the bootstrap prints the client instructions, runs `wf doctor` from the bin directory and returns its exit code. If Node.js 22 or newer is missing, doctor can report missing bridge dependencies.

`-Preset full` sets a 700,000-token compaction threshold for each selected host whose configuration lacks a user value. The threshold applies only when the model's context window exceeds 700,000 tokens. Otherwise, the host uses its default. The other presets remove any threshold the installer owns. Uninstall also removes the owned threshold and keeps user edits.

For PDF, DOCX and PPTX support, use the Python interpreter named by `wf doctor` to run `python -m pip install "markitdown[pdf,docx,pptx]"`. Doctor checks the converter imports and treats missing extras as a warning.

Restart the selected clients. In Codex, review and trust the hooks in `/hooks`. In Claude, include the installed `claude-worker-panel` directory in `CLAUDE_CODE_PLUGIN_DIRS`. Use `-SetPluginEnv` during installation to have `wf` configure it.

Run `worker-panel-web open` to start the server if needed and open the panel in Edge. `-PanelShortcut` adds this command to the current user's Start menu as **Worker Panel**. `-PanelAutostart` runs the server silently at Windows sign-in. Omit both switches for a manual first install. Reinstall keeps an owned sign-in entry unless you pass `-NoPanelAutostart`. Uninstall restores the prior Run value and removes the shortcut when each still matches its installation record.

To remove only the shortcut, pass `-NoPanelShortcut` or `wf install --tool both --no-panel-shortcut`. Changing the target, arguments, working directory, icon, hotkey or description causes the installer to keep the link and return exit code 3. If the shortcut was deleted, `wf doctor` warns and lists the switches to recreate it or release the record. Disabling autostart in Task Manager remains effective because the installer leaves StartupApproved untouched.

Both Start-menu shortcuts use WScript.Shell and the system ANSI code page. If the install path contains characters outside that code page (for example Korean on an English Windows installation), creating or reading the shortcut can fail. Use a path in the system code page, or pass `-NoT3Shortcut`, omit `-PanelShortcut` and start T3 with `wf t3 launch`.

On Windows, the installer checks the owner and write permissions of `WF_HOME`, or its nearest existing parent if the directory is missing. It trusts your account, SYSTEM, the built-in Administrators group and TrustedInstaller. Another owner can change permissions, and another writer can replace programs launched by hooks or either shortcut. The installer warns with the offending SID or the error that prevented verification. Dry runs continue. An install that enables or retains the panel sign-in entry or either shortcut refuses until you fix the permissions, disable those entries with `-NoPanelAutostart -NoPanelShortcut -NoT3Shortcut`, or run `wf install` directly with `--force`. `--force` also overwrites edited managed files, so prefer fixing the permissions.

Claude and Codex hook argument and runtime errors produce a stderr diagnostic, `{}` on stdout and exit code 0. Other harness command-line usage errors exit 2.

`-DryRun` obtains the selected executable and asks it to plan the install or uninstall. This can build or download the kit when the corresponding source is selected. Doctor is skipped. Use PowerShell's `-WhatIf` to preview the bootstrap without obtaining or running executables.

```powershell
.\install.ps1 -Tool codex -Uninstall -DryRun
.\install.ps1 -Tool codex -Uninstall
```

Uninstall delegates to the kit's manifest-aware `wf uninstall`. If a hooks or configuration file is missing and a pre-install original was recorded, copy the backup to the destination printed by the installer and rerun `wf uninstall`. See the [CLI notes](../docs/README.md) for config directory overrides, backups and handling edited files.

Run `.\installer\test-install.ps1` for an offline test using a temporary profile and a recording CLI stub.
