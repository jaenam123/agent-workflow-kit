[CmdletBinding()]
param()
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Assert-WfCalls([string[][]]$Expected) {
    $lines = @([IO.File]::ReadAllLines($env:WF_TEST_LOG))
    if ($lines.Count -ne $Expected.Count) { throw "Expected $($Expected.Count) wf calls, got $($lines.Count)." }
    for ($i = 0; $i -lt $lines.Count; $i++) {
        [string[]]$actual = ConvertFrom-Json -InputObject $lines[$i]
        $wanted = $Expected[$i]
        if ($actual.Count -ne $wanted.Count) { throw "Wrong argument count in $($lines[$i])." }
        for ($j = 0; $j -lt $wanted.Count; $j++) {
            if ($actual[$j] -cne $wanted[$j]) { throw "Expected '$($wanted[$j])' at argument $j in $($lines[$i])." }
        }
    }
    [IO.File]::WriteAllText($env:WF_TEST_LOG, '')
}

$root = Split-Path -Parent $PSScriptRoot
$installer = Join-Path $root 'install.ps1'
$tempParent = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
$testDir = Join-Path $tempParent ('wf-test-' + [guid]::NewGuid().ToString('N'))
$variables = 'WF_HOME','CLAUDE_CONFIG_DIR','CODEX_HOME','USERPROFILE','HOME','APPDATA','LOCALAPPDATA','PSModuleAnalysisCachePath','PATH','WF_INSTALL_WF_EXE','WF_TEST_LOG','WF_TEST_RELEASE_LOG'
$saved = @{}
foreach ($name in $variables) { $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
$null = New-Item -ItemType Directory -Path $testDir
try {
    $profileDir = Join-Path $testDir 'test profile'
    $bin = Join-Path $testDir 'fake bin'
    $null = [IO.Directory]::CreateDirectory($profileDir)
    $null = [IO.Directory]::CreateDirectory($bin)
    $env:USERPROFILE = $profileDir
    $env:HOME = $profileDir
    $env:APPDATA = Join-Path $testDir 'roaming'
    $env:LOCALAPPDATA = Join-Path $testDir 'local-app-data'
    $null = [IO.Directory]::CreateDirectory($env:LOCALAPPDATA)
    $env:PSModuleAnalysisCachePath = Join-Path $env:LOCALAPPDATA 'ModuleAnalysisCache'
    $env:WF_HOME = Join-Path $profileDir '.wf'
    $env:CLAUDE_CONFIG_DIR = Join-Path $profileDir '.claude'
    $env:CODEX_HOME = Join-Path $profileDir '.codex'
    $env:PATH = $bin
    $env:WF_TEST_LOG = Join-Path $testDir 'calls.jsonl'
    $env:WF_INSTALL_WF_EXE = Join-Path $bin 'wf.ps1'
    @'
[IO.File]::AppendAllText($env:WF_TEST_LOG, (ConvertTo-Json -InputObject @($args) -Compress) + [Environment]::NewLine)
if ($args[0] -eq 't3' -and $args[1] -eq 'locate-antigravity') {
    if ([IO.File]::Exists($env:WF_TEST_LOG + '.probe-fail')) {
        Write-Output 'fixture profile probe failed'
        exit 8
    }
    Write-Output 'instance: "gemini"'
    if ([IO.File]::Exists($env:WF_TEST_LOG + '.profile')) {
        Write-Output 'profile: E:\Data\T3 profile'
    } else {
        Write-Output 'profile: E:\Data\T3 profile (missing; open an Antigravity thread in T3 Code once)'
    }
    exit 0
}
if ($args[0] -eq 'doctor') {
    Write-Host "doctor cwd: $((Get-Location).Path)"
    if ([IO.File]::Exists($env:WF_TEST_LOG + '.probe-fail')) { exit 0 }
    exit 17
}
if ($args[0] -eq 'uninstall' -and $args -contains 'codex' -and $args -notcontains '--dry-run') {
    Write-Warning 'uninstall left .codex/hooks.json'
    exit 3
}
if ($args -contains '--no-panel-shortcut' -and $args -notcontains '--dry-run') { exit 3 }
if ($args[0] -eq 'install' -and $args -contains 'all' -and $args -notcontains '--dry-run') {
    Write-Warning 'skipping T3 settings'
    exit 3
}
exit 0
'@ | Set-Content -Encoding ASCII -LiteralPath $env:WF_INSTALL_WF_EXE
    foreach ($name in 'claude','codex') {
        Set-Content -Encoding ASCII -LiteralPath (Join-Path $bin "$name.cmd") -Value '@exit /b 0'
    }
    $node = Join-Path $bin 'node.cmd'
    Set-Content -Encoding ASCII -LiteralPath $node -Value '@echo v22.0.0'
    foreach ($name in 'claude','codex','both','t3code','t3-antigravity','all') {
        & $installer -Tool $name -DryRun -BinDir $bin
        Assert-WfCalls (,@('install','--tool',$name,'--source',$root,'--dry-run'))
        Write-Host "PASS $name dry-run"
    }
    & $installer -Tool all -BinDir $bin
    if ($LASTEXITCODE -ne 3) { throw 'Expected exit 3 for skipped T3 settings.' }
    Assert-WfCalls (,@('install','--tool','all','--source',$root))
    Set-Content -Encoding ASCII -LiteralPath $node -Value '@echo v20.0.0'
    & $installer -Tool both -DryRun -BinDir $bin -Preset lite -SetPluginEnv -PanelAutostart -PanelShortcut
    Assert-WfCalls (,@('install','--tool','both','--preset','lite','--source',$root,'--no-npm','--set-plugin-env','--panel-autostart','--panel-shortcut','--dry-run'))
    & $installer -Tool both -DryRun -BinDir $bin -NoPanelAutostart -NoPanelShortcut
    Assert-WfCalls (,@('install','--tool','both','--source',$root,'--no-npm','--no-panel-autostart','--no-panel-shortcut','--dry-run'))
    & $installer -Tool both -BinDir $bin -NoPanelShortcut
    if ($LASTEXITCODE -ne 3) { throw 'Expected exit 3 for an edited shortcut.' }
    Assert-WfCalls (,@('install','--tool','both','--source',$root,'--no-npm','--no-panel-shortcut'))
    Write-Host 'PASS explicit clients, old Node, preset and plugin environment'

    Set-Content -Encoding ASCII -LiteralPath $node -Value '@exit /b 9'
    $badNode = Join-Path $bin 'node.exe'
    foreach ($badImage in $false, $true) {
        if ($badImage) {
            Remove-Item -LiteralPath $node
            [IO.File]::WriteAllText($badNode, 'invalid executable image')
        }
        $messages = @(& $installer -Tool both -DryRun -BinDir $bin 2>&1 3>&1 | ForEach-Object { "$_" })
        if ($LASTEXITCODE -ne 0 -or !($messages -like '*Passing --no-npm*')) {
            throw "Broken Node did not warn and continue: $messages"
        }
        Assert-WfCalls (,@('install','--tool','both','--source',$root,'--no-npm','--dry-run'))
    }
    Write-Host 'PASS nonzero and unlaunchable Node probes'
    Remove-Item -LiteralPath $badNode
    Remove-Item -LiteralPath (Join-Path $bin 'claude.cmd')
    & $installer -Tool codex -DryRun -BinDir $bin
    Assert-WfCalls (,@('install','--tool','codex','--source',$root,'--no-npm','--dry-run'))
    & $installer -Tool both -Uninstall -DryRun -BinDir $bin
    Assert-WfCalls (,@('uninstall','--tool','both','--dry-run'))
    & $installer -Uninstall -DryRun -BinDir $bin
    Assert-WfCalls (,@('uninstall','--tool','all','--dry-run'))
    Write-Host 'PASS explicit Codex, missing Node and default uninstall dry-run'
    $messages = @(& $installer -Uninstall -Tool codex -BinDir $bin 3>&1 6>&1 | ForEach-Object { "$_" })
    if ($LASTEXITCODE -ne 3 -or !($messages -like '*uninstall completed with leftovers*') -or
        !($messages -like '*uninstall left .codex/hooks.json*') -or ($messages -like '*Restart the selected clients*')) {
        throw "Uninstall did not report its leftovers and exit 3: $messages"
    }
    Assert-WfCalls (,@('uninstall','--tool','codex'))
    Write-Host 'PASS uninstall leftovers and exit code 3'

    Remove-Item -LiteralPath (Join-Path $bin 'codex.cmd')
    & $installer -Tool t3 -Uninstall -BinDir $bin
    if ($LASTEXITCODE -ne 0) { throw 'Expected T3 uninstall to succeed without a Gemini profile.' }
    Assert-WfCalls @(@('uninstall','--tool','t3code'), @('uninstall','--tool','t3-antigravity'))
    $probe = @('t3','locate-antigravity')
    $messages = @(& $installer -DryRun -BinDir $bin -NoT3Shortcut 6>&1 | ForEach-Object { "$_" })
    if (!($messages -like '*Skipping Gemini*open a Gemini thread*-Tool t3-antigravity*')) {
        throw "Missing Gemini instructions: $messages"
    }
    Assert-WfCalls @(@('install','--tool','t3code','--source',$root,'--no-npm','--no-t3-shortcut','--dry-run'), $probe)
    [IO.File]::WriteAllText($env:WF_TEST_LOG + '.probe-fail', '')
    $messages = @(& $installer -Tool t3 -BinDir $bin 3>&1 6>&1 | ForEach-Object { "$_" })
    if ($LASTEXITCODE -ne 0 -or !($messages -like '*Skipping Gemini*open a Gemini thread*-Tool t3-antigravity*')) {
        throw "A failed profile probe did not skip Gemini and finish installation: $messages"
    }
    Assert-WfCalls @(@('install','--tool','t3code','--source',$root,'--no-npm'), $probe, @('doctor'))
    [IO.File]::Delete($env:WF_TEST_LOG + '.probe-fail')
    [IO.File]::WriteAllText($env:WF_TEST_LOG + '.profile', '')
    $messages = @(& $installer -BinDir $bin 3>&1 6>&1 | ForEach-Object { "$_" })
    if ($LASTEXITCODE -ne 17 -or !($messages -like '*Quit T3 Code*T3 Code (Workflow Kit)*wf t3 launch*new thread*')) {
        throw "Missing T3 restart instructions or doctor status: $messages"
    }
    Assert-WfCalls @(@('install','--tool','t3code','--source',$root,'--no-npm'), $probe,
        @('install','--tool','t3-antigravity','--source',$root,'--no-npm'), @('doctor'))
    & $installer -Tool t3 -DryRun -NoT3Shortcut -SetPluginEnv -BinDir $bin
    Assert-WfCalls @(@('install','--tool','t3code','--source',$root,'--no-npm','--set-plugin-env','--no-t3-shortcut','--dry-run'), $probe,
        @('install','--tool','t3-antigravity','--source',$root,'--no-npm','--dry-run'))
    Write-Host 'PASS T3 defaults without standalone clients, optional Gemini, shortcut opt-out and restart instructions'
    foreach ($name in 'claude','codex') {
        Set-Content -Encoding ASCII -LiteralPath (Join-Path $bin "$name.cmd") -Value '@exit /b 0'
    }
    $originalLocation = (Get-Location).Path
    $messages = @(& $installer -Tool both -BinDir $bin 3>&1 6>&1 | ForEach-Object { "$_" })
    if ($LASTEXITCODE -ne 17) { throw "Expected doctor exit code 17, got $LASTEXITCODE." }
    if ((Get-Location).Path -ne $originalLocation) { throw 'Installer did not restore the caller location.' }
    $doctor = [Array]::IndexOf($messages, "doctor cwd: $bin")
    foreach ($pattern in 'Restart the selected clients.', 'Codex: open /hooks*', 'Claude: *CLAUDE_CODE_PLUGIN_DIRS*') {
        if ($doctor -lt 1 -or !($messages[0..($doctor - 1)] -like $pattern)) {
            throw "Missing instruction before doctor in bin directory: $pattern"
        }
    }
    if (!($messages -like '*doctor exited with code 17*Node.js 22*')) { throw 'Missing Node-specific doctor warning.' }
    Assert-WfCalls @(@('install','--tool','both','--source',$root,'--no-npm'), @('doctor'))
    & $installer -WhatIf -BinDir $bin
    Assert-WfCalls @()
    Write-Host 'PASS client instructions before failing doctor, doctor cwd, exit code and WhatIf'

    # Local-only GitHub release fixture. Record the extraction path from argv
    # and check that it belonged to the bootstrap scratch directory.
    $fixture = Join-Path $testDir 'fixture'
    $null = [IO.Directory]::CreateDirectory((Join-Path $fixture 'bin'))
    $env:WF_TEST_RELEASE_LOG = Join-Path $testDir 'release-args.txt'
    Add-Type -OutputAssembly (Join-Path $fixture 'bin/wf.exe') -OutputType ConsoleApplication -TypeDefinition @'
using System;
using System.IO;
public class ReleaseFixture {
    public static int Main(string[] args) {
        var log = Environment.GetEnvironmentVariable("WF_TEST_RELEASE_LOG");
        if (Path.GetFileNameWithoutExtension(Environment.GetCommandLineArgs()[0]) == "gh") {
            var argv = String.Join(" ", args);
            File.AppendAllText(log + ".gh", argv + Environment.NewLine);
            if (argv == "auth status --hostname github.com") return File.Exists(log + ".signed-out") ? 1 : 0;
            if (argv == "release view --repo example/kit --json tagName") {
                Console.WriteLine("{\"tagName\":\"v1.2.3\"}");
                return 0;
            }
            if (args.Length != 9 || args[7] != "--dir" ||
                !argv.StartsWith("release download v1.2.3 --repo example/kit --pattern ")) return 12;
            File.Copy(Path.Combine(Path.GetDirectoryName(log), args[6]), Path.Combine(args[8], args[6]));
            return 0;
        }
        Console.Error.WriteLine("fixture npm warning");
        if (args[0] == "metadata") {
            var dir = Path.GetDirectoryName(log).Replace("\\", "\\\\");
            Console.WriteLine("{\"target_directory\":\"" + dir + "\"}");
        } else if (args[0] != "build") {
            File.WriteAllLines(log, Environment.GetCommandLineArgs());
        }
        return File.Exists(log + ".fail") ? 19 : 0;
    }
}
'@
    $archiveName = 'agent-workflow-kit-v1.2.3-windows-x64.zip'
    $fixtureZipPath = Join-Path $testDir $archiveName
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory($fixture, $fixtureZipPath)
    $expectedHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $fixtureZipPath).Hash
    $linkCase = @{ Enabled = $false; Scratch = $null }
    function Invoke-WebRequest([switch]$UseBasicParsing, [string]$Uri, [string]$OutFile) {
        $baseUrl = 'https://github.com/example/kit/releases/download/v1.2.3'
        if ($Uri -ceq "$baseUrl/SHA256SUMS") {
            [IO.File]::WriteAllText($OutFile, "$expectedHash  $archiveName`n")
        } elseif ($Uri -ceq "$baseUrl/$archiveName") {
            [IO.File]::Copy($fixtureZipPath, $OutFile)
            if ($linkCase.Enabled) {
                $linkCase.Scratch = Split-Path -Parent $OutFile
                $nested = [IO.Directory]::CreateDirectory((Join-Path $linkCase.Scratch 'nested'))
                $null = New-Item -ItemType Junction -Path (Join-Path $nested.FullName 'linked') -Target $fixture
            }
        } else { throw "Unexpected fixture request: $Uri" }
    }
    & $installer -Repo example/kit -Version v1.2.3 -Tool both -DryRun
    Assert-WfCalls @()
    $releaseArgs = [IO.File]::ReadAllLines($env:WF_TEST_RELEASE_LOG)
    $releaseRoot = [IO.DirectoryInfo]::new($releaseArgs[5])
    if ($releaseRoot.Name -ne 'bundle' -or $releaseRoot.Parent.Name -notmatch '^wf-bootstrap-[a-f0-9]{32}$' -or
        $releaseRoot.Parent.Parent.FullName -ne $tempParent -or $releaseRoot.Exists) { throw 'Unexpected release source or cleanup.' }
    $expectedReleaseArgs = @((Join-Path $releaseRoot.FullName 'bin/wf.exe'), 'install','--tool','both','--source',
        $releaseRoot.FullName,'--no-npm','--dry-run')
    if (Compare-Object $expectedReleaseArgs $releaseArgs -SyncWindow 0) { throw "Wrong bundled executable or arguments: $releaseArgs" }
    [IO.File]::Delete($env:WF_TEST_RELEASE_LOG)

    $api = @{ Tag = 'v1.2.3'; Calls = 0 }
    function Invoke-RestMethod([string]$Uri) {
        if ($Uri -cne 'https://api.github.com/repos/example/kit/releases/latest') { throw "Unexpected API request: $Uri" }
        $api.Calls++
        return @{ tag_name = $api.Tag }
    }
    $gh = Join-Path $bin 'gh.exe'
    Copy-Item -LiteralPath (Join-Path $fixture 'bin/wf.exe') -Destination $gh
    [IO.File]::WriteAllText((Join-Path $testDir 'SHA256SUMS'), "$expectedHash  $archiveName`n")
    $ghLog = $env:WF_TEST_RELEASE_LOG + '.gh'
    & $installer -Repo example/kit -Version latest -Tool both -DryRun
    $calls = [IO.File]::ReadAllLines($ghLog)
    if ($api.Calls -ne 0 -or $calls.Count -ne 4 -or $calls[0] -cne 'auth status --hostname github.com' -or
        $calls[1] -cne 'release view --repo example/kit --json tagName' -or
        $calls[2] -cnotlike 'release download v1.2.3 --repo example/kit --pattern SHA256SUMS --dir *' -or
        $calls[3] -cnotlike "release download v1.2.3 --repo example/kit --pattern $archiveName --dir *") {
        throw "Unexpected authenticated gh calls: $calls"
    }
    [IO.File]::WriteAllText((Join-Path $testDir 'SHA256SUMS'), (('0' * 64) + "  $archiveName`n"))
    try {
        & $installer -Repo example/kit -Version v1.2.3 -Tool both -DryRun
        throw 'Expected the authenticated release checksum check to fail.'
    } catch { if ($_.Exception.Message -notlike 'SHA-256 mismatch for *') { throw } }
    [IO.File]::WriteAllText($env:WF_TEST_RELEASE_LOG + '.signed-out', '')
    [IO.File]::Delete($ghLog)
    & $installer -Repo example/kit -Version latest -Tool both -DryRun
    if ($api.Calls -ne 1 -or ([IO.File]::ReadAllLines($ghLog) -join '|') -cne 'auth status --hostname github.com') {
        throw 'Expected signed-out gh to fall back to the public API and public downloads.'
    }
    $api.Tag = '../invalid'
    try {
        & $installer -Repo example/kit -Version latest -Tool both -DryRun
        throw 'Expected an invalid latest tag to be rejected.'
    } catch { if ($_.Exception.Message -cne 'Invalid release tag.') { throw } }
    try {
        & $installer -Repo example/kit -Version "v1.2.3`n" -Tool both -DryRun
        throw 'Expected a trailing newline in an explicit tag to be rejected.'
    } catch { if ($_.Exception.Message -cne 'Invalid release tag.') { throw } }
    Remove-Item -LiteralPath $gh
    Write-Host 'PASS authenticated gh downloads, checksum rejection, public latest resolution and tag validation'

    # Local discovery must also ignore the override unless -BinDir was supplied.
    $localInstaller = Join-Path $fixture 'install.ps1'
    Copy-Item -LiteralPath $installer -Destination $localInstaller
    $messages = @(& $localInstaller -DryRun 2>&1 | ForEach-Object { "$_" })
    if ($LASTEXITCODE -ne 0 -or !($messages -like '*fixture npm warning*')) {
        throw "Expected a successful redirected native warning: $messages"
    }
    $redirectLog = Join-Path $testDir 'redirect.log'
    & $localInstaller -DryRun *> $redirectLog
    if ($LASTEXITCODE -ne 0 -or !(Select-String -LiteralPath $redirectLog -SimpleMatch 'fixture npm warning')) {
        throw 'Expected a successful native warning in the redirected log.'
    }
    Write-Host 'PASS native stderr with 2>&1 and *> log'
    Assert-WfCalls @()
    $localArgs = [IO.File]::ReadAllLines($env:WF_TEST_RELEASE_LOG)
    if ($localArgs[0] -ne (Join-Path $fixture 'bin/wf.exe')) { throw 'Local discovery used the wrong executable.' }
    [IO.File]::Delete($env:WF_TEST_RELEASE_LOG)

    $failSwitch = $env:WF_TEST_RELEASE_LOG + '.fail'
    [IO.File]::WriteAllText($failSwitch, '')
    try {
        & $localInstaller -DryRun 2>&1 | Out-Null
        throw 'A failing native wf was reported as successful.'
    } catch {
        if ($_.Exception.Message -notlike '*exited with code 19*') { throw }
    } finally { [IO.File]::Delete($failSwitch) }
    # A successful node probe immediately precedes the bad-image launch.
    Set-Content -Encoding ASCII -LiteralPath $node -Value '@echo v22.0.0'
    $badExe = Join-Path $bin 'invalid-wf.exe'
    [IO.File]::WriteAllText($badExe, 'invalid executable image')
    $env:WF_INSTALL_WF_EXE = $badExe
    try {
        & $installer -BinDir $bin -DryRun 2>&1 | Out-Null
        throw 'An unlaunchable wf was reported as successful.'
    } catch {
        if ($_.Exception.Message -notmatch 'Could not launch|invalid-wf\.exe') { throw }
    } finally { $env:WF_INSTALL_WF_EXE = Join-Path $bin 'wf.ps1' }
    $releaseBin = [IO.Directory]::CreateDirectory((Join-Path $testDir 'release'))
    foreach ($dest in (Join-Path $bin 'cargo.exe'), (Join-Path $bin 'git.exe'), (Join-Path $releaseBin.FullName 'wf.exe')) {
        [IO.File]::Copy((Join-Path $fixture 'bin/wf.exe'), $dest)
    }
    $messages = @(& $installer -FromSource -DryRun 2>&1 | ForEach-Object { "$_" })
    if ($LASTEXITCODE -ne 0 -or !($messages -like '*fixture npm warning*')) {
        throw "Failed to parse cargo metadata with separate stderr: $messages"
    }
    Remove-Item -LiteralPath $node
    [IO.File]::Delete($env:WF_TEST_RELEASE_LOG)
    Write-Host 'PASS redirected nonzero exit, bad executable and cargo metadata diagnostics'

    $linkCase.Enabled = $true
    try {
        & $installer -Repo example/kit -Version v1.2.3 -DryRun
        throw 'Expected cleanup to refuse a nested junction.'
    } catch {
        if ($_.Exception.Message -notlike 'Refusing bootstrap cleanup through a reparse point:*') { throw }
        if (![IO.File]::Exists($localInstaller)) { throw 'Junction target was modified.' }
    } finally {
        $linkCase.Enabled = $false
        if ($linkCase.Scratch) {
            $caseDir = Get-Item -LiteralPath $linkCase.Scratch
            if ($caseDir.Parent.FullName -ne $tempParent -or $caseDir.Name -notmatch '^wf-bootstrap-[a-f0-9]{32}$' -or
                ($caseDir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unexpected fixture cleanup path.' }
            # The only link created by this fixture is removed without traversing it.
            $link = Join-Path $caseDir.FullName 'nested/linked'
            if (Test-Path -LiteralPath $link) { [IO.Directory]::Delete($link) }
            Remove-Item -LiteralPath $caseDir.FullName -Force -Recurse
        }
    }
    [IO.File]::Delete($env:WF_TEST_RELEASE_LOG)
    Write-Host 'PASS override requires explicit BinDir and cleanup refuses nested junctions'
    $expectedHash = '0' * 64
    try {
        & $installer -Repo example/kit -Version v1.2.3 -DryRun
        throw 'Expected the corrupt release fixture to fail.'
    } catch {
        if ($_.Exception.Message -notlike 'SHA-256 mismatch for *') { throw }
    }
    Assert-WfCalls @()
    Write-Host 'PASS verified release selection and checksum rejection (offline fixtures)'
    # Even a parent segment that resolves inside the fixture must be rejected.
    Add-Type -AssemblyName System.IO.Compression
    $writer = [IO.Compression.ZipFile]::Open($fixtureZipPath, [IO.Compression.ZipArchiveMode]::Update)
    try { $null = $writer.CreateEntry('docs/../README.txt') } finally { $writer.Dispose() }
    $expectedHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $fixtureZipPath).Hash
    try {
        & $installer -Repo example/kit -Version v1.2.3 -DryRun
        throw 'Expected a ZIP entry containing a parent segment to fail.'
    } catch {
        if ($_.Exception.Message -notlike 'Unsafe ZIP entry:*') { throw }
    }
    Assert-WfCalls @()
    if ([IO.File]::Exists($env:WF_TEST_RELEASE_LOG)) { throw 'An invalid release reached the bundled executable.' }
    Write-Host 'PASS unsafe archive entry rejected before execution'
    if (@(Get-ChildItem -LiteralPath $profileDir -Force).Count) { throw 'Unexpected profile writes.' }
} finally {
    foreach ($name in $variables) { [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process') }
    $cleanup = Get-Item -LiteralPath $testDir
    if ($cleanup.Parent.FullName -ne $tempParent -or $cleanup.Name -notmatch '^wf-test-[a-f0-9]{32}$' -or
        ($cleanup.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unexpected self-test cleanup path.' }
    Remove-Item -LiteralPath $cleanup.FullName -Recurse -Force
}
