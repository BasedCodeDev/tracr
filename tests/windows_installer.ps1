# Exercise the README bootstrap and real installer with fixture release downloads.
param([Parameter(Mandatory)][string]$Binary)
$ErrorActionPreference = 'Stop'
$binaryPath = (Resolve-Path -LiteralPath $Binary).Path
$repo = Split-Path $PSScriptRoot
$root = [IO.Directory]::CreateDirectory((Join-Path ([IO.Path]::GetTempPath()) ("tracr install " + [Guid]::NewGuid()))).FullName
$oldDir = $env:TRACR_INSTALL_DIR
$oldVersion = $env:TRACR_VERSION
$oldRuntime = $env:XDG_RUNTIME_DIR
$oldPath = $env:Path
$oldCodexHome = $env:CODEX_HOME
$oldSkill = $env:TRACR_INSTALL_SKILL
try {
    $env:TRACR_INSTALL_DIR = Join-Path $root 'bin with spaces'
    $env:TRACR_VERSION = $null
    $env:CODEX_HOME = Join-Path $root 'isolated codex'
    $env:TRACR_INSTALL_SKILL = '0'
    $skill = Join-Path $env:CODEX_HOME 'skills\tracr\SKILL.md'
    $downloads = [IO.Directory]::CreateDirectory((Join-Path $root 'release')).FullName
    $asset = 'tracr-windows-x86_64.exe'
    $destination = Join-Path $env:TRACR_INSTALL_DIR 'tracr.exe'
    $names = @($asset, 'LICENSE', 'THIRD_PARTY_NOTICES.txt')
    Copy-Item -LiteralPath $binaryPath -Destination (Join-Path $downloads $asset)
    foreach ($name in $names[1..2]) { [IO.File]::WriteAllText((Join-Path $downloads $name), "Test $name") }
    $fixtureSums = ($names | ForEach-Object { (Get-FileHash -LiteralPath (Join-Path $downloads $_)).Hash.ToLowerInvariant() + "  $_" }) -join [Environment]::NewLine
    $fixtureVersion = (& $binaryPath --version).Split(' ')[1]
    function Invoke-WebRequest([switch]$UseBasicParsing, [string]$Uri, [string]$OutFile, [int]$TimeoutSec) {
        if ($Uri -eq 'https://raw.githubusercontent.com/BasedCodeDev/tracr/main/install.ps1') {
            return @{ Content = [IO.File]::ReadAllText((Join-Path $repo 'install.ps1')) }
        }
        if (!$Uri.StartsWith("https://github.com/BasedCodeDev/tracr/releases/download/v$fixtureVersion/")) { throw "Unexpected release URL $Uri" }
        $name = $Uri.Split('/')[-1]
        if ($name -eq 'SHA256SUMS') { return @{ Content = $fixtureSums } }
        if ($name -eq $failDownload) { throw 'Simulated interrupted transfer' }
        [IO.File]::Copy((Join-Path $downloads $name), $OutFile)
    }
    $bootstrap = (Select-String -LiteralPath (Join-Path $repo 'README.md') -Pattern '^& \(\[scriptblock\]::Create').Line
    if (!$bootstrap) { throw 'README command missing' }
    $command = [scriptblock]::Create($bootstrap + ' -NoPathUpdate')
    Push-Location $root
    try {
        & $command
        if (Test-Path -LiteralPath $skill) { throw 'Skill opt-out failed' }
        $env:TRACR_INSTALL_SKILL = $null
        & $command
        if (![IO.File]::Exists($skill)) { throw 'Skill installation failed' }
        [IO.File]::WriteAllText($skill, 'local changes')
        & $command
        if ([IO.File]::ReadAllText($skill) -ne 'local changes') { throw 'Skill edits lost' }
        $env:TRACR_INSTALL_SKILL = '0'
        $digest = (Get-FileHash -LiteralPath $binaryPath).Hash
        if ((Get-FileHash -LiteralPath $destination).Hash -ne $digest) { throw 'First installation failed' }
        $fixture = Join-Path $repo 'tests/fixtures/sessions/catalog.json'
        $inventory = (& powershell.exe -NoProfile -Command "& tracr list --fixture '$fixture' --json") | ConvertFrom-Json
        if (!$inventory.complete -or $inventory.sessions.Count -lt 1) { throw 'Installed fixture inventory failed' }
        [IO.File]::WriteAllText($destination, 'previous installation')
        $before = (Get-FileHash -LiteralPath $destination).Hash
        foreach ($scenario in @('interrupted', 'corrupt', 'locked')) {
            $original = $fixtureSums
            $failDownload = if ($scenario -eq 'interrupted') { $asset }
            if ($scenario -eq 'corrupt') { $fixtureSums = $fixtureSums.Replace($digest.ToLowerInvariant(), ('0' * 64)) }
            if ($scenario -eq 'locked') { $handle = [IO.File]::Open($destination, 'Open', 'Read', 'Read') }
            $failed = $false
            try { & $command } catch { $failed = $true } finally { if ($handle) { $handle.Dispose(); $handle = $null } }
            $fixtureSums = $original
            if (!$failed -or (Get-FileHash -LiteralPath $destination).Hash -ne $before) { throw "Failed upgrade changed the prior installation ($scenario)" }
        }
        $sentinel = Join-Path $env:TRACR_INSTALL_DIR 'user-data'
        [IO.File]::WriteAllText($sentinel, 'preserved')
        & $command
        & $command
        if ((Get-FileHash -LiteralPath $destination).Hash -ne $digest -or [IO.File]::ReadAllText($sentinel) -ne 'preserved') {
            throw 'Update or repeat install failed'
        }
        $env:XDG_RUNTIME_DIR = Join-Path $root 'runtime'
        $hostProcess = Start-Process -FilePath $destination -ArgumentList '--terminal-host-internal' -WindowStyle Hidden -PassThru
        try {
            # Windows can deny replacement while the executable is mapped.
            try { & $command } catch {
                if ($_.Exception.Message -notlike 'Could not install *') { throw }
            }
            if ((& $destination --version) -ne "tracr $fixtureVersion") { throw 'Running-host upgrade damaged the installation' }
        } finally {
            if (!$hostProcess.WaitForExit(8000)) { throw 'Disposable terminal host failed to exit' }
            $hostProcess.Dispose()
        }
        & $command
        Write-Host 'Windows installer checks passed.'
    } finally { Pop-Location }
} finally {
    $env:TRACR_INSTALL_DIR = $oldDir
    $env:XDG_RUNTIME_DIR = $oldRuntime
    $env:TRACR_VERSION = $oldVersion
    $env:Path = $oldPath
    $env:CODEX_HOME = $oldCodexHome
    $env:TRACR_INSTALL_SKILL = $oldSkill
    $tempParent = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
    if ([IO.Path]::GetDirectoryName($root) -eq $tempParent -and [IO.Path]::GetFileName($root) -like 'tracr install *') {
        Remove-Item -Recurse -Force -LiteralPath $root
    }
}
