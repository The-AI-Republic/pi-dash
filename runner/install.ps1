# Open Dash runner installer (Windows / PowerShell).
#
# PowerShell mirror of install.sh. Installs this release's pidash, verified,
# then launches `pidash auth login` so the user lands in the device-code
# flow on the same install one-liner. The runner is a "set up once, forget"
# daemon driven by Open Dash cloud, so the natural moment to authenticate is
# right now while the user is at the terminal — not the first time they
# happen to type `pidash` themselves (which may be never).
#
# Usage (each release attaches its own copy, pinned to that release; every
# release is published as opendash-v<version> and, for runners installed
# before the rename, as pidash-v<version>, each tag with its own copy):
#   irm https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v<version>/install.ps1 | iex
#
# What gets installed is exactly what was verified:
#
# 1. The release workflow stamps this file with its release tag and the
#    SHA-256 of the Windows archive and of cargo-dist's installer
#    (runner/scripts/pin_install_wrappers.py). The copy in the source tree
#    carries placeholders and refuses to run.
# 2. The archive, cargo-dist's installer and the release's signed manifest
#    (release-manifest.json and its Sigstore bundle) are downloaded from that
#    one tag. The archive and the installer must match the digests stamped
#    here.
# 3. The new pidash.exe, unpacked from that archive into a temp directory,
#    checks the manifest's Sigstore signature, the archive against its signed
#    digest and the archive's Open Dash Agent payload, and installs the agent
#    (`pidash engine install --from`). That writes only the new agent
#    version, beside any version already installed; the installed pidash
#    and the agent it uses are left as they were.
# 4. cargo-dist's installer installs pidash.exe from the verified local copy
#    (-ArtifactDownloadUrl), writing its install receipt and PATH entry as
#    before, so `pidash update` keeps working.
#
# There is no fallback: any failure stops the install and leaves an already
# installed pidash as it was.
#
# Self-hosted Open Dash: name your server, and sign-in goes there:
#   $env:OPENDASH_URL = 'https://pidash.example.com'
#   irm https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v<version>/install.ps1 | iex
#
# The wrapper never picks a server itself. With OPENDASH_URL it passes exactly
# that address to `opendash auth login --url`; without it, `opendash auth login`
# keeps a server this computer is already bound to, and otherwise says which
# one it is about to use. A computer bound to a different server is refused
# by `opendash auth login` (the wrapper never adds `--force`).
#
# `irm | iex` runs this text inside the *caller's* PowerShell session, so
# this script must never call `exit` there — that closes the user's
# window and hides any error they needed to read. Everything runs in the
# script block below, which reports failure through $LASTEXITCODE and
# `return`; only a file invocation (`powershell -File install.ps1`) turns
# that into a process exit code. Preferences like $ErrorActionPreference
# stay scoped to the block instead of leaking into the user's session; the
# deliberate changes to the session are putting pidash on its PATH and
# allowing TLS 1.2 for downloads (see the top of the block).
#
# Test seam: OPENDASH_RELEASE_DOWNLOAD_URL overrides where releases are
# downloaded from (an https mirror, or a local directory, laid out as
# `<base>/<tag>/<asset>`); plain http and network shares are refused, as in
# install.sh. The stamped digests and the signature check still apply. See
# runner/tests/install_ps1_test.ps1.

& {
    $ErrorActionPreference = 'Stop'
    # Windows PowerShell's progress bar slows a large download to a crawl.
    $ProgressPreference = 'SilentlyContinue'
    # Windows PowerShell 5.1 on an older .NET Framework allows only SSL 3 and
    # TLS 1.0, which GitHub refuses, so every download would fail with a bare
    # "could not download". Add TLS 1.2 to what the session allows. Only add:
    # TLS 1.3 stays allowed where it is, and a session on the OS default
    # (SystemDefault, 0) is left to the OS. This is a process-wide setting, so
    # it outlives the script block; allowing TLS 1.2 is the only change.
    $tls12 = [Net.SecurityProtocolType]::Tls12
    $protocols = [Net.ServicePointManager]::SecurityProtocol
    if ([int]$protocols -ne 0 -and -not ($protocols -band $tls12)) {
        [Net.ServicePointManager]::SecurityProtocol = $protocols -bor $tls12
    }

    # Stamped at release time. The copy in the source tree is not a release.
    $releaseTag = '@PIDASH_RELEASE_TAG@'
    # The release line (rename design §5 "P2, rev 5"): `pidash` (pidash-v,
    # pidash.exe and opendash.exe) or `opendash` (opendash-v, opendash.exe
    # only). The commands come from the release archive; this script places
    # what the archive holds and creates no name of its own.
    $line = '@PIDASH_LINE@'
    $archive = "$line-x86_64-pc-windows-msvc.zip"
    $installerName = "$line-installer.ps1"
    $manifest = if ($line -eq 'opendash') { 'opendash-release-manifest.json' } else { 'release-manifest.json' }
    $pinned = @{
        ("$line-x86_64-pc-windows-msvc.zip") = '@PIDASH_SHA256:LINE-x86_64-pc-windows-msvc.zip@'
        ("$line-installer.ps1") = '@PIDASH_SHA256:LINE-installer.ps1@'
    }
    $releases = 'https://github.com/The-AI-Republic/pi-dash/releases/download'
    $releasesOverride = if ($env:OPENDASH_RELEASE_DOWNLOAD_URL) { $env:OPENDASH_RELEASE_DOWNLOAD_URL } else { $env:PIDASH_RELEASE_DOWNLOAD_URL }
    if ($releasesOverride) { $releases = $releasesOverride }
    $releaseUrl = "$($releases.TrimEnd('/', '\'))/$releaseTag"

    $fail = {
        param([string] $message)
        Write-Host ''
        Write-Host "Error: $message"
        Write-Host 'Nothing was installed and an existing install was left as it was.'
        $global:LASTEXITCODE = 1
    }

    if ($releasesOverride) {
        $isHttps = $releases.StartsWith('https://', [System.StringComparison]::OrdinalIgnoreCase)
        $isLocal = [System.IO.Path]::IsPathRooted($releases) -and -not ($releases.StartsWith('\\') -or $releases.StartsWith('//'))
        if (-not ($isHttps -or $isLocal)) {
            & $fail "OPENDASH_RELEASE_DOWNLOAD_URL must be an https URL or a local directory, not $releases."
            return
        }
    }

    if (-not ((($line -eq 'opendash') -and ($releaseTag -like 'opendash-v[0-9]*')) -or
              (($line -eq 'pidash') -and ($releaseTag -like 'pidash-v[0-9]*')))) {
        & $fail 'this install.ps1 is not from an Open Dash runner release. Use the install.ps1 attached to an opendash-v<version> release on GitHub.'
        return
    }

    $installDir = if ($env:OPENDASH_INSTALL_DIR) { $env:OPENDASH_INSTALL_DIR } elseif ($env:PIDASH_INSTALL_DIR) { $env:PIDASH_INSTALL_DIR } elseif ($env:CARGO_DIST_FORCE_INSTALL_DIR) { $env:CARGO_DIST_FORCE_INSTALL_DIR } else { Join-Path $HOME '.local\bin' }
    $work = Join-Path ([System.IO.Path]::GetTempPath()) "$line-install-$([guid]::NewGuid())"
    # Only what the new binary verifies goes in here; the line's installer is
    # pointed at this directory.
    $releaseDir = Join-Path $work 'release'
    $unpacked = Join-Path $work 'unpacked'
    New-Item -ItemType Directory -Force -Path $releaseDir, $unpacked | Out-Null

    # Which install this computer already has in $installDir: pidash.exe is a
    # pidash install; opendash.exe with no pidash.exe beside it is an opendash
    # install. Installing the opendash line over a pidash install takes it
    # over (one daemon per computer); the pidash line never replaces opendash.
    $existingPidash = Join-Path $installDir 'pidash.exe'
    $hasPidash = Test-Path -PathType Leaf -LiteralPath $existingPidash
    $hasOpendashOnly = (-not $hasPidash) -and (Test-Path -PathType Leaf -LiteralPath (Join-Path $installDir 'opendash.exe'))
    if (($line -eq 'pidash') -and $hasOpendashOnly) {
        Remove-Item -Recurse -Force -LiteralPath $work -ErrorAction SilentlyContinue
        & $fail 'this computer has the opendash install, which replaced pidash. Update it with `opendash update`, or use the install.ps1 attached to an opendash-v<version> release.'
        return
    }
    $takeover = ($line -eq 'opendash') -and $hasPidash
    # A pidash elsewhere (the per-machine MSI under Program Files, another
    # install dir) is not taken over: installing opendash beside it would give
    # the computer two runners.
    if (($line -eq 'opendash') -and -not $takeover) {
        $installFull = [System.IO.Path]::GetFullPath($installDir).TrimEnd('\')
        $elsewhere = @(
            Get-Command 'pidash.exe' -All -CommandType Application -ErrorAction SilentlyContinue |
                ForEach-Object { $_.Source }
        ) | Where-Object { $_ -and ([System.IO.Path]::GetDirectoryName([System.IO.Path]::GetFullPath($_)).TrimEnd('\') -ne $installFull) } |
            Select-Object -First 1
        if ($elsewhere) {
            Remove-Item -Recurse -Force -LiteralPath $work -ErrorAction SilentlyContinue
            & $fail "pidash is installed at $elsewhere, outside $installDir (for example by the pidash MSI). Uninstall that pidash first (Settings > Apps for the MSI), or run this installer with OPENDASH_INSTALL_DIR set to its folder so opendash replaces it there."
            return
        }
    }
    try {
        # Download `name` from this release to `dest`; $null on failure.
        $download = {
            param([string] $name, [string] $dest)
            $url = "$releaseUrl/$name"
            try {
                if (Test-Path -PathType Leaf -LiteralPath $url) {
                    Copy-Item -LiteralPath $url -Destination $dest
                } else {
                    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $dest
                }
                return $dest
            } catch {
                Write-Host ''
                Write-Host "Could not download $name from $releaseUrl"
                Write-Host "  $_"
                return $null
            }
        }
        # $true when `file` matches the digest stamped for `name`.
        $matchesPin = {
            param([string] $name, [string] $file)
            $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash.ToLowerInvariant()
            if ($got -ne $pinned[$name]) {
                & $fail "$name does not match the digest pinned in this install.ps1 for $releaseTag (got $got). The release is mixed or was tampered with."
                return $false
            }
            return $true
        }

        Write-Host "==> Downloading $line $releaseTag ($archive)..."
        $installerPath = Join-Path $work $installerName
        if (-not (& $download $installerName $installerPath)) { & $fail 'the download failed.'; return }
        if (-not (& $matchesPin $installerName $installerPath)) { return }
        $archivePath = Join-Path $releaseDir $archive
        if (-not (& $download $archive $archivePath)) { & $fail 'the download failed.'; return }
        if (-not (& $matchesPin $archive $archivePath)) { return }
        foreach ($name in $manifest, "$manifest.sigstore.json") {
            if (-not (& $download $name (Join-Path $releaseDir $name))) { & $fail 'the download failed.'; return }
        }

        try {
            Expand-Archive -LiteralPath $archivePath -DestinationPath $unpacked
        } catch {
            & $fail "could not unpack ${archive}: $_"
            return
        }
        $newBin = Join-Path $unpacked "$line.exe"
        if (-not (Test-Path -PathType Leaf -LiteralPath $newBin)) {
            & $fail "$archive holds no $line.exe."
            return
        }

        # The new binary checks the signed manifest, the archive against it
        # and the Open Dash Agent payload, then installs the agent for the
        # install that will live in $installDir. The agent goes in beside any
        # version already there, so the runner installed today keeps working
        # if anything after this fails.
        Write-Host ''
        Write-Host '==> Verifying the signed release and installing the Open Dash Agent...'
        try {
            & $newBin engine install --from $releaseDir --install-dir $installDir
        } catch {
            Write-Host "  $_"
            $global:LASTEXITCODE = 1
        }
        if ($LASTEXITCODE -ne 0) {
            & $fail "$line $releaseTag did not verify, or its Open Dash Agent could not be installed (see above)."
            return
        }

        # The cargo-dist installer ends every failure with `exit 1`. Run it in a
        # child PowerShell so that exit only ends the child: the user keeps their
        # window, sees the installer's own error text, and we read its exit code.
        # The child evaluates the script text the way `irm | iex` would, so
        # execution-policy handling and the installer's own policy check behave
        # the same as a direct iex. It installs from the verified local copy.
        Write-Host ''
        Write-Host "==> Installing $line..."
        $artifactUrl = ([uri]($releaseDir + [System.IO.Path]::DirectorySeparatorChar)).AbsoluteUri
        $quote = { param([string] $s) "'" + $s.Replace("'", "''") + "'" }
        # The child is told the install directory explicitly, under every
        # variable the line's installer reads, so the commands land where the
        # agent was just installed and where the check below looks.
        $childCommand = "`$env:OPENDASH_INSTALL_DIR = $(& $quote $installDir); `$env:PIDASH_INSTALL_DIR = $(& $quote $installDir); `$env:CARGO_DIST_FORCE_INSTALL_DIR = $(& $quote $installDir); & ([scriptblock]::Create((Get-Content -Raw -LiteralPath $(& $quote $installerPath)))) -ArtifactDownloadUrl $(& $quote $artifactUrl)"
        $encoded = [Convert]::ToBase64String([System.Text.Encoding]::Unicode.GetBytes($childCommand))
        $shellExe = if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh.exe' } else { 'powershell.exe' }
        $shell = Join-Path $PSHOME $shellExe
        & $shell -NoProfile -EncodedCommand $encoded
        $installerExit = $LASTEXITCODE
    } finally {
        Remove-Item -Recurse -Force -LiteralPath $work -ErrorAction SilentlyContinue
    }
    if ($installerExit -ne 0) {
        Write-Host ''
        Write-Host "The $line installer failed (exit code $installerExit). See the error above."
        Write-Host "The Open Dash Agent for $releaseTag was added beside any version already installed;"
        Write-Host 'the runner itself may not be complete, and an existing install still uses the agent it had.'
        Write-Host 'Run this installer again to finish.'
        $global:LASTEXITCODE = $installerExit
        return
    }

    # The line's installer drops <line>.exe into .local\bin under the user's
    # home (install-path = "~/.local/bin" in dist-workspace.toml), or into the
    # directory the wrapper named when the user overrides it. If a future release
    # moves it, surface a clear error instead of silently continuing.
    $runnerBin = Join-Path $installDir "$line.exe"
    if (-not (Test-Path -PathType Leaf -LiteralPath $runnerBin)) {
        Write-Host ''
        Write-Host "$line.exe not found at $runnerBin after install."
        Write-Host "Run this installer again, then ``$line auth login``."
        $global:LASTEXITCODE = 1
        return
    }

    if ($takeover) {
        # One daemon per computer: the opendash install replaces the pidash
        # one. Config, sign-in and runners stay. pidash keeps running until
        # opendash.exe is in place, and is removed only once `opendash install`
        # has moved the service (rewriting it for opendash.exe and starting
        # it); if that fails, pidash and its service are started again.
        Write-Host ''
        Write-Host '==> Stopping the pidash daemon and moving the service to opendash...'
        # A native command's stderr must not end these steps early under
        # 'Stop' (Windows PowerShell 5.1 turns it into an error).
        $savedPreference = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            try { & $existingPidash stop 2>&1 | Out-Host } catch { }
            # Moved aside so `opendash install` sees an opendash-only install
            # and writes the task for opendash.exe (an opendash.exe with
            # pidash.exe beside it counts as the pidash line). A stopped,
            # or even running, exe can be renamed.
            $aside = Join-Path $installDir ".pidash.exe.takeover-$([guid]::NewGuid())"
            try {
                Move-Item -Force -LiteralPath $existingPidash -Destination $aside -ErrorAction Stop
            } catch {
                Write-Host "Could not move $existingPidash aside to hand the service to opendash: $_"
                try { & $existingPidash start 2>&1 | Out-Host } catch { }
                $global:LASTEXITCODE = 1
                return
            }
            & $runnerBin install
            if ($LASTEXITCODE -ne 0) {
                $moveExit = $LASTEXITCODE
                try {
                    Move-Item -Force -LiteralPath $aside -Destination $existingPidash -ErrorAction Stop
                } catch {
                    Write-Host "The service could not be moved to opendash, and pidash.exe could not be put back: move $aside back to $existingPidash, then run ``pidash install``."
                    $global:LASTEXITCODE = $moveExit
                    return
                }
                try { & $existingPidash install 2>&1 | Out-Host } catch { }
                try { & $existingPidash start 2>&1 | Out-Host } catch { }
                Write-Host 'opendash was installed beside pidash, but the service could not be moved to opendash; pidash was started again.'
                Write-Host 'Run this installer again, or `opendash install` to finish.'
                $global:LASTEXITCODE = $moveExit
                return
            }
        } finally {
            $ErrorActionPreference = $savedPreference
        }
        # Aside copies earlier takeovers could not delete while they ran.
        Get-ChildItem -LiteralPath $installDir -Force -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -like 'pidash.exe.old*' -or $_.Name -like '.pidash.exe.takeover-*' } |
            Remove-Item -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $aside) {
            Write-Warning "opendash now runs the service, but $aside could not be removed; delete it by hand once nothing runs it."
        }
        Remove-Item -Force -LiteralPath (Join-Path $env:LOCALAPPDATA 'pidash\pidash-receipt.json') -ErrorAction SilentlyContinue
    } else {
        # If an earlier release installed the legacy Pi Dash scheduled task,
        # stop and remove it and write/start the Open Dash task in one step.
        # No-op on a fresh machine or when only the Open Dash task exists.
        $savedPreference = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            try { & $runnerBin install --migrate-legacy } catch { }
            if ($LASTEXITCODE -ne 0) {
                Write-Warning "Could not migrate the legacy runner scheduled task; run ``$line install`` to finish."
                $global:LASTEXITCODE = 0
            }
        } finally {
            $ErrorActionPreference = $savedPreference
        }
    }

    # An older copy on PATH — typically the MSI's Program Files\pidash\bin,
    # which the MSI adds to the *system* PATH that Windows searches before
    # the user PATH cargo-dist just edited — would silently keep running in
    # new terminals, so name it and say how to remove it. Only copies on
    # PATH can shadow the new one (the MSI's PATH feature is optional), so
    # PATH is what we search. Checked before the PATH change below so
    # Get-Command still sees the pre-install PATH.
    $runnerFull = [System.IO.Path]::GetFullPath($runnerBin)
    $otherCopies = @(
        Get-Command "$line.exe", 'pidash.exe' -All -CommandType Application -ErrorAction SilentlyContinue |
            ForEach-Object { $_.Source }
    ) | Where-Object { $_ } |
        ForEach-Object { [System.IO.Path]::GetFullPath($_) } |
        Where-Object { $_ -ne $runnerFull -and [System.IO.Path]::GetDirectoryName($_) -ne [System.IO.Path]::GetDirectoryName($runnerFull) } |
        Sort-Object -Unique
    if ($otherCopies) {
        Write-Host ''
        Write-Host 'Warning: another copy of the runner is also installed:'
        foreach ($copy in $otherCopies) { Write-Host "  $copy" }
        Write-Host 'New terminals may run that copy instead of the one just installed.'
        Write-Host 'If it came from the MSI, remove it in Settings > Apps > Installed apps > pidash.'
    }

    # Make `pidash` work in this window straight away. cargo-dist only edits
    # the PATH stored in the registry, which windows that are already open —
    # including this one — don't pick up, so the documented next step
    # (`pidash runner add`) failed with "not recognized". Putting the install
    # dir first also beats an older copy for this window. Under `irm | iex`
    # this is the one deliberate change to the caller's session.
    # pidash-install-test:begin-session-path
    $installDirFull = [System.IO.Path]::GetFullPath($installDir)
    $installDirRoot = [System.IO.Path]::GetPathRoot($installDirFull)
    $installDirIsRoot = $installDirFull -eq $installDirRoot
    if (-not $installDirIsRoot) { $installDirFull = $installDirFull.TrimEnd('\') }
    $otherEntries = @($env:Path -split ';' | Where-Object {
        if ($installDirIsRoot) {
            $_ -and $_ -ne $installDirFull
        } else {
            $_ -and $_.TrimEnd('\') -ne $installDirFull
        }
    })
    $env:Path = (@($installDirFull) + $otherEntries) -join ';'
    # pidash-install-test:end-session-path

    Write-Host ''
    Write-Host '==> Starting authentication...'
    Write-Host ''

    # Headless detection: in non-interactive contexts (Windows scheduled
    # tasks, Packer/Ansible provisioners, MSI ExecuteSequence, CI on a
    # Windows runner without a desktop session) there's no one to approve
    # the device code. Skip the auto-launch and point at the headless
    # enrollment path instead.
    #
    # Unix's /dev/tty reattach trick has no Windows equivalent and isn't
    # needed: PowerShell child processes inherit the console host directly,
    # so even when our own stdin is the `irm | iex` pipe, `pidash auth
    # login` still reads keystrokes from the user's console.
    if ($takeover) {
        Write-Host ''
        Write-Host 'pidash has been replaced by opendash on this computer; your sign-in,'
        Write-Host 'settings and runners are kept. Scripts that call `pidash` must now call `opendash`.'
        $global:LASTEXITCODE = 0
        return
    }

    $serverUrl = if ($env:OPENDASH_URL) { $env:OPENDASH_URL } else { $env:PIDASH_URL }
    if (-not [Environment]::UserInteractive) {
        Write-Host 'No interactive console detected — skipping auto-auth.'
        if ($serverUrl) {
            Write-Host "Run ``$line auth login --no-browser --url $serverUrl``, approve the printed URL from"
            Write-Host "another browser, then run ``$line runner add --project <PROJECT>``."
        } else {
            Write-Host "Run ``$line auth login --no-browser``, approve the printed URL from"
            Write-Host "another browser, then run ``$line runner add --project <PROJECT>``."
            Write-Host '(Self-hosted Open Dash? Add `--url <YOUR-URL>` to the login command.)'
        }
        $global:LASTEXITCODE = 0
        return
    }

    if ($serverUrl) {
        & $runnerBin auth login --url $serverUrl
    } else {
        & $runnerBin auth login
    }
}

# Only a file invocation of *this* script may exit. Under `irm | iex`,
# $MyInvocation describes the caller — the prompt, or the caller's own
# provisioning script when iex runs inside one — so a bare
# `$MyInvocation.MyCommand.Path` check would exit someone else's script.
# Match on this file's own contents instead (the marker comment on the next
# line only exists in install.ps1); otherwise leave $LASTEXITCODE for the
# caller.
# pidash-install.ps1:self
if ($MyInvocation.MyCommand.CommandType -eq 'ExternalScript' -and
    $MyInvocation.MyCommand.ScriptContents -match 'pidash-install\.ps1:self') {
    exit $LASTEXITCODE
}
