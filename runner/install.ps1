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
#   $env:PIDASH_URL = 'https://pidash.example.com'
#   irm https://github.com/The-AI-Republic/pi-dash/releases/download/opendash-v<version>/install.ps1 | iex
#
# The wrapper never picks a server itself. With PIDASH_URL it passes exactly
# that address to `pidash auth login --url`; without it, `pidash auth login`
# keeps a server this computer is already bound to, and otherwise says which
# one it is about to use. A computer bound to a different server is refused
# by `pidash auth login` (the wrapper never adds `--force`).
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
# Test seam: PIDASH_RELEASE_DOWNLOAD_URL overrides where releases are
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
    $archive = 'pidash-x86_64-pc-windows-msvc.zip'
    $pinned = @{
        'pidash-x86_64-pc-windows-msvc.zip' = '@PIDASH_SHA256:pidash-x86_64-pc-windows-msvc.zip@'
        'pidash-installer.ps1' = '@PIDASH_SHA256:pidash-installer.ps1@'
    }
    $releases = 'https://github.com/The-AI-Republic/pi-dash/releases/download'
    if ($env:PIDASH_RELEASE_DOWNLOAD_URL) { $releases = $env:PIDASH_RELEASE_DOWNLOAD_URL }
    $releaseUrl = "$($releases.TrimEnd('/', '\'))/$releaseTag"

    $fail = {
        param([string] $message)
        Write-Host ''
        Write-Host "Error: $message"
        Write-Host 'Nothing was installed and an existing pidash was left as it was.'
        $global:LASTEXITCODE = 1
    }

    if ($env:PIDASH_RELEASE_DOWNLOAD_URL) {
        $isHttps = $releases.StartsWith('https://', [System.StringComparison]::OrdinalIgnoreCase)
        $isLocal = [System.IO.Path]::IsPathRooted($releases) -and -not ($releases.StartsWith('\\') -or $releases.StartsWith('//'))
        if (-not ($isHttps -or $isLocal)) {
            & $fail "PIDASH_RELEASE_DOWNLOAD_URL must be an https URL or a local directory, not $releases."
            return
        }
    }

    if (($releaseTag -notlike 'opendash-v[0-9]*') -and ($releaseTag -notlike 'pidash-v[0-9]*')) {
        & $fail 'this install.ps1 is not from an Open Dash runner release. Use the install.ps1 attached to an opendash-v<version> release on GitHub.'
        return
    }

    $installDir = if ($env:PIDASH_INSTALL_DIR) { $env:PIDASH_INSTALL_DIR } elseif ($env:CARGO_DIST_FORCE_INSTALL_DIR) { $env:CARGO_DIST_FORCE_INSTALL_DIR } else { Join-Path $HOME '.local\bin' }
    $work = Join-Path ([System.IO.Path]::GetTempPath()) "pidash-install-$([guid]::NewGuid())"
    # Only what the new pidash verifies goes in here; cargo-dist's installer
    # is pointed at this directory.
    $releaseDir = Join-Path $work 'release'
    $unpacked = Join-Path $work 'unpacked'
    New-Item -ItemType Directory -Force -Path $releaseDir, $unpacked | Out-Null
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

        Write-Host "==> Downloading pidash $releaseTag ($archive)..."
        $installerPath = Join-Path $work 'pidash-installer.ps1'
        if (-not (& $download 'pidash-installer.ps1' $installerPath)) { & $fail 'the download failed.'; return }
        if (-not (& $matchesPin 'pidash-installer.ps1' $installerPath)) { return }
        $archivePath = Join-Path $releaseDir $archive
        if (-not (& $download $archive $archivePath)) { & $fail 'the download failed.'; return }
        if (-not (& $matchesPin $archive $archivePath)) { return }
        foreach ($name in 'release-manifest.json', 'release-manifest.json.sigstore.json') {
            if (-not (& $download $name (Join-Path $releaseDir $name))) { & $fail 'the download failed.'; return }
        }

        try {
            Expand-Archive -LiteralPath $archivePath -DestinationPath $unpacked
        } catch {
            & $fail "could not unpack ${archive}: $_"
            return
        }
        $newPidash = Join-Path $unpacked 'pidash.exe'
        if (-not (Test-Path -PathType Leaf -LiteralPath $newPidash)) {
            & $fail "$archive holds no pidash.exe."
            return
        }

        # The new pidash checks the signed manifest, the archive against it
        # and the Open Dash Agent payload, then installs the agent for the
        # pidash that will live in $installDir. The agent goes in beside any
        # version already there, so the pidash installed today keeps working
        # if anything after this fails.
        Write-Host ''
        Write-Host '==> Verifying the signed release and installing the Open Dash Agent...'
        try {
            & $newPidash engine install --from $releaseDir --install-dir $installDir
        } catch {
            Write-Host "  $_"
            $global:LASTEXITCODE = 1
        }
        if ($LASTEXITCODE -ne 0) {
            & $fail "pidash $releaseTag did not verify, or its Open Dash Agent could not be installed (see above)."
            return
        }

        # The cargo-dist installer ends every failure with `exit 1`. Run it in a
        # child PowerShell so that exit only ends the child: the user keeps their
        # window, sees the installer's own error text, and we read its exit code.
        # The child evaluates the script text the way `irm | iex` would, so
        # execution-policy handling and the installer's own policy check behave
        # the same as a direct iex. It installs from the verified local copy.
        Write-Host ''
        Write-Host '==> Installing pidash...'
        $artifactUrl = ([uri]($releaseDir + [System.IO.Path]::DirectorySeparatorChar)).AbsoluteUri
        $quote = { param([string] $s) "'" + $s.Replace("'", "''") + "'" }
        # The child is told the install directory explicitly, under both
        # variables cargo-dist's installer reads, so pidash.exe lands where
        # the agent was just installed and where the check below looks.
        $childCommand = "`$env:PIDASH_INSTALL_DIR = $(& $quote $installDir); `$env:CARGO_DIST_FORCE_INSTALL_DIR = $(& $quote $installDir); & ([scriptblock]::Create((Get-Content -Raw -LiteralPath $(& $quote $installerPath)))) -ArtifactDownloadUrl $(& $quote $artifactUrl)"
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
        Write-Host "The pidash installer failed (exit code $installerExit). See the error above."
        Write-Host "The Open Dash Agent for $releaseTag was added beside any version already installed;"
        Write-Host 'pidash itself was not replaced, and an existing pidash still uses the agent it had.'
        Write-Host 'Run this installer again to finish.'
        $global:LASTEXITCODE = $installerExit
        return
    }

    # cargo-dist drops pidash.exe into PowerShell's home directory under .local\bin
    # (install-path = "~/.local/bin" in dist-workspace.toml), or into the
    # directory the wrapper named when the user overrides it. If a future release
    # moves it, surface a clear error instead of silently continuing.
    $pidashBin = Join-Path $installDir 'pidash.exe'
    if (-not (Test-Path -PathType Leaf -LiteralPath $pidashBin)) {
        Write-Host ''
        Write-Host "pidash.exe not found at $pidashBin after install."
        Write-Host 'Run this installer again, then `pidash auth login`.'
        $global:LASTEXITCODE = 1
        return
    }

    # The `opendash` alias (design §5 P2): a real opendash.exe copy beside
    # pidash.exe (no .cmd shim — cmd.exe rewrites % ^ & | < > ! in arguments
    # agents pass), refreshed by `pidash update` on every update.
    try {
        Copy-Item -Force -LiteralPath $pidashBin -Destination (Join-Path $installDir 'opendash.exe')
    } catch {
        Write-Host ''
        Write-Host "Could not write opendash.exe next to $pidashBin"
        Write-Host "  $_"
        $global:LASTEXITCODE = 1
        return
    }

    # An older copy on PATH — typically the MSI's Program Files\pidash\bin,
    # which the MSI adds to the *system* PATH that Windows searches before
    # the user PATH cargo-dist just edited — would silently keep running in
    # new terminals, so name it and say how to remove it. Only copies on
    # PATH can shadow the new one (the MSI's PATH feature is optional), so
    # PATH is what we search. Checked before the PATH change below so
    # Get-Command still sees the pre-install PATH.
    $pidashFull = [System.IO.Path]::GetFullPath($pidashBin)
    $otherCopies = @(
        Get-Command pidash.exe -All -CommandType Application -ErrorAction SilentlyContinue |
            ForEach-Object { $_.Source }
    ) | Where-Object { $_ } |
        ForEach-Object { [System.IO.Path]::GetFullPath($_) } |
        Where-Object { $_ -ne $pidashFull } |
        Sort-Object -Unique
    if ($otherCopies) {
        Write-Host ''
        Write-Host 'Warning: another copy of pidash is also installed:'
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
    $serverUrl = $env:PIDASH_URL
    if (-not [Environment]::UserInteractive) {
        Write-Host 'No interactive console detected — skipping auto-auth.'
        if ($serverUrl) {
            Write-Host "Run ``pidash auth login --no-browser --url $serverUrl``, approve the printed URL from"
            Write-Host 'another browser, then run `pidash runner add --project <PROJECT>`.'
        } else {
            Write-Host 'Run `pidash auth login --no-browser`, approve the printed URL from'
            Write-Host 'another browser, then run `pidash runner add --project <PROJECT>`.'
            Write-Host '(Self-hosted Open Dash? Add `--url <YOUR-URL>` to the login command.)'
        }
        $global:LASTEXITCODE = 0
        return
    }

    if ($serverUrl) {
        & $pidashBin auth login --url $serverUrl
    } else {
        & $pidashBin auth login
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
