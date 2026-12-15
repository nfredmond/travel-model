#requires -Version 7
<#
.SYNOPSIS
  Compare a freshly verified workspace report with the one embedded in the app.
  Only the run ID and platform line endings may differ.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$Fresh,
    [string]$Embedded = "$PSScriptRoot/../docs/parity-ledger.md"
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Read-ComparisonReport([string]$Path) {
    $file = (Resolve-Path -LiteralPath $Path).Path
    $lines = [IO.File]::ReadAllLines($file)
    $idPattern = '^Run ID: `([a-f0-9]{32})`\.$'
    if ($lines.Count -lt 12 -or $lines[0] -cne '# Parity ledger' -or
        $lines[2] -cnotmatch $idPattern) { throw "Missing verified run ID in $file" }
    $run = $Matches[1]
    if ($lines[6] -cnotmatch '^(\d+) comparisons recorded, (\d+) passed, 0 failed\.$' -or
        $Matches[1] -ne $Matches[2] -or [long]$Matches[1] -lt 1) { throw "Invalid comparison total in $file" }
    $count = [long]$Matches[1]
    $rows = 0
    foreach ($line in $lines) {
        if ($line.StartsWith('| ') -and -not $line.StartsWith('| Piece | Case | Criterion | ')) {
            $cells = $line.Split('|')
            if ($cells.Count -ne 11 -or $cells[8].Trim() -cne 'pass' -or $cells[5].Trim() -ne '0' -or
                $cells[4].Trim() -notmatch '^[1-9][0-9]*$') { throw "Invalid comparison row in $file at record $($rows + 1)" }
            $rows++
        }
    }
    if ($rows -ne $count) { throw "Expected $count comparisons in $file, found $rows" }
    return @{ Id = $run; Lines = $lines; Count = $count }
}

$actual = Read-ComparisonReport $Fresh
$expected = Read-ComparisonReport $Embedded
if ($actual.Id -ceq $expected.Id) { throw 'The fresh and embedded reports have the same run ID' }
if ($actual.Lines.Length -ne $expected.Lines.Length) { throw 'The fresh and embedded reports differ in length' }
for ($i = 0; $i -lt $actual.Lines.Length; $i++) {
    if ($i -ne 2 -and -not [String]::Equals($actual.Lines[$i], $expected.Lines[$i], [StringComparison]::Ordinal)) {
        throw "Fresh result differs from the embedded comparison report on line $($i + 1). Review the change and regenerate the report."
    }
}
Write-Host "$($actual.Count) comparisons match the report embedded in the desktop app."
