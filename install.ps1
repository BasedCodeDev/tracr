# Install the Windows preview from GitHub Releases. Works in Windows PowerShell 5.1.
param([string]$ReleaseDirectory, [switch]$NoPathUpdate)

& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $version = if ($env:TRACR_VERSION) { $env:TRACR_VERSION } else { 'v0.8.1' }
    if ($version -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+$') { throw 'Expected TRACR_VERSION in vMAJOR.MINOR.PATCH form.' }

    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    if ($arch -ne 'AMD64') { throw 'This Windows build requires x64 Windows.' }
    $asset = 'tracr-windows-x86_64.exe'
    $installDir = if ($env:TRACR_INSTALL_DIR) { $env:TRACR_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\tracr' }
    if ($installDir -notmatch '^(?:[A-Za-z]:[\\/]|\\\\[^\\]+\\[^\\]+)') { throw 'TRACR_INSTALL_DIR must be an absolute path.' }
    $installDir = [IO.Path]::GetFullPath($installDir)
    $null = [IO.Directory]::CreateDirectory($installDir)
    $stage = Join-Path $installDir ('.tracr-install-' + [Guid]::NewGuid().ToString('N'))
    $null = [IO.Directory]::CreateDirectory($stage)
    $base = "https://github.com/BasedCodeDev/tracr/releases/download/$version"
    try {
        if ($ReleaseDirectory) {
            $sums = [IO.File]::ReadAllText((Join-Path $ReleaseDirectory 'SHA256SUMS'))
        } else {
            $sums = (Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS" -TimeoutSec 120).Content
        }
        if ($sums -is [byte[]]) { $sums = [Text.Encoding]::ASCII.GetString($sums) }
        foreach ($name in @($asset, 'LICENSE', 'THIRD_PARTY_NOTICES.txt')) {
            $pattern = '(?m)^([0-9a-f]{64})  ' + [Regex]::Escape($name) + '\r?$'
            $entries = [Regex]::Matches($sums, $pattern)
            if ($entries.Count -ne 1) { throw "Expected one SHA-256 checksum for $name." }
            $file = Join-Path $stage $name
            if ($ReleaseDirectory) {
                [IO.File]::Copy((Join-Path $ReleaseDirectory $name), $file)
            } else {
                Invoke-WebRequest -UseBasicParsing -Uri "$base/$name" -OutFile $file -TimeoutSec 120
            }
            if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $entries[0].Groups[1].Value) {
                throw "Checksum mismatch for $name."
            }
        }
        $binary = Join-Path $stage $asset
        $actual = & $binary --version
        if ($LASTEXITCODE -ne 0 -or $actual -cne ('tracr ' + $version.Substring(1))) { throw 'Downloaded binary failed its version check.' }
        foreach ($name in @('LICENSE', 'THIRD_PARTY_NOTICES.txt')) {
            [IO.File]::Copy((Join-Path $stage $name), (Join-Path $installDir $name), $true)
        }
        $destination = Join-Path $installDir 'tracr.exe'
        try {
            if ([IO.File]::Exists($destination)) {
                [IO.File]::Replace($binary, $destination, (Join-Path $stage 'previous.exe'))
            } else {
                [IO.File]::Move($binary, $destination)
            }
        } catch {
            throw "Could not install $destination. Close Tracr windows and hosted sessions, then rerun the command. $($_.Exception.Message)"
        }
    } finally {
        # Only remove the files in this invocation's private staging directory.
        foreach ($name in @($asset, 'previous.exe', 'LICENSE', 'THIRD_PARTY_NOTICES.txt')) {
            [IO.File]::Delete((Join-Path $stage $name))
        }
        [IO.Directory]::Delete($stage)
    }
    if ($env:TRACR_INSTALL_SKILL -ne '0') {
        if ((& $destination --help) -match '^\s+skill\s') {
            & $destination skill install
            if ($LASTEXITCODE -ne 0) {
                Write-Warning 'Tracr installed. Skill installation failed. Check tracr skill status.'
            }
        } else {
            Write-Host 'This release does not bundle the Codex skill.'
        }
    }
    if (!$NoPathUpdate) {
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        if (($userPath -split ';') -notcontains $installDir) {
            $updated = (@($userPath, $installDir) | Where-Object { $_ }) -join ';'
            [Environment]::SetEnvironmentVariable('Path', $updated, 'User')
        }
    }
    if (($env:Path -split ';') -notcontains $installDir) { $env:Path += ";$installDir" }
    Write-Host "Installed $actual to $destination. Run: tracr ."
}
