# Regression tests for runner/install.ps1.
#
# The installer is documented as `irm .../install.ps1 | iex`, which runs it
# inside the user's own PowerShell session. It must never end that session
# (a bare `exit` closes the user's window and hides the error they needed to
# read), must surface installer errors, must report failure through
# $LASTEXITCODE, and must not leak preferences into the session. Run as a
# file (`powershell -File install.ps1`), it must still exit with a code.
#
# It must also install only bytes it verified: the copy from the source tree
# (no release tag) refuses to run; an archive or a cargo-dist installer that
# does not match the digests stamped into the wrapper, or a release without
# its signature, installs nothing; and when the new pidash rejects the
# release (`pidash engine install --from` fails: bad signature or Open Dash
# Agent payload), nothing is replaced.
#
# Each case runs in a fresh child shell against a fake release on disk (via
# the OPENDASH_RELEASE_DOWNLOAD_URL seam) holding a fake cargo-dist installer
# and an archive with a fake pidash.exe, and a wrapper stamped for that
# release by runner/scripts/pin_install_wrappers.py (needs Python), with
# PowerShell's home variables pointed at a temp directory. Nothing is
# downloaded or installed for real.
#
# Usage (Windows only):
#   powershell -NoProfile -File runner/tests/install_ps1_test.ps1
#   pwsh       -NoProfile -File runner/tests/install_ps1_test.ps1
# Optional: -Shells to choose which shells run the cases (default: both
# Windows PowerShell and pwsh when available); -InstallScript to test a
# different copy of install.ps1; -GeneratedInstaller to also run the wrapper
# with the installer cargo-dist really generates for this repo (`cargo dist
# build --artifacts=lies` writes target/distrib/pidash-installer.ps1) in
# place of the fake one: it must fetch the verified local copy through the
# file:// -ArtifactDownloadUrl, install pidash.exe where the wrapper looks
# and write its install receipt. CI passes it.

param(
    [string[]] $Shells,
    [string] $InstallScript,
    [string] $GeneratedInstaller
)

$ErrorActionPreference = 'Stop'

if (-not $InstallScript) { $InstallScript = Join-Path $PSScriptRoot '..\install.ps1' }
$installPs1 = (Resolve-Path $InstallScript).Path
$originalUserProfile = $env:USERPROFILE
$originalHomeDrive = $env:HOMEDRIVE
$originalHomePath = $env:HOMEPATH
$originalEnvHome = $env:HOME
$originalPath = $env:Path
$originalLocalAppData = $env:LOCALAPPDATA
$hadOriginalInstallerScript = Test-Path Env:\PIDASH_INSTALLER_SCRIPT
$originalInstallerScript = $env:PIDASH_INSTALLER_SCRIPT
$work = Join-Path ([System.IO.Path]::GetTempPath()) "pidash-install-test-$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $work | Out-Null
try {

if (-not $Shells) {
    $Shells = @("$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe")
    $pwsh = Get-Command pwsh.exe -ErrorAction SilentlyContinue
    if ($pwsh) { $Shells += $pwsh.Source }
}

# ---------------------------------------------------------------- fixtures

# Fake pidash.exe: echoes its arguments and exits with FAKE_PIDASH_ENGINE_EXIT
# for `engine …` and FAKE_PIDASH_EXIT for anything else. Compiled with
# Windows PowerShell's Add-Type, which can emit a console exe.
$fakeExe = Join-Path $work 'fake-pidash.exe'
$fakeSource = @'
public static class FakePidash {
    public static int Main(string[] args) {
        string joined = string.Join(" ", args);
        string me = System.Diagnostics.Process.GetCurrentProcess().ProcessName;
        System.Console.WriteLine("fake-pidash: " + joined);
        System.Console.WriteLine("fake-exe: " + me + " " + joined);
        string dir = System.IO.Path.GetDirectoryName(System.Reflection.Assembly.GetEntryAssembly().Location);
        if (joined == "install" && System.IO.File.Exists(System.IO.Path.Combine(dir, "pidash.exe")) && me != "pidash") {
            System.Console.WriteLine("fake-exe: " + me + " install SAW-PIDASH-BESIDE");
        }
        string fail = System.Environment.GetEnvironmentVariable("FAKE_FAIL_COMMAND");
        if (!string.IsNullOrEmpty(fail) && (me + " " + joined).StartsWith(fail)) { return 9; }
        string name = (args.Length > 0 && args[0] == "engine") ? "FAKE_PIDASH_ENGINE_EXIT" : "FAKE_PIDASH_EXIT";
        string code = System.Environment.GetEnvironmentVariable(name);
        return string.IsNullOrEmpty(code) ? 0 : int.Parse(code);
    }
}
'@
$compile = "Add-Type -TypeDefinition @'`n$fakeSource`n'@ -OutputAssembly '$fakeExe' -OutputType ConsoleApplication"
$encodedCompile = [Convert]::ToBase64String([System.Text.Encoding]::Unicode.GetBytes($compile))
& "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -EncodedCommand $encodedCompile
if (-not (Test-Path $fakeExe)) { throw "could not build $fakeExe" }

$python = @(Get-Command python.exe, python3.exe -CommandType Application -ErrorAction SilentlyContinue)[0]
if (-not $python) { throw 'these tests need Python to stamp install.ps1 (runner/scripts/pin_install_wrappers.py)' }
$pinScript = (Resolve-Path (Join-Path $PSScriptRoot '..\scripts\pin_install_wrappers.py')).Path
# The pidash line (pidash-v): its archive holds pidash.exe and opendash.exe
# (rename design §5 "P2, rev 5"). The opendash line (opendash-v, opendash.exe
# only) and its takeover of a pidash install have their own cases below.
$releaseTag = 'pidash-v0.1.41'
$archiveName = 'pidash-x86_64-pc-windows-msvc.zip'

# The archive: pidash.exe and opendash.exe at the top, as cargo-dist zips them.
$zipSource = Join-Path $work 'zip-source'
New-Item -ItemType Directory -Path $zipSource | Out-Null
Copy-Item -LiteralPath $fakeExe -Destination (Join-Path $zipSource 'pidash.exe')
Copy-Item -LiteralPath $fakeExe -Destination (Join-Path $zipSource 'opendash.exe')
$fakeArchive = Join-Path $work $archiveName
Compress-Archive -Path (Join-Path $zipSource 'pidash.exe'), (Join-Path $zipSource 'opendash.exe') -DestinationPath $fakeArchive

# Mirrors cargo-dist's generated installer: it installs from the archive at
# -ArtifactDownloadUrl, placing the binary in CARGO_DIST_FORCE_INSTALL_DIR
# when set, else PowerShell's $HOME/.local/bin; on failure it prints the
# error and calls `exit 1`. It honours only the generic override, so the
# wrapper must pass the install directory explicitly rather than rely on
# cargo-dist reading the user's OPENDASH_INSTALL_DIR.
$installerOk = @'
param([string] $ArtifactDownloadUrl, [switch] $NoModifyPath)
if ($env:PIDASH_TEST_HOME) { Set-Variable -Name HOME -Value $env:PIDASH_TEST_HOME -Force }
$src = Join-Path ([uri]$ArtifactDownloadUrl).LocalPath 'pidash-x86_64-pc-windows-msvc.zip'
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) "fake-installer-$([guid]::NewGuid())"
Expand-Archive -LiteralPath $src -DestinationPath $tmp
Write-Host "fake-installer: OPENDASH_INSTALL_DIR=$env:OPENDASH_INSTALL_DIR CARGO_DIST_FORCE_INSTALL_DIR=$env:CARGO_DIST_FORCE_INSTALL_DIR"
$dest = if ($env:CARGO_DIST_FORCE_INSTALL_DIR) { $env:CARGO_DIST_FORCE_INSTALL_DIR } else { Join-Path $HOME '.local\bin' }
New-Item -ItemType Directory -Force -Path $dest | Out-Null
foreach ($exe in Get-ChildItem -LiteralPath $tmp -Filter '*.exe') {
    Copy-Item -LiteralPath $exe.FullName -Destination (Join-Path $dest $exe.Name) -Force
}
Remove-Item -Recurse -Force -LiteralPath $tmp
Write-Host "fake-installer: installed from $ArtifactDownloadUrl"
'@
# The opendash line's archive and installer: opendash.exe alone.
$opendashTag = 'opendash-v0.1.41'
$opendashArchiveName = 'opendash-x86_64-pc-windows-msvc.zip'
$opendashArchive = Join-Path $work $opendashArchiveName
Compress-Archive -Path (Join-Path $zipSource 'opendash.exe') -DestinationPath $opendashArchive
$opendashInstallerOk = $installerOk.Replace($archiveName, $opendashArchiveName)
$installerFails = @'
param([string] $ArtifactDownloadUrl, [switch] $NoModifyPath)
$InformationPreference = "Continue"
try {
  throw "fake-installer: boom"
} catch {
  Write-Information $_
  exit 1
}
'@
$installerNoBinary = @'
param([string] $ArtifactDownloadUrl, [switch] $NoModifyPath)
Write-Host 'fake-installer: nothing installed'
'@

# A release on disk, laid out as `<base>/<tag>/<asset>`, with install.ps1
# stamped for it. Returns the base (for OPENDASH_RELEASE_DOWNLOAD_URL), the
# release directory and the stamped wrapper.
function New-FakeRelease([string] $installerBody) {
    $base = Join-Path $work "releases-$([guid]::NewGuid())"
    $dir = Join-Path $base $releaseTag
    New-Item -ItemType Directory -Path $dir | Out-Null
    Copy-Item -LiteralPath $fakeArchive -Destination (Join-Path $dir $archiveName)
    Set-Content -LiteralPath (Join-Path $dir 'pidash-installer.ps1') -Value $installerBody -Encoding UTF8
    Set-Content -LiteralPath (Join-Path $dir 'release-manifest.json') -Value '{"schema":1}' -Encoding ASCII
    Set-Content -LiteralPath (Join-Path $dir 'release-manifest.json.sigstore.json') -Value '{}' -Encoding ASCII
    & $python.Source -I $pinScript --tag $releaseTag --assets $dir $installPs1 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "could not stamp install.ps1 for $dir" }
    return [pscustomobject]@{ Base = $base; Dir = $dir; Wrapper = (Join-Path $dir 'install.ps1') }
}
# The same for an opendash-v release.
function New-OpendashRelease {
    $base = Join-Path $work "releases-$([guid]::NewGuid())"
    $dir = Join-Path $base $opendashTag
    New-Item -ItemType Directory -Path $dir | Out-Null
    Copy-Item -LiteralPath $opendashArchive -Destination (Join-Path $dir $opendashArchiveName)
    Set-Content -LiteralPath (Join-Path $dir 'opendash-installer.ps1') -Value $opendashInstallerOk -Encoding UTF8
    Set-Content -LiteralPath (Join-Path $dir 'opendash-release-manifest.json') -Value '{"schema":1}' -Encoding ASCII
    Set-Content -LiteralPath (Join-Path $dir 'opendash-release-manifest.json.sigstore.json') -Value '{}' -Encoding ASCII
    & $python.Source -I $pinScript --tag $opendashTag --assets $dir $installPs1 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "could not stamp install.ps1 for $dir" }
    return [pscustomobject]@{ Base = $base; Dir = $dir; Wrapper = (Join-Path $dir 'install.ps1') }
}
$unreachable = 'https://127.0.0.1:9'

# ---------------------------------------------------------------- harness

$failures = New-Object System.Collections.Generic.List[string]
$passed = 0

function Invoke-Child([string] $shell, [string] $command) {
    # Windows PowerShell turns a child's stderr lines into terminating errors
    # under 'Stop'; the child's output is data here, not a harness failure.
    $ErrorActionPreference = 'Continue'
    $encoded = [Convert]::ToBase64String([System.Text.Encoding]::Unicode.GetBytes($command))
    $out = & $shell -NoProfile -EncodedCommand $encoded 2>&1 | Out-String
    return [pscustomobject]@{ Output = $out; ExitCode = $LASTEXITCODE }
}

# Every case gets its own profile and a minimal PATH, so a real pidash
# already installed on the test machine can't leak in. -MsiCopy puts a fake
# older copy on PATH, the way the MSI adds Program Files\pidash\bin to it.
# (Program Files itself can't be faked: Windows resets ProgramFiles in every
# new process, which is also why install.ps1 searches PATH instead.)
function Set-CaseEnv([string] $releaseBase, [int] $pidashExit, [string] $installDir,
                     [switch] $MsiCopy, [switch] $DifferentUserProfile, [int] $engineExit = 0) {
    $home_ = Join-Path $work "home-$([guid]::NewGuid())"
    New-Item -ItemType Directory -Path $home_ | Out-Null
    $homeDrive = Split-Path -Qualifier $home_
    if (-not $homeDrive) { throw "test home must have a drive qualifier: $home_" }
    $env:HOMEDRIVE = $homeDrive
    $env:HOMEPATH = $home_.Substring($homeDrive.Length)
    $env:USERPROFILE = if ($DifferentUserProfile) {
        $differentProfile = Join-Path $work "profile-$([guid]::NewGuid())"
        New-Item -ItemType Directory -Path $differentProfile | Out-Null
        $differentProfile
    } else {
        $home_
    }
    # cargo-dist's former `$env:HOME` rendering failed on normal Windows
    # machines because this environment variable is ordinarily absent.
    Remove-Item Env:\HOME -ErrorAction SilentlyContinue
    # Where cargo-dist's real installer writes its install receipt.
    $env:LOCALAPPDATA = Join-Path $home_ 'AppData\Local'
    New-Item -ItemType Directory -Force -Path $env:LOCALAPPDATA | Out-Null
    $env:Path = "$env:SystemRoot\System32;$env:SystemRoot"
    if ($MsiCopy) {
        $msiBin = Join-Path $work "msi-$([guid]::NewGuid())\pidash\bin"
        New-Item -ItemType Directory -Path $msiBin | Out-Null
        Copy-Item -LiteralPath $fakeExe -Destination (Join-Path $msiBin 'pidash.exe')
        $env:Path = "$msiBin;$env:Path"
    }
    $env:OPENDASH_RELEASE_DOWNLOAD_URL = $releaseBase
    Remove-Item Env:\PIDASH_RELEASE_DOWNLOAD_URL -ErrorAction SilentlyContinue
    $env:FAKE_PIDASH_EXIT = "$pidashExit"
    $env:FAKE_PIDASH_ENGINE_EXIT = "$engineExit"
    $script:caseInstallerScript = "existing-$([guid]::NewGuid())"
    $env:PIDASH_INSTALLER_SCRIPT = $script:caseInstallerScript
    if ($DifferentUserProfile) { $env:PIDASH_TEST_HOME = $home_ } else { Remove-Item Env:\PIDASH_TEST_HOME -ErrorAction SilentlyContinue }
    if ($installDir) { $env:OPENDASH_INSTALL_DIR = $installDir } else { Remove-Item Env:\OPENDASH_INSTALL_DIR -ErrorAction SilentlyContinue }
    Remove-Item Env:\PIDASH_INSTALL_DIR -ErrorAction SilentlyContinue
    Remove-Item Env:\CARGO_DIST_FORCE_INSTALL_DIR -ErrorAction SilentlyContinue
    $script:caseHome = $home_
}

# Runs install.ps1 exactly like `irm | iex`, then proves the session is still
# alive and reports what the caller can observe afterwards. The try/catch
# models an interactive prompt, where an uncaught error prints and the
# session carries on — only `exit` actually ends it.
function Invoke-ViaIex([string] $shell, [string] $wrapper) {
    $cmd = @"
if (`$env:PIDASH_TEST_HOME) { Set-Variable -Name HOME -Value `$env:PIDASH_TEST_HOME -Force }
try { Get-Content -Raw -LiteralPath '$wrapper' | Invoke-Expression } catch { Write-Host "UNCAUGHT: `$_" }
Write-Host "SESSION-ALIVE exit=`$LASTEXITCODE eap=`$ErrorActionPreference interactive=`$([Environment]::UserInteractive)"
Write-Host "SESSION-PATH home=<`$HOME> profile=<`$env:USERPROFILE> firstpath=<`$((`$env:Path -split ';')[0])>"
Write-Host "SESSION-INSTALLER-SCRIPT <`$env:PIDASH_INSTALLER_SCRIPT>"
"@
    return Invoke-Child $shell $cmd
}

function Assert-Case([string] $name, [bool] $condition, [string] $detail) {
    if ($condition) {
        $script:passed++
        Write-Host "  ok   $name"
    } else {
        $script:failures.Add("$name`n$detail")
        Write-Host "  FAIL $name"
    }
}

# Execute the wrapper's actual session-PATH block in isolation. Installing a
# fake executable at C:\ would require administrator access, but path handling
# itself does not: the old TrimEnd implementation turned C:\ into drive-relative
# C:, and this check catches that regression directly.
function Test-DriveRootPathUpdate {
    $source = Get-Content -Raw -LiteralPath $installPs1
    $match = [regex]::Match(
        $source,
        '(?s)# pidash-install-test:begin-session-path\r?\n(?<body>.*?)\r?\n\s*# pidash-install-test:end-session-path'
    )
    if (-not $match.Success) { throw 'could not find install.ps1 session-PATH test block' }

    $savedPath = $env:Path
    try {
        $installDir = [System.IO.Path]::GetPathRoot($work)
        $env:Path = "$installDir;$env:SystemRoot\System32"
        & ([scriptblock]::Create($match.Groups['body'].Value))
        $pathEntries = @($env:Path -split ';')
        Assert-Case 'drive-root install dir / root remains absolute' ($pathEntries[0] -eq $installDir) $env:Path
        Assert-Case 'drive-root install dir / duplicate removed' `
            (@($pathEntries | Where-Object { $_ -eq $installDir }).Count -eq 1) $env:Path
    } finally {
        $env:Path = $savedPath
    }
}

# Windows PowerShell 5.1 on an older .NET Framework defaults to SSL 3 and
# TLS 1.0, which GitHub refuses, so its downloads fail with a bare "could not
# download". The wrapper must add TLS 1.2 to what the session already allows
# before it downloads anything, without taking away a protocol (TLS 1.3 where
# present), and must leave the OS default (SystemDefault, 0) alone. The child
# presets the session's protocols, runs the wrapper like `irm | iex` against
# an unreachable mirror (so it gets as far as downloading) and reports them.
function Test-TlsCase([string] $shell, [string] $name, [string] $preset, [scriptblock] $check) {
    $release = New-FakeRelease $installerOk
    Set-CaseEnv $unreachable 0 ''
    $cmd = @"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]($preset)
try { Get-Content -Raw -LiteralPath '$($release.Wrapper)' | Invoke-Expression } catch { Write-Host "UNCAUGHT: `$_" }
Write-Host "SESSION-TLS <`$([int][Net.ServicePointManager]::SecurityProtocol)>"
"@
    $r = Invoke-Child $shell $cmd
    if ($r.Output -notmatch 'SESSION-TLS <(-?\d+)>') {
        Assert-Case "$name / protocols reported" $false $r.Output
        return
    }
    $after = [int]$Matches[1]
    Assert-Case "$name / reached the download" ($r.Output -match 'Could not download') $r.Output
    Assert-Case "$name / protocols after the run ($after)" (& $check $after) $r.Output
}

# -Release: a release from New-FakeRelease (its wrapper is what runs, unless
# -Wrapper names another). -Tamper runs on the release after stamping.
# -ExpectUntouched: an older pidash.exe is installed first and must be left
# exactly as it was, and cargo-dist's installer must not run.
function Test-IexCase([string] $shell, [string] $name, [string] $installerBody, [int] $pidashExit,
                      [int] $expectExit, [string[]] $expectText, [switch] $NeedsInteractive,
                      [string] $InstallDir, [switch] $MsiCopy, [switch] $ExpectOnPath,
                      [string[]] $RejectText, [switch] $DifferentUserProfile,
                      [int] $EngineExit = 0, [scriptblock] $Tamper, [string] $Wrapper,
                      [string] $ReleaseBase, [switch] $ExpectUntouched, [string] $ServerUrl) {
    if ($ServerUrl) { $env:OPENDASH_URL = $ServerUrl } else { Remove-Item Env:\OPENDASH_URL -ErrorAction SilentlyContinue }
    Remove-Item Env:\PIDASH_URL -ErrorAction SilentlyContinue
    $release = New-FakeRelease $installerBody
    if ($Tamper) { & $Tamper $release }
    $base = if ($ReleaseBase) { $ReleaseBase } else { $release.Base }
    $run = if ($Wrapper) { $Wrapper } else { $release.Wrapper }
    Set-CaseEnv $base $pidashExit $InstallDir -MsiCopy:$MsiCopy -DifferentUserProfile:$DifferentUserProfile -EngineExit $EngineExit
    $expectedDir = if ($InstallDir) { $InstallDir } else { Join-Path $script:caseHome '.local\bin' }
    $oldPidash = Join-Path $expectedDir 'pidash.exe'
    if ($ExpectUntouched) {
        New-Item -ItemType Directory -Force -Path $expectedDir | Out-Null
        Set-Content -LiteralPath $oldPidash -Value 'older pidash' -Encoding ASCII
    }
    $r = Invoke-ViaIex $shell $run
    if ($ExpectUntouched) {
        $kept = (Test-Path -LiteralPath $oldPidash) -and ((Get-Content -Raw -LiteralPath $oldPidash).Trim() -eq 'older pidash')
        Assert-Case "$name / installed pidash left as it was" $kept $r.Output
        Assert-Case "$name / cargo-dist installer did not run" ($r.Output -notmatch 'fake-installer:') $r.Output
    }
    $alive = $r.Output -match 'SESSION-ALIVE exit=(-?\d+) eap=(\w+) interactive=(\w+)'
    if (-not $alive) {
        Assert-Case "$name / session survives" $false $r.Output
        return
    }
    $exit, $eap, $interactive = [int]$Matches[1], $Matches[2], ($Matches[3] -eq 'True')
    $pathReported = $r.Output -match 'SESSION-PATH home=<(.*)> profile=<(.*)> firstpath=<(.*)>'
    if ($pathReported) {
        $reportedHome, $reportedProfile, $firstPath = $Matches[1], $Matches[2], $Matches[3]
    } else {
        $reportedHome, $reportedProfile, $firstPath = $null, $null, $null
    }
    Assert-Case "$name / session survives" $true ''
    Assert-Case "$name / session paths reported" $pathReported $r.Output
    Assert-Case "$name / no uncaught error" ($r.Output -notmatch 'UNCAUGHT:') $r.Output
    Assert-Case "$name / ErrorActionPreference not leaked" ($eap -eq 'Continue') $r.Output
    Assert-Case "$name / existing installer variable restored" `
        ($r.Output -match "SESSION-INSTALLER-SCRIPT <$([regex]::Escape($script:caseInstallerScript))>") $r.Output
    if ($DifferentUserProfile) {
        Assert-Case "$name / HOME differs from USERPROFILE" ($reportedHome -ne $reportedProfile) $r.Output
        Assert-Case "$name / wrapper follows HOME" ($reportedHome -eq $script:caseHome) $r.Output
    }
    if ($ExpectOnPath) {
        # Checked before the interactive split: the PATH fix happens either way.
        Assert-Case "$name / install dir is first on this window's PATH" ($firstPath -eq $expectedDir) "$firstPath`n$($r.Output)"
    }
    foreach ($t in $RejectText) {
        Assert-Case "$name / does not show '$t'" ($r.Output -notmatch [regex]::Escape($t)) $r.Output
    }
    if ($NeedsInteractive -and -not $interactive) {
        # No desktop session: install.ps1 takes its headless branch instead
        # of running `pidash auth login`, which must still succeed quietly.
        Assert-Case "$name / headless branch exits 0" ($exit -eq 0 -and $r.Output -match 'skipping auto-auth') $r.Output
        return
    }
    Assert-Case "$name / `$LASTEXITCODE = $expectExit" ($exit -eq $expectExit) $r.Output
    foreach ($t in $expectText) {
        Assert-Case "$name / shows '$t'" ($r.Output -match [regex]::Escape($t)) $r.Output
    }
}

# The pidash line installs both commands from its archive; the wrapper
# creates neither (no alias copy since rev 5).
function Test-PidashLineInstallsBothCommands([string] $shell, [string] $installerBody) {
    $release = New-FakeRelease $installerBody
    Set-CaseEnv $release.Base 0 ''
    $expectedDir = Join-Path $script:caseHome '.local\bin'
    $r = Invoke-ViaIex $shell $release.Wrapper
    $both = (Test-Path -PathType Leaf -LiteralPath (Join-Path $expectedDir 'pidash.exe')) -and `
        (Test-Path -PathType Leaf -LiteralPath (Join-Path $expectedDir 'opendash.exe'))
    Assert-Case "install / pidash.exe and opendash.exe from the archive" $both $r.Output
    $noCopy = -not ($r.Output -match 'Could not write opendash.exe')
    Assert-Case "install / the wrapper writes no alias" $noCopy $r.Output
}

# The opendash line: a fresh install gets opendash.exe alone; over a pidash
# install it takes over (pidash stops only once opendash.exe is in, the
# service moves, then pidash.exe goes); if moving the service fails, pidash
# is started again and kept. A pidash elsewhere on PATH is refused, and the
# pidash line refuses to replace an opendash install.
function Test-OpendashLine([string] $shell) {
    Remove-Item Env:\OPENDASH_URL, Env:\PIDASH_URL, Env:\FAKE_FAIL_COMMAND -ErrorAction SilentlyContinue

    $release = New-OpendashRelease
    Set-CaseEnv $release.Base 0 ''
    $dir = Join-Path $script:caseHome '.local\bin'
    $r = Invoke-ViaIex $shell $release.Wrapper
    Assert-Case 'opendash line / fresh install has opendash.exe' (Test-Path -PathType Leaf -LiteralPath (Join-Path $dir 'opendash.exe')) $r.Output
    Assert-Case 'opendash line / fresh install has no pidash.exe' (-not (Test-Path -LiteralPath (Join-Path $dir 'pidash.exe'))) $r.Output

    foreach ($label in @('takeover')) {
        $release = New-OpendashRelease
        Set-CaseEnv $release.Base 0 ''
        $dir = Join-Path $script:caseHome '.local\bin'
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        Copy-Item -LiteralPath $fakeExe -Destination (Join-Path $dir 'pidash.exe')
        $r = Invoke-ViaIex $shell $release.Wrapper
        Assert-Case "opendash line / $label / pidash stopped" ($r.Output -match 'fake-exe: pidash stop') $r.Output
        Assert-Case "opendash line / $label / service moved" ($r.Output -match 'fake-exe: opendash install') $r.Output
        $stopAt = $r.Output.IndexOf('fake-exe: pidash stop')
        $installedAt = $r.Output.IndexOf('fake-installer: installed')
        Assert-Case "opendash line / $label / pidash keeps running until opendash.exe is in" ($installedAt -ge 0 -and $stopAt -gt $installedAt) $r.Output
        Assert-Case "opendash line / $label / pidash.exe removed" (-not (Test-Path -LiteralPath (Join-Path $dir 'pidash.exe'))) $r.Output
        Assert-Case "opendash line / $label / opendash install ran without pidash.exe beside it" ($r.Output -notmatch 'SAW-PIDASH-BESIDE') $r.Output
        Assert-Case "opendash line / $label / says pidash was replaced" ($r.Output -match 'pidash has been replaced by opendash') $r.Output
        Assert-Case "opendash line / $label / no new sign-in" ($r.Output -notmatch 'auth login') $r.Output
    }

    $release = New-OpendashRelease
    Set-CaseEnv $release.Base 0 ''
    $env:FAKE_FAIL_COMMAND = 'opendash install'
    $dir = Join-Path $script:caseHome '.local\bin'
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Copy-Item -LiteralPath $fakeExe -Destination (Join-Path $dir 'pidash.exe')
    $r = Invoke-ViaIex $shell $release.Wrapper
    Remove-Item Env:\FAKE_FAIL_COMMAND -ErrorAction SilentlyContinue
    Assert-Case 'opendash line / failed takeover / pidash.exe kept' (Test-Path -PathType Leaf -LiteralPath (Join-Path $dir 'pidash.exe')) $r.Output
    Assert-Case 'opendash line / failed takeover / pidash service restored and started' `
        (($r.Output -match 'fake-exe: pidash install') -and ($r.Output -match 'fake-exe: pidash start')) $r.Output
    Assert-Case 'opendash line / failed takeover / says so' ($r.Output -match 'pidash was started again') $r.Output
    Assert-Case 'opendash line / failed takeover / fails' ($r.Output -match 'SESSION-ALIVE exit=9 ') $r.Output

    $release = New-OpendashRelease
    Set-CaseEnv $release.Base 0 '' -MsiCopy
    $r = Invoke-ViaIex $shell $release.Wrapper
    Assert-Case 'opendash line / a pidash elsewhere is refused' (($r.Output -match 'outside') -and ($r.Output -match 'SESSION-ALIVE exit=1 ')) $r.Output
    Assert-Case 'opendash line / a pidash elsewhere: nothing installed' ($r.Output -notmatch 'fake-installer:') $r.Output

    $release = New-FakeRelease $installerOk
    Set-CaseEnv $release.Base 0 ''
    $dir = Join-Path $script:caseHome '.local\bin'
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Copy-Item -LiteralPath $fakeExe -Destination (Join-Path $dir 'opendash.exe')
    $r = Invoke-ViaIex $shell $release.Wrapper
    Assert-Case 'pidash line / an opendash install is not replaced' `
        (($r.Output -match 'this computer has the opendash install') -and -not (Test-Path -LiteralPath (Join-Path $dir 'pidash.exe'))) $r.Output
}

# ---------------------------------------------------------------- cases

    Test-DriveRootPathUpdate

    foreach ($shell in $Shells) {
        Write-Host ''
        Write-Host "== $shell"

        # cargo-dist's installer runs after the new agent version is in, so
        # its failure must not be reported as "nothing was installed".
        Test-IexCase $shell 'installer fails' $installerFails 0 1 @('fake-installer: boom', 'The pidash installer failed', 'Open Dash Agent for') `
            -RejectText @('Nothing was installed')
        Test-IexCase $shell 'download fails' $installerOk 0 1 @('Could not download', 'Nothing was installed') -ReleaseBase $unreachable
        # TLS 1.2 is added for the downloads (3072 = Tls12, 192 = Tls,
        # 48 = Ssl3, 0 = SystemDefault).
        Test-TlsCase $shell 'old .NET default (TLS 1.0 only) gains TLS 1.2' '192' { param($p) $p -eq (192 -bor 3072) }
        Test-TlsCase $shell 'TLS 1.2 already allowed is left as it was' '3072' { param($p) $p -eq 3072 }
        Test-TlsCase $shell 'OS default is left to the OS' '0' { param($p) $p -eq 0 }
        # Like install.sh, the download seam takes https or a local directory,
        # never plain http or a network share.
        Test-IexCase $shell 'plain http mirror refused' $installerOk 0 1 @('OPENDASH_RELEASE_DOWNLOAD_URL', 'Nothing was installed') `
            -ReleaseBase 'http://127.0.0.1:9' -ExpectUntouched -RejectText @('fake-pidash:', 'Could not download')
        Test-IexCase $shell 'network share mirror refused' $installerOk 0 1 @('OPENDASH_RELEASE_DOWNLOAD_URL', 'Nothing was installed') `
            -ReleaseBase '\\127.0.0.1\releases' -ExpectUntouched -RejectText @('fake-pidash:', 'Could not download')
        Test-IexCase $shell 'binary missing after install' $installerNoBinary 0 1 @('pidash.exe not found')
        Test-IexCase $shell 'install + login succeed' $installerOk 0 0 @('fake-pidash: engine install --from', 'fake-installer: installed from file:', 'install --migrate-legacy', 'fake-pidash: auth login') -NeedsInteractive `
            -ExpectOnPath -RejectText @('another copy of the runner')
        Test-IexCase $shell 'login fails' $installerOk 7 7 @('fake-pidash: engine install', 'fake-pidash: auth login') -NeedsInteractive
        # A self-host URL reaches login as given; without one the wrapper
        # names no server, and it never adds --force.
        Test-IexCase $shell 'self-host URL' $installerOk 0 0 @('fake-pidash: auth login --url https://pd.example.test') -NeedsInteractive `
            -ServerUrl 'https://pd.example.test' -RejectText @('--force')
        Test-IexCase $shell 'no server named' $installerOk 0 0 @('fake-pidash: auth login') -NeedsInteractive `
            -RejectText @('fake-pidash: auth login --')
        # The wrapper must look where cargo-dist installed, not a fixed path,
        # and install the agent for that pidash.
        $customDir = Join-Path $work "custom-dir-$([guid]::NewGuid())"
        Test-IexCase $shell 'OPENDASH_INSTALL_DIR override' $installerOk 0 0 @("--install-dir $customDir", "fake-installer: OPENDASH_INSTALL_DIR=$customDir CARGO_DIST_FORCE_INSTALL_DIR=$customDir", 'fake-pidash: auth login') -NeedsInteractive `
            -InstallDir $customDir -ExpectOnPath
        # Windows PowerShell 5.1 can derive $HOME separately from USERPROFILE.
        # Keep them deliberately different so the fake installer and wrapper
        # must agree on cargo-dist's actual $HOME destination.
        if ([System.IO.Path]::GetFileName($shell) -ieq 'powershell.exe') {
            Test-IexCase $shell 'HOME differs from USERPROFILE' $installerOk 0 0 @('fake-installer: installed') `
                -DifferentUserProfile -ExpectOnPath
        }
        # An MSI copy on the system PATH would shadow the new install: warn.
        Test-IexCase $shell 'older MSI copy present' $installerOk 0 0 @('another copy of the runner', 'pidash\bin\pidash.exe', 'Installed apps') -NeedsInteractive `
            -MsiCopy -ExpectOnPath
        Test-PidashLineInstallsBothCommands $shell $installerOk
        Test-OpendashLine $shell

        # The installer cargo-dist really generates, not the fake: the
        # wrapper's file:// hand-off must work with it, it must install where
        # the wrapper looks (its default, or OPENDASH_INSTALL_DIR), and it must
        # write the install receipt `pidash update` needs.
        if ($GeneratedInstaller) {
            $generatedBody = Get-Content -Raw -LiteralPath (Resolve-Path $GeneratedInstaller).Path
            foreach ($dir in @('', (Join-Path $work "generated-dir-$([guid]::NewGuid())"))) {
                $label = if ($dir) { 'generated cargo-dist installer + OPENDASH_INSTALL_DIR' } else { 'generated cargo-dist installer' }
                Test-IexCase $shell $label $generatedBody 0 0 @('fake-pidash: engine install --from', 'fake-pidash: auth login') -NeedsInteractive `
                    -InstallDir $dir -ExpectOnPath -RejectText @('fake-installer:')
                $expectedDir = if ($dir) { $dir } else { Join-Path $script:caseHome '.local\bin' }
                $receipt = Join-Path $env:LOCALAPPDATA 'pidash\pidash-receipt.json'
                $receiptText = if (Test-Path -LiteralPath $receipt) { Get-Content -Raw -LiteralPath $receipt } else { '' }
                Assert-Case "$label / pidash.exe installed" (Test-Path -PathType Leaf -LiteralPath (Join-Path $expectedDir 'pidash.exe')) $expectedDir
                Assert-Case "$label / install receipt names the install dir" `
                    ($receiptText.Contains('"install_prefix":"' + $expectedDir.Replace('\', '\\') + '"')) "$receipt`n$receiptText"
            }
        }

        # Verification: each failure installs nothing and replaces nothing.
        Test-IexCase $shell 'wrapper from the source tree' $installerOk 0 1 @('not from an Open Dash runner release') `
            -Wrapper $installPs1 -ExpectUntouched -RejectText @('fake-pidash:')
        Test-IexCase $shell 'mixed archive' $installerOk 0 1 @('does not match the digest pinned') -ExpectUntouched -RejectText @('fake-pidash:') `
            -Tamper { param($r) Set-Content -LiteralPath (Join-Path $r.Dir $archiveName) -Value 'another build' -Encoding ASCII }
        Test-IexCase $shell 'tampered cargo-dist installer' $installerOk 0 1 @('does not match the digest pinned') -ExpectUntouched -RejectText @('fake-pidash:') `
            -Tamper { param($r) Add-Content -LiteralPath (Join-Path $r.Dir 'pidash-installer.ps1') -Value 'Write-Host tampered' }
        Test-IexCase $shell 'unsigned release' $installerOk 0 1 @('release-manifest.json.sigstore.json') -ExpectUntouched -RejectText @('fake-pidash:') `
            -Tamper { param($r) Remove-Item -LiteralPath (Join-Path $r.Dir 'release-manifest.json.sigstore.json') }
        Test-IexCase $shell 'runner assets pass but the agent payload fails' $installerOk 0 1 @('fake-pidash: engine install --from', 'did not verify') `
            -EngineExit 3 -ExpectUntouched -RejectText @('fake-pidash: auth')

        # iex from inside the caller's own script must not exit that script.
        $release = New-FakeRelease $installerFails
        Set-CaseEnv $release.Base 0
        $caller = Join-Path $work 'caller.ps1'
        Set-Content -LiteralPath $caller -Encoding UTF8 -Value @"
Get-Content -Raw -LiteralPath '$($release.Wrapper)' | Invoke-Expression
Write-Host "CALLER-CONTINUED exit=`$LASTEXITCODE"
"@
        $r = Invoke-Child $shell "& '$caller'"
        Assert-Case 'iex inside a caller script / caller keeps running' ($r.Output -match 'CALLER-CONTINUED exit=1') $r.Output

        # Run as a file, the script must still exit with the failure code.
        $release = New-FakeRelease $installerFails
        Set-CaseEnv $release.Base 0
        $out = & $shell -NoProfile -File $release.Wrapper 2>&1 | Out-String
        Assert-Case 'run as a file / exits 1 on installer failure' ($LASTEXITCODE -eq 1) $out
    }
} finally {
    $env:USERPROFILE = $originalUserProfile
    $env:HOMEDRIVE = $originalHomeDrive
    $env:HOMEPATH = $originalHomePath
    if ($null -eq $originalEnvHome) { Remove-Item Env:\HOME -ErrorAction SilentlyContinue } else { $env:HOME = $originalEnvHome }
    $env:Path = $originalPath
    $env:LOCALAPPDATA = $originalLocalAppData
    if ($hadOriginalInstallerScript) {
        $env:PIDASH_INSTALLER_SCRIPT = $originalInstallerScript
    } else {
        Remove-Item Env:\PIDASH_INSTALLER_SCRIPT -ErrorAction SilentlyContinue
    }
    Remove-Item Env:\OPENDASH_RELEASE_DOWNLOAD_URL, Env:\PIDASH_RELEASE_DOWNLOAD_URL, Env:\OPENDASH_URL, Env:\PIDASH_URL, Env:\FAKE_FAIL_COMMAND, Env:\FAKE_PIDASH_EXIT, Env:\FAKE_PIDASH_ENGINE_EXIT, Env:\OPENDASH_INSTALL_DIR, Env:\PIDASH_INSTALL_DIR, Env:\PIDASH_TEST_HOME -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force -LiteralPath $work -ErrorAction SilentlyContinue
}

Write-Host ''
if ($failures.Count -gt 0) {
    Write-Host "$($failures.Count) failed, $passed passed"
    foreach ($f in $failures) { Write-Host "---- $f" }
    exit 1
}
Write-Host "all $passed checks passed"
exit 0
