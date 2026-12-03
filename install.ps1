<#
.PARAMETER Preset
Choose a preset explicitly to change it. When omitted, wf keeps the current
preset and uses standard on the first install.
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [ValidateSet('claude', 'codex', 'both', 't3', 't3code', 't3-antigravity', 'all')][string]$Tool,
    [ValidateSet('full', 'standard', 'lite', 'solo-claude', 'solo-gpt')][string]$Preset,
    [switch]$FromSource,
    [string]$Version,
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9_-][A-Za-z0-9._-]*$')][string]$Repo,
    [switch]$SetPluginEnv,
    [switch]$PanelAutostart,
    [switch]$NoPanelAutostart,
    [switch]$PanelShortcut,
    [switch]$NoPanelShortcut,
    [switch]$NoT3Shortcut,
    [switch]$DryRun,
    [switch]$Uninstall,
    [string]$BinDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Invoke-Native([string]$Program, [string[]]$Arguments) {
    $ErrorActionPreference = 'Continue'
    $global:LASTEXITCODE = -1
    & $Program @Arguments
    if ($LASTEXITCODE -eq -1) { throw "Could not launch $Program or obtain its exit code." }
}

function Invoke-Checked([string]$Program, [string[]]$Arguments) {
    Invoke-Native $Program $Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program exited with code $LASTEXITCODE." }
}

function Get-ReleaseBundle([string]$Directory) {
    $gh = Get-Command gh -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($gh) {
        try {
            Invoke-Native $gh.Source @('auth', 'status', '--hostname', 'github.com') 2>&1 | Out-Null
            if ($LASTEXITCODE -ne 0) { $gh = $null }
        } catch { $gh = $null }
    }
    $tag = $Version
    if ($Version -eq 'latest') {
        if ($gh) {
            $release = Invoke-Checked $gh.Source @('release', 'view', '--repo', $Repo, '--json', 'tagName')
            $tag = ($release -join "`n" | ConvertFrom-Json).tagName
        } else {
            $tag = (Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest").tag_name
        }
    }
    if ($tag -isnot [string] -or $tag -cnotmatch '\A[A-Za-z0-9][A-Za-z0-9._+-]*\z') {
        throw 'Invalid release tag.'
    }
    $archive = "agent-workflow-kit-$tag-windows-x64.zip"
    $base = "https://github.com/$Repo/releases/download/$([Uri]::EscapeDataString($tag))"
    $sums = Join-Path $Directory 'SHA256SUMS'
    $zip = Join-Path $Directory $archive
    function Get-Asset([string]$Name, [string]$OutFile) {
        if ($gh) {
            Invoke-Checked $gh.Source @('release', 'download', $tag, '--repo', $Repo, '--pattern', $Name, '--dir', $Directory) | Out-Null
        } else {
            Invoke-WebRequest -UseBasicParsing -Uri "$base/$Name" -OutFile $OutFile
        }
    }
    Get-Asset 'SHA256SUMS' $sums
    $pattern = '^([A-Fa-f0-9]{64})[ \t]+\*?' + [regex]::Escape($archive) + '$'
    $digests = @(foreach ($line in [IO.File]::ReadAllLines($sums)) {
        if ($line -cmatch $pattern) { $Matches[1] }
    })
    if ($digests.Count -ne 1) { throw "Expected one SHA256SUMS entry for $archive." }
    Get-Asset $archive $zip
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash -ne $digests[0]) {
        throw "SHA-256 mismatch for $archive."
    }
    $bundle = Join-Path $Directory 'bundle'
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $prefix = [IO.Path]::GetFullPath($bundle) + [IO.Path]::DirectorySeparatorChar
    $reader = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        foreach ($entry in $reader.Entries) {
            $name = $entry.FullName.Replace('/', '\')
            if ([IO.Path]::IsPathRooted($name) -or $name.Contains(':') -or
                ($name -split '\\') -contains '..') { throw "Unsafe ZIP entry: $name" }
            $target = [IO.Path]::GetFullPath([IO.Path]::Combine($bundle, $name))
            if (!$target.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
                throw "Unsafe ZIP entry: $name"
            }
        }
    } finally { $reader.Dispose() }
    [IO.Compression.ZipFile]::ExtractToDirectory($zip, $bundle)
    return $bundle
}

function Assert-NoReparsePoints([IO.DirectoryInfo]$Directory) {
    foreach ($item in $Directory.EnumerateFileSystemInfos()) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Refusing bootstrap cleanup through a reparse point: $($item.FullName)"
        }
        if ($item -is [IO.DirectoryInfo]) { Assert-NoReparsePoints $item }
    }
}

if ($env:OS -ne 'Windows_NT' -or $PSVersionTable.PSVersion -lt [Version]'5.1') {
    throw 'Run this installer on Windows with PowerShell 5.1 or newer.'
}
if ([bool]$Repo -ne [bool]$Version) { throw 'Supply -Repo owner/name and -Version tag together.' }
if (@(@($FromSource.IsPresent, [bool]$Repo, [bool]$BinDir) -eq $true).Count -gt 1) {
    throw 'Choose one binary source: -FromSource, -Repo with -Version, or -BinDir.'
}
if ($Uninstall -and ($SetPluginEnv -or $PanelAutostart -or $NoPanelAutostart -or $PanelShortcut -or $NoPanelShortcut -or $NoT3Shortcut)) {
    throw 'Plugin environment and launcher switches are install options.'
}
if ($PanelAutostart -and $NoPanelAutostart) {
    throw 'Choose one of -PanelAutostart and -NoPanelAutostart.'
}
if ($PanelShortcut -and $NoPanelShortcut) {
    throw 'Choose one of -PanelShortcut and -NoPanelShortcut.'
}

$clients = @(foreach ($name in 'claude', 'codex') {
    if (Get-Command $name -CommandType Application,ExternalScript -ErrorAction SilentlyContinue) { $name }
})
if (!$Tool) {
    if ($Uninstall) { $Tool = 'all' }
    else { $Tool = 't3' }
}
$Tool = $Tool.ToLowerInvariant()
$selected = switch ($Tool) {
    'all' { 'claude', 'codex' }
    'both' { 'claude', 'codex' }
    't3code' { if (!$Uninstall) { 'claude' } }
    't3' { }
    't3-antigravity' { }
    default { $Tool }
}
foreach ($name in $selected) {
    if ($clients -notcontains $name) {
        if (!$Uninstall -and $Tool -in 't3code','all') {
            Write-Warning "The standalone $name CLI is missing. Installing configuration for the T3 provider."
            continue
        }
        if (!$Uninstall) { throw "The selected CLI '$name' is missing from PATH." }
        Write-Warning "Removing $name configuration after CLI removal."
    }
}
if ($FromSource -and !(Get-Command git.exe -ErrorAction SilentlyContinue)) {
    throw 'Git is required for -FromSource.'
}
$noNpm = $false
if (!$Uninstall) {
    $node = Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    $noNpm = $true
    if ($node) {
        try {
            $nodeVersion = Invoke-Native $node.Source @('--version')
            $noNpm = !($LASTEXITCODE -eq 0 -and "$nodeVersion" -match '^v(\d+)\.' -and [int]$Matches[1] -ge 22)
        } catch {
            $noNpm = $true
        }
    }
    if ($noNpm) { Write-Warning 'Could not verify Node.js 22 or newer. Passing --no-npm.' }
}
$operation = if ($Uninstall) { 'uninstall' } else { 'install' }
if (!$PSCmdlet.ShouldProcess($Tool, "Run wf $operation (dry run: $DryRun)")) { return }

$root = $PSScriptRoot
$useWfOverride = $PSBoundParameters.ContainsKey('BinDir') -and $BinDir -and !$Repo -and $env:WF_INSTALL_WF_EXE
$tempParent = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
$scratch = $null
try {
    if ($Repo) {
        $scratch = Join-Path $tempParent ("wf-bootstrap-" + [guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $scratch
    }
    if ($FromSource) {
        Push-Location -LiteralPath $root
        try {
            Invoke-Checked cargo.exe @('build', '--release', '--locked', '--workspace')
            # Capture the success stream here. Diagnostics stay on the caller's error stream.
            $metadata = Invoke-Checked cargo.exe @('metadata', '--format-version', '1', '--locked', '--no-deps')
            $BinDir = Join-Path (($metadata -join "`n" | ConvertFrom-Json).target_directory) 'release'
        } finally { Pop-Location }
    } elseif ($Repo) {
        $root = Get-ReleaseBundle $scratch
        $BinDir = Join-Path $root 'bin'
    } elseif (!$BinDir) {
        foreach ($relative in 'bin', 'target/release', 'target/debug') {
            $candidate = Join-Path $root $relative
            if (Test-Path -LiteralPath (Join-Path $candidate 'wf.exe') -PathType Leaf) {
                $BinDir = $candidate
                break
            }
        }
        if (!$BinDir) { throw 'No local wf.exe found. Use -FromSource, -BinDir, or -Repo owner/name -Version tag.' }
    }
    $BinDir = (Get-Item -LiteralPath $BinDir).FullName
    $wf = if ($useWfOverride) { $env:WF_INSTALL_WF_EXE } else { Join-Path $BinDir 'wf.exe' }
    $wf = (Get-Item -LiteralPath $wf).FullName
    $wfTool = if ($Tool -eq 't3') { 't3code' } else { $Tool }
    $wfArgs = @($operation, '--tool', $wfTool)
    $geminiArgs = @($operation, '--tool', 't3-antigravity')
    if (!$Uninstall) {
        $commonArgs = @()
        if ($PSBoundParameters.ContainsKey('Preset')) { $commonArgs += '--preset', $Preset.ToLowerInvariant() }
        $commonArgs += '--source', $root
        if ($noNpm) { $commonArgs += '--no-npm' }
        $wfArgs += $commonArgs
        $geminiArgs += $commonArgs
        if ($SetPluginEnv) { $wfArgs += '--set-plugin-env' }
        if ($PanelAutostart) { $wfArgs += '--panel-autostart' }
        if ($NoPanelAutostart) { $wfArgs += '--no-panel-autostart' }
        if ($PanelShortcut) { $wfArgs += '--panel-shortcut' }
        if ($NoPanelShortcut) { $wfArgs += '--no-panel-shortcut' }
        if ($NoT3Shortcut) { $wfArgs += '--no-t3-shortcut' }
    }
    if ($DryRun) {
        $wfArgs += '--dry-run'
        $geminiArgs += '--dry-run'
    }
    Invoke-Native $wf $wfArgs
    if ($LASTEXITCODE -notin 0,3) { throw "$wf exited with code $LASTEXITCODE." }
    $leftovers = $LASTEXITCODE -eq 3
    if ($Tool -eq 't3') {
        $includeGemini = $Uninstall
        if (!$Uninstall) {
            $location = @(Invoke-Native $wf @('t3', 'locate-antigravity') 2>&1)
            $profileLine = @($location -cmatch '^profile: ')
            $includeGemini = $LASTEXITCODE -eq 0 -and $profileLine.Count -eq 1 -and
                $profileLine[0] -cnotlike '* (missing; open an Antigravity thread in T3 Code once)'
            if (!$includeGemini) {
                if ($LASTEXITCODE -ne 0 -and !($location -like '*open an Antigravity thread in T3 Code once*')) {
                    Write-Warning ($location -join "`n")
                }
                Write-Host 'Skipping Gemini support. Open a Gemini thread in T3 Code once, then rerun with -Tool t3-antigravity.'
            }
        }
        if ($includeGemini) {
            Invoke-Native $wf $geminiArgs
            if ($LASTEXITCODE -notin 0,3) { throw "$wf exited with code $LASTEXITCODE." }
            $leftovers = $leftovers -or $LASTEXITCODE -eq 3
        }
    }
    if ($leftovers) {
        Write-Warning "$operation completed with leftovers. Review the items listed by wf above."
        exit 3
    }
    if ($DryRun) { exit 0 }
    if (!$Uninstall -and $Tool -in 't3','t3code','t3-antigravity') {
        if ($NoT3Shortcut -or $Tool -eq 't3-antigravity') {
            Write-Host 'Quit T3 Code, run wf t3 launch, then open a new thread.'
        } else {
            Write-Host 'Quit T3 Code and start it from the Start-menu entry "T3 Code (Workflow Kit)" (or run wf t3 launch), then open a new thread.'
        }
    } else {
        Write-Host 'Restart the selected clients.'
    }
    if (!$Uninstall -and $selected -contains 'codex') { Write-Host 'Codex: open /hooks and trust the installed hooks.' }
    if (!$Uninstall -and $selected -contains 'claude') {
        Write-Host 'Claude: include the installed claude-worker-panel directory in CLAUDE_CODE_PLUGIN_DIRS. -SetPluginEnv configures it during install.'
    }
    if (!$Uninstall) {
        Push-Location -LiteralPath $BinDir
        try {
            Invoke-Native $wf @('doctor')
            $doctorExit = $LASTEXITCODE
        } finally { Pop-Location }
        if ($doctorExit -ne 0) {
            if ($noNpm) { Write-Warning "wf doctor exited with code $doctorExit. Node.js 22 or newer is required for bridge dependencies." }
            else { Write-Warning "wf doctor exited with code $doctorExit." }
            exit $doctorExit
        }
    }
} finally {
    if ($scratch -and (Test-Path -LiteralPath $scratch)) {
        $cleanup = Get-Item -LiteralPath $scratch
        if ($cleanup.Parent.FullName -ne $tempParent -or $cleanup.Name -notmatch '^wf-bootstrap-[a-f0-9]{32}$' -or
            ($cleanup.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unexpected bootstrap cleanup path.' }
        Assert-NoReparsePoints $cleanup
        Remove-Item -LiteralPath $cleanup.FullName -Recurse -Force
    }
}
