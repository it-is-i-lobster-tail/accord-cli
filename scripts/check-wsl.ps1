#requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[^-\s\x00-\x1f"][^\x00-\x1f"]{0,127}$')][string]$Distro,
    [Parameter(Mandatory)][ValidateSet('24.04','26.04')][string]$UbuntuVersion,
    [Parameter(Mandatory)][string]$EvidencePath,
    [string]$ManifestPath,
    [string]$GuestWindowsMount,
    [string]$TerminateDisposableDistro
)
$ErrorActionPreference = 'Stop'
$runId = [Guid]::NewGuid().ToString('N')
$restart = $PSBoundParameters.ContainsKey('TerminateDisposableDistro')
if ($restart -and $TerminateDisposableDistro -cne $Distro) { throw 'Termination confirmation must exactly match -Distro.' }
$evidence = [ordered]@{ format=1; distro=$Distro; ubuntu=$UbuntuVersion; started_utc=[DateTime]::UtcNow.ToString('o'); result='failed'; guest_restart='not_run' }
# Reserve a new file before running any guest operations.
$stream = [IO.File]::Open($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($EvidencePath),
    [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
$stage = 'host_preflight'
$fixture = $null
$guestStarted = $false

function Invoke-Wsl([string[]]$WslArguments) {
    # Read native bytes before decoding. Windows PowerShell otherwise uses its console code page,
    # while wsl.exe can emit UTF-16LE for listings and UTF-8 for Linux command output.
    $process = New-Object System.Diagnostics.Process
    $buffer = New-Object IO.MemoryStream
    try {
        $start = $process.StartInfo
        $start.FileName = $script:wsl
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        # Win32 argument quoting also works on .NET Framework, which lacks ArgumentList.
        $start.Arguments = (($WslArguments | ForEach-Object {
            '"' + (($_ -replace '(\\*)"', '$1$1\"') -replace '(\\+)$', '$1$1') + '"'
        }) -join ' ')
        [void]$process.Start()
        $stdout = $process.StandardOutput.BaseStream.CopyToAsync($buffer)
        $stderr = $process.StandardError.ReadToEndAsync()
        if (!$process.WaitForExit(300000)) { $process.Kill(); throw 'WSL command timed out.' }
        $stdout.GetAwaiter().GetResult() | Out-Null
        $stderr.GetAwaiter().GetResult() | Out-Null
        $bytes = $buffer.ToArray()
        $encoding = if ($bytes -contains 0) { [Text.Encoding]::Unicode } else { [Text.Encoding]::UTF8 }
        return @{ Code=$process.ExitCode; Text=$encoding.GetString($bytes).Trim().TrimStart([char]0xfeff) }
    } finally { $buffer.Dispose(); $process.Dispose() }
}
function Read-Wsl([string[]]$WslArguments) {
    $result = Invoke-Wsl $WslArguments
    if ($result.Code -ne 0 -or !$result.Text) { throw 'WSL probe failed.' }
    return $result.Text
}
function Get-DistroGeneration([string]$Name, [string[]]$Names, [string[]]$Rows) {
    $registered = @($Names | ForEach-Object { $_.Trim() } | Where-Object { $_ } | Sort-Object -Property Length -Descending)
    if ($registered -cnotcontains $Name) { throw 'Distro is not registered under its exact name.' }
    $generations = @(foreach ($row in $Rows) {
        $text = $row -replace '^\s*\*?\s*', ''
        foreach ($entry in $registered) {
            if ($text -cmatch ('^' + [Regex]::Escape($entry) + '\s+')) {
                if ($entry -ceq $Name -and $text.Substring($entry.Length) -cmatch '^\s+.+?\s+([12])\s*$') { [int]$Matches[1] }
                break
            }
        }
    })
    if ($generations.Count -ne 1) { throw 'Cannot identify one distro generation.' }
    return $generations[0]
}
function Test-DistroRunning {
    $result = Invoke-Wsl @('--list','--running','--quiet')
    if ($result.Code -ne 0) { throw 'Cannot inspect running distributions.' }
    return (@($result.Text -split '\r?\n' | ForEach-Object { $_.Trim() }) -ccontains $Distro)
}
function Confirm-InstalledPair($Report, $Manifest) {
    if ($Manifest.target -cne 'x86_64-unknown-linux-gnu') { throw 'Expected an amd64 Linux manifest.' }
    foreach ($tool in @('accord','accordd')) {
        $hash = $Manifest.binaries.$tool.sha256
        if ($hash -cnotmatch '^[0-9a-f]{64}$' -or $Report.$tool.sha256 -cne $hash -or
            $Report.$tool.version -cne $Manifest.version) { throw 'Installed pair differs from candidate.' }
    }
}
function Invoke-Guest([string]$Phase) {
    $guestArgs = $script:guestPrefix + @('/bin/sh', $script:guestScript, $Phase, $Distro, $UbuntuVersion, $runId, $script:guestFixture, $script:restartFlag)
    if ($GuestWindowsMount) { $guestArgs += $GuestWindowsMount }
    $result = Invoke-Wsl $guestArgs
    $report = $result.Text | ConvertFrom-Json
    if ($result.Code -ne 0 -or $report.ok -ne $true) {
        if ($report.stage -cmatch '^[a-z_]{1,60}$') { $script:stage = "$Phase/$($report.stage)" }
        throw 'Guest check failed.'
    }
    if ($script:manifest -and $Phase -in @('prepare','resume')) {
        $script:stage = "$Phase/verify_manifest"
        Confirm-InstalledPair $report $script:manifest
    }
    return $report
}
try {
    $script:manifest = $null
    if ($PSBoundParameters.ContainsKey('ManifestPath')) {
        $stage = 'manifest'
        $script:manifest = Get-Content -LiteralPath $ManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        if (!$script:manifest -or $script:manifest.target -cne 'x86_64-unknown-linux-gnu') { throw 'Invalid manifest.' }
        $evidence.manifest_sha256 = (Get-FileHash -LiteralPath $ManifestPath -Algorithm SHA256).Hash.ToLowerInvariant()
        $stage = 'host_preflight'
    }
    if ([Environment]::OSVersion.Platform -ne 'Win32NT') { throw 'Windows host required.' }
    $os = Get-CimInstance Win32_OperatingSystem
    $processors = @(Get-CimInstance Win32_Processor)
    if ($os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 22000 -or $os.Caption -notmatch 'Windows 11' -or
        !$processors.Count -or @($processors | Where-Object { $_.Architecture -ne 9 }).Count) { throw 'Windows 11 x86-64 required.' }
    $evidence.windows_host = 'Windows 11'; $evidence.windows_build = [string]$os.BuildNumber; $evidence.host_arch = 'amd64'
    $nativeSystem = if ([Environment]::Is64BitProcess) { 'System32' } else { 'Sysnative' }
    $script:wsl = Join-Path (Join-Path $env:SystemRoot $nativeSystem) 'wsl.exe'
    if (![IO.File]::Exists($script:wsl)) { throw 'Windows WSL launcher required.' }
    $stage = 'wsl_version'
    $versionText = Read-Wsl @('--version')
    if (($versionText -split '\r?\n')[0] -notmatch '(\d+\.\d+(?:\.\d+){0,2})') { throw 'Missing WSL version.' }
    $evidence.wsl_version = $Matches[1]
    $stage = 'wsl_generation'
    $rows = (Read-Wsl @('--list','--verbose')) -split '\r?\n'
    $names = (Read-Wsl @('--list','--quiet')) -split '\r?\n'
    if ((Get-DistroGeneration $Distro $names $rows) -ne 2) { throw 'Exact named WSL 2 guest required.' }
    $evidence.wsl_generation = 2
    $stage = 'fixture_paths'
    $fixture = Join-Path ([IO.Path]::GetTempPath()) "accord-wsl-$runId"
    New-Item -ItemType Directory -Path $fixture -ErrorAction Stop | Out-Null
    [IO.File]::WriteAllText((Join-Path $fixture '.rehearsal'), $runId)
    $script:guestPrefix = @('--distribution', $Distro, '--cd', '/', '--exec')
    $script:guestFixture = Read-Wsl ($script:guestPrefix + @('/usr/bin/wslpath', '-a', '-u', $fixture))
    # Stage an LF-only copy so a Windows checkout with core.autocrlf also runs.
    $nativeScript = Join-Path $fixture 'check-wsl.sh'
    $source = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'check-wsl.sh')).Replace("`r`n", "`n")
    [IO.File]::WriteAllText($nativeScript, $source, (New-Object Text.UTF8Encoding($false)))
    $script:guestScript = "$($script:guestFixture)/check-wsl.sh"
    $script:restartFlag = if ($restart) { 'yes' } else { 'no' }
    $stage = 'prepare'; $guestStarted = $true
    $evidence.smoke = Invoke-Guest 'prepare'
    if ($restart) {
        $stage = 'terminate_disposable_guest'
        $null = Invoke-Guest 'authorize'
        if (!(Test-DistroRunning)) { throw 'Guest must be running before the restart check.' }
        $terminated = Invoke-Wsl @('--terminate', $Distro)
        if ($terminated.Code -ne 0) { throw 'Named guest termination failed.' }
        $limit = [DateTime]::UtcNow.AddSeconds(30)
        while ((Test-DistroRunning) -and [DateTime]::UtcNow -lt $limit) { Start-Sleep -Milliseconds 200 }
        if (Test-DistroRunning) { throw 'Named guest did not stop.' }
        $stage = 'restart_named_guest'
        $evidence.resumed = Invoke-Guest 'resume'
        if (!(Test-DistroRunning)) { throw 'Named guest did not restart.' }
        $evidence.guest_restart = 'passed'
    }
    $evidence.result = 'passed'
} catch {
    $evidence.failed_stage = $stage
} finally {
    if ($guestStarted) {
        try { $null = Invoke-Guest 'cleanup' } catch { $evidence.cleanup = 'failed'; $evidence.result = 'failed' }
    }
    if ($fixture -and (Test-Path -LiteralPath (Join-Path $fixture '.rehearsal') -PathType Leaf)) {
        try {
            if ([IO.File]::ReadAllText((Join-Path $fixture '.rehearsal')) -ceq $runId) { Remove-Item -LiteralPath $fixture -Recurse -Force }
        } catch { $evidence.cleanup = 'failed'; $evidence.result = 'failed' }
    }
    $evidence.finished_utc = [DateTime]::UtcNow.ToString('o')
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes(($evidence | ConvertTo-Json -Depth 8) + "`n")
        $stream.Write($bytes, 0, $bytes.Length)
    } finally { $stream.Dispose() }
}
if ($evidence.result -ne 'passed') { throw 'WSL acceptance failed. See the stage in the evidence file.' }
Write-Output "WSL smoke passed. Named guest restart: $($evidence.guest_restart)."
