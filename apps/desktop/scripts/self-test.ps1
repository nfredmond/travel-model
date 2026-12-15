<#
.SYNOPSIS
  Runs `travel-model.exe --self-test` and checks its exit code and output.

.DESCRIPTION
  A release build is a Windows GUI-subsystem program, so it has no console of
  its own and PowerShell does not wait for it when it is called directly.
  Piping its standard output (here into Out-String) makes PowerShell wait for
  the process to exit, collect what it wrote, and set $LASTEXITCODE.

  Used by .github/workflows/ci.yml and release.yml, and runnable locally.

.EXAMPLE
  pwsh -File apps/desktop/scripts/self-test.ps1 -Exe apps/desktop/src-tauri/target/release/travel-model.exe
#>
param(
    [Parameter(Mandatory)] [string]$Exe,
    [string]$ExpectedName = '',
    [string]$ExpectedVersion = '',
    [string]$ExpectedModelBuild = '',
    [string]$Ledger = "$PSScriptRoot/../../../docs/parity-ledger.md"
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$config = Get-Content -LiteralPath "$PSScriptRoot/../src-tauri/tauri.conf.json" -Raw | ConvertFrom-Json
if (-not $ExpectedName) { $ExpectedName = $config.productName }
if (-not $ExpectedVersion) {
    $ExpectedVersion = (Get-Content -LiteralPath "$PSScriptRoot/../package.json" -Raw | ConvertFrom-Json).version
}

if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    throw "self-test: no file at $Exe"
}

$output = & $Exe --self-test | Out-String
$code = $LASTEXITCODE
Write-Host "self-test exit code: $code"
Write-Host "self-test output: $($output.Trim())"

if ($code -ne 0) {
    throw "self-test: expected exit code 0, got $code"
}
$lines = @($output.Trim() -split "`r?`n" | Where-Object { $_ -ne '' })
if ($lines.Count -ne 1) {
    throw "self-test: expected one line of output, got $($lines.Count)"
}
$report = $lines[0] | ConvertFrom-Json
if ($report.name -cne $ExpectedName) {
    throw "self-test: expected name '$ExpectedName', got '$($report.name)'"
}
if ([string]::IsNullOrWhiteSpace($report.version)) {
    throw 'self-test: version is missing'
}
if ($ExpectedVersion -and $report.version -ne $ExpectedVersion) {
    throw "self-test: expected version $ExpectedVersion, got $($report.version)"
}
if ($report.identifier -cne $config.identifier) {
    throw "self-test: expected identifier $($config.identifier), got $($report.identifier)"
}
if ($report.model_build -cnotmatch '^[a-f0-9]{32}$') { throw 'self-test: invalid model build identity' }
if ($ExpectedModelBuild -and $report.model_build -cne $ExpectedModelBuild) {
    throw "self-test: engine build differs from the current sources. Expected $ExpectedModelBuild, got $($report.model_build)"
}
if (-not $report.ledger_embedded) { throw 'self-test: no embedded comparison report' }
$hash = (Get-FileHash -LiteralPath $Ledger -Algorithm SHA256).Hash
if ($report.ledger_sha256 -ne $hash) { throw 'self-test: embedded comparison report differs from the source file' }
$summary = @(Select-String -LiteralPath $Ledger -Pattern '^(\d+) comparisons recorded, (\d+) passed, 0 failed\.$')
if ($summary.Count -ne 1) { throw 'self-test: missing or failed comparison total' }
$totals = $summary[0].Matches[0].Groups
if ($totals[1].Value -ne $totals[2].Value -or [long]$totals[1].Value -lt 1 -or
    $report.ledger_comparisons -ne [long]$totals[1].Value) {
    throw "self-test: the app read $($report.ledger_comparisons) rows but expected $($totals[1].Value) passing rows"
}
Write-Host "self-test passed: $($report.name) $($report.version), $($report.ledger_comparisons) comparisons"
