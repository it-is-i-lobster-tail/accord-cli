# Pure WSL list parsing fixtures. This script never runs wsl.exe.
#requires -Version 5.1
$ErrorActionPreference = 'Stop'
$path = Join-Path (Split-Path -Parent $PSScriptRoot) 'check-wsl.ps1'
$tokens = $null
$parseErrors = $null
$tree = [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count) { throw ($parseErrors -join "`n") }
$parser = $tree.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq 'Get-DistroGeneration'
}, $false)
if (!$parser) { throw 'Missing Get-DistroGeneration.' }
. ([ScriptBlock]::Create($parser.Extent.Text))

function Expect-Refusal([scriptblock]$Call, [string]$Message) {
    try { $null = & $Call } catch { return }
    throw $Message
}

$names = @('Ubuntu', 'Ubuntu LTS', 'Ubuntu  QA')
$rows = @(
    '  NAME                      STATE               VERSION',
    '  Ubuntu LTS                Wird ausgefuehrt    2',
    '* Ubuntu                    Stopped             1',
    "  Ubuntu  QA`tRunning`t2"
)
if ((Get-DistroGeneration -Name 'Ubuntu' -Names $names -Rows $rows) -ne 1) {
    throw 'A prefix must not turn a WSL 1 distro into WSL 2.'
}
foreach ($name in @('Ubuntu LTS', 'Ubuntu  QA')) {
    if ((Get-DistroGeneration -Name $name -Names $names -Rows $rows) -ne 2) {
        throw 'A name with spaces must match its own row.'
    }
}
Expect-Refusal { Get-DistroGeneration -Name 'ubuntu' -Names $names -Rows $rows } 'Accepted wrong case.'
Expect-Refusal {
    Get-DistroGeneration -Name 'Ubuntu' -Names $names -Rows @('Ubuntu LTS        Running        2')
} 'Accepted another distribution when the selected name was absent.'
Expect-Refusal {
    Get-DistroGeneration -Name 'Ubuntu' -Names $names -Rows ($rows + 'Ubuntu    Running    2')
} 'Accepted duplicate records for the same distribution.'
Expect-Refusal {
    Get-DistroGeneration -Name 'Ubuntu' -Names $names -Rows @('Ubuntu    Running    3')
} 'Accepted a generation outside 1 or 2.'
Write-Output 'WSL host list parser fixtures passed.'

$pairCheck = $tree.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq 'Confirm-InstalledPair'
}, $false)
. ([ScriptBlock]::Create($pairCheck.Extent.Text))
$candidate = @{ target='x86_64-unknown-linux-gnu'; version='0.1.0'; binaries=@{
    accord=@{sha256='a' * 64}; accordd=@{sha256='d' * 64}
} }
$guest = @{ accord=@{sha256='a' * 64; version='0.1.0'}; accordd=@{sha256='d' * 64; version='0.1.0'} }
Confirm-InstalledPair $guest $candidate
$guest.accordd.sha256 = 'b' * 64
Expect-Refusal { Confirm-InstalledPair $guest $candidate } 'Accepted the wrong daemon digest.'
$guest.accordd.sha256 = 'd' * 64
$guest.accord.version = '0.0.1'
Expect-Refusal { Confirm-InstalledPair $guest $candidate } 'Accepted the wrong CLI version.'
$guest.accord.version = '0.1.0'
$candidate.target = 'aarch64-unknown-linux-gnu'
Expect-Refusal { Confirm-InstalledPair $guest $candidate } 'Accepted the wrong architecture.'
Write-Output 'WSL candidate digest fixtures passed.'

if ([Environment]::OSVersion.Platform -ne 'Win32NT') {
    $directory = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString('N'))
    [IO.Directory]::CreateDirectory($directory) | Out-Null
    try {
        $evidence = Join-Path $directory 'evidence [literal] path.json'
        Expect-Refusal {
            & $path -Distro 'Ubuntu QA' -UbuntuVersion '24.04' -EvidencePath $evidence
        } 'Accepted a non-Windows host.'
        $report = Get-Content -Raw -LiteralPath $evidence | ConvertFrom-Json
        if ($report.result -cne 'failed' -or $report.failed_stage -cne 'host_preflight' -or
            $report.guest_restart -cne 'not_run' -or $report.distro -cne 'Ubuntu QA') {
            throw 'The failed host preflight did not produce the expected evidence.'
        }
        $before = (Get-FileHash -LiteralPath $evidence).Hash
        Expect-Refusal {
            & $path -Distro 'Ubuntu LTS' -UbuntuVersion '26.04' -EvidencePath $evidence
        } 'Accepted an existing evidence path.'
        if ((Get-FileHash -LiteralPath $evidence).Hash -cne $before) {
            throw 'The pre-existing evidence file was modified.'
        }
        $restartEvidence = Join-Path $directory 'unconfirmed restart.json'
        Expect-Refusal {
            & $path -Distro 'Ubuntu' -UbuntuVersion '24.04' -EvidencePath $restartEvidence -TerminateDisposableDistro 'Ubuntu LTS'
        } 'Accepted inexact termination confirmation.'
        if (Test-Path -LiteralPath $restartEvidence) {
            throw 'Inexact termination confirmation should fail before reserving evidence.'
        }
    } finally {
        Remove-Item -LiteralPath $directory -Recurse -Force
    }
    Write-Output 'WSL host guards preserved evidence and refused an unconfirmed restart.'
}
