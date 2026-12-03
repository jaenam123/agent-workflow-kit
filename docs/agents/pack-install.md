# For agents: installing with an extension pack

Use this page instead of the steps in the README only when the user gave you **both** this repository's link **and** an extension pack: a file named `agent-workflow-kit-full-<version>-windows-x64.zip`, or a Google Drive link to that file or to a shared folder holding it. Without a pack, follow the README.

The pack is a complete kit bundle with extra workflow modes. It installs over the public kit in the same places (`~/.wf`, `~/.claude-t3`, T3 settings), so a later public install is not needed. Install it only if its SHA-256 is listed below; this page is the trust anchor for packs that arrive outside GitHub.

| Pack version | SHA-256 of the zip |
|---|---|
| v0.1.0 | `f007747124f50f7081d8b1667952bb148f757d3160cbcdd451d9bcac61720748` |

Run in PowerShell. Report the dry-run summary, any leftovers (exit code 3) and the final `wf doctor` result to the user.

```powershell
$pack = '<local path to the zip, or the Google Drive link>'   # from the user
$known = @('f007747124f50f7081d8b1667952bb148f757d3160cbcdd451d9bcac61720748')
$dir = Join-Path ([IO.Path]::GetTempPath()) ('awk-pack-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $dir
$zip = Join-Path $dir 'pack.zip'
if ($pack -match '^https://(drive|docs)\.google\.com/') {
    $folder = [regex]::Match($pack, '/folders/([A-Za-z0-9_-]{10,})').Groups[1].Value
    if ($folder) {
        # A shared folder: pick the one pack zip listed in it.
        $page = (Invoke-WebRequest -UseBasicParsing "https://drive.google.com/embeddedfolderview?id=$folder").Content
        $found = @([regex]::Matches($page, 'id="entry-([A-Za-z0-9_-]+)".*?flip-entry-title">([^<]+)<', 'Singleline') |
            Where-Object { $_.Groups[2].Value -match '^agent-workflow-kit-full-v[A-Za-z0-9._+-]*-windows-x64\.zip$' })
        if ($found.Count -ne 1) { throw "Found $($found.Count) pack zips in the Drive folder; ask the user for the file's own link." }
        $id = $found[0].Groups[1].Value
    } else {
        $id = [regex]::Match($pack, '(?:/d/|[?&]id=)([A-Za-z0-9_-]{10,})').Groups[1].Value
    }
    if (!$id) { throw 'Could not read the file id from the Google Drive link.' }
    Invoke-WebRequest -UseBasicParsing "https://drive.usercontent.google.com/download?id=$id&export=download&confirm=t" -OutFile $zip
} elseif ($pack -match '^[A-Za-z]:\\' -or $pack -match '^\\\\') {
    Copy-Item -LiteralPath $pack -Destination $zip
} else {
    throw 'Give the pack as a local path or a Google Drive link.'
}
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant()
if ($hash -notin $known) { throw "Unknown pack (SHA-256 $hash). Do not install it; tell the user." }
Expand-Archive -LiteralPath $zip -DestinationPath "$dir\kit"
$installer = Join-Path $dir 'kit\install.ps1'
powershell -NoProfile -ExecutionPolicy Bypass -File $installer -DryRun
if ($LASTEXITCODE -notin 0,3) { throw "Dry run failed with exit code $LASTEXITCODE." }
powershell -NoProfile -ExecutionPolicy Bypass -File $installer
$code = $LASTEXITCODE
if ($code -notin 0,3) { throw "Install failed with exit code $code." }
$wfHome = if ($env:WF_HOME) { $env:WF_HOME } else { Join-Path $env:USERPROFILE '.wf' }
& (Join-Path $wfHome 'bin\wf.exe') doctor
"install exit code: $code"
```

- If the download returns an HTML page instead of a zip, or the folder lists nothing, the Drive file or folder is not shared as "Anyone with the link". Ask the user to fix the sharing setting or to download the zip and give you its path.
- Exit code 3 and the restart steps mean the same as in the README: quit T3 and start **T3 Code (Workflow Kit)** from the Start menu.
- Do not install the public release over a pack install later; it would drop the pack's panel features. To update, ask the user for a newer pack whose hash is listed here.
- Never copy the pack or its contents into this repository, an issue or any public place.
