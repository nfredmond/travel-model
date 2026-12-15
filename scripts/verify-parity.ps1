#requires -Version 7
<#
.SYNOPSIS
  Runs the locked workspace tests and verifies a new comparison ledger.
.DESCRIPTION
  Verification requires the pinned fixtures. A failing builder or test stops
  the run. By default the report stays beside that run's ledger. Use
  -BuildFixtures after python reference/setup.py to rebuild all fixtures.
  Jobs controls Cargo builds. Unless RUST_TEST_THREADS is set, run at most
  two tests together or one when Jobs is 1.
  MinimumFreeCommitMiB optionally waits for Windows to have this much
  available commit before each command starts. It cannot reserve memory.
.EXAMPLE
  pwsh -File scripts/verify-parity.ps1 -BuildFixtures -Report docs/parity-ledger.md
#>
[CmdletBinding()]
param(
    [switch] $BuildFixtures,
    [switch] $CheckEmbedded,
    [string] $Report,
    [ValidateRange(1, 256)] [int] $Jobs = 3,
    [ValidateRange(0, 2147483647)] [int] $MinimumFreeCommitMiB = 0
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$cpuNames = @('NPY_ENABLE_CPU_FEATURES','NPY_DISABLE_CPU_FEATURES','OPENBLAS_CORETYPE','OPENBLAS_NUM_THREADS')
$names = @('TM_PARITY_DIR','TM_PARITY_RUN_ID','CARGO_TARGET_DIR','PYTHONUTF8','PYTHONHASHSEED','RUST_TEST_THREADS') + $cpuNames
$saved = @{}
foreach ($name in $names) { $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }

function Invoke-Checked([string]$Program, [string[]]$Arguments) {
    if ($MinimumFreeCommitMiB) {
        $wait = [Diagnostics.Stopwatch]::StartNew()
        $announced = $false
        while ($true) {
            $memory = Get-CimInstance -ClassName Win32_OperatingSystem -Property FreeVirtualMemory
            if ($null -eq $memory.FreeVirtualMemory) { throw 'Windows did not report available commit.' }
            $available = [math]::Floor($memory.FreeVirtualMemory / 1024)
            if ($available -ge $MinimumFreeCommitMiB) { break }
            if ($wait.Elapsed.TotalHours -ge 2) { throw "Still only $available MiB available before $Program." }
            if (-not $announced) {
                Write-Host "Windows has $available MiB available. Waiting for $MinimumFreeCommitMiB MiB before $Program."
                $announced = $true
            }
            Start-Sleep -Seconds 5
        }
    }
    Write-Host "+ $Program $($Arguments -join ' ')"
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program failed with exit code $LASTEXITCODE" }
}

Push-Location -LiteralPath $root
try {
    Invoke-Checked 'python' @('-B', 'reference/test_setup.py', '-v')
    if (-not $BuildFixtures) { Invoke-Checked 'python' @('-B', 'reference/setup.py', '--check') }
    if ($BuildFixtures) {
        if ($env:PYTHONOPTIMIZE -and $env:PYTHONOPTIMIZE -ne '0') {
            throw 'Fixture checks require Python assertions. Unset PYTHONOPTIMIZE.'
        }
        Invoke-Checked 'python' @('-B', 'reference/setup.py', '--check-versions')
        if ($env:TM_FIXTURES -and [IO.Path]::GetFullPath($env:TM_FIXTURES) -ne (Join-Path $root 'fixtures')) {
            throw 'BuildFixtures requires the standard fixtures directory. Unset TM_FIXTURES first.'
        }
        $env:PYTHONUTF8 = '1'
        $aeq = Join-Path $root 'reference/.venvs/aequilibrae/Scripts/python.exe'
        $abm = Join-Path $root 'reference/upstream/activitysim/.venv/Scripts/python.exe'
        foreach ($python in @($aeq, $abm)) {
            if (-not (Test-Path -LiteralPath $python -PathType Leaf)) {
                throw "Missing $python. Run python reference/setup.py first."
            }
        }
        Invoke-Checked $aeq @('-B', '-m', 'unittest', 'discover', '-s', 'reference', '-p', 'test_audit_region.py', '-v')
        Invoke-Checked $aeq @('-B', 'reference/test_build_identity.py', '-v')
        # The AequilibraE builder includes all road extensions, A*, and transit.
        Invoke-Checked $aeq @('-B', 'reference/aequilibrae/build_fixtures.py', '--out', 'fixtures/sioux_falls')
        Invoke-Checked $aeq @('-B', 'reference/aequilibrae/build_distribution.py', '--out', 'fixtures/distribution')
        Invoke-Checked $aeq @('-B', 'reference/aequilibrae/build_path_files.py', '--out', 'fixtures/path_files')
        Invoke-Checked $aeq @('-B', 'reference/aequilibrae/build_ordered_subarea.py', '--out', 'fixtures/ordered_subarea')
        # The two reference wheels have different dispatch targets. Set these
        # only for ActivitySim's NumPy 2.2.6, before importing the first model.
        # Ties in the summary quantiles depend on the width of the argsort.
        $env:NPY_DISABLE_CPU_FEATURES = $null
        $env:NPY_ENABLE_CPU_FEATURES = 'SSSE3,SSE41,POPCNT,SSE42,AVX,F16C,FMA3,AVX2'
        $env:OPENBLAS_CORETYPE = 'Haswell'
        $env:OPENBLAS_NUM_THREADS = '1'
        Invoke-Checked $abm @('-B', '-m', 'unittest', 'discover', '-s', 'reference/activitysim', '-p', 'test_*.py', '-v')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_fixtures.py', '--out', 'fixtures/prototype_mtc')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_rng_fixtures.py', '--out', 'fixtures/rng')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_trace_fixtures.py', '--out', 'fixtures/prototype_mtc/trace')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_timetable_fixtures.py', '--out', 'fixtures/prototype_mtc/trace_tt', '--reference-trace', 'fixtures/prototype_mtc/trace')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_config_fixtures.py', '--out', 'fixtures/prototype_mtc/configs')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_eet_nl_fixtures.py', '--out', 'fixtures/prototype_mtc')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_text_fixtures.py', '--out', 'fixtures/text_columns')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_input_tours_fixtures.py', '--out', 'fixtures/input_tours')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_tour_od_fixtures.py', '--out', 'fixtures/tour_od')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_worker_fixtures.py', '--out', 'fixtures/worker_steps')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_summary_fixtures.py', '--out', 'fixtures/summary_tables')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_large_quantiles.py', '--out', 'fixtures/large_quantiles')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_summary_pipeline.py', '--out', 'fixtures/summary_pipeline', '--include-staged')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_lot_fixtures.py', '--out', 'fixtures/lot_choice')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_pnr_mode_fixtures.py', '--out', 'fixtures/pnr_mode')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_parking_fixtures.py', '--out', 'fixtures/parking_location')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_trip_timing_fixtures.py', '--out', 'fixtures/trip_timing')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_joint_combined_fixtures.py', '--out', 'fixtures/joint_combined')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_input_checker_fixtures.py', '--out', 'fixtures/input_checker')
        # The extended example uses sets of column and skim names.
        $env:PYTHONHASHSEED = '1'
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_disaggregate_fixtures.py', '--out', 'fixtures/disaggregate_accessibility')
        Invoke-Checked $abm @('-B', 'reference/activitysim/build_output_fixtures.py', '--out', 'fixtures/output_tables')
        Invoke-Checked $abm @('-B', 'reference/activitysim/export_trip_matrices.py', '--fixtures', 'fixtures/prototype_mtc')
        foreach ($name in $cpuNames) { [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process') }
    }

    if ($BuildFixtures) { Invoke-Checked 'python' @('-B', 'reference/setup.py', '--check') }
    $runId = [Guid]::NewGuid().ToString('N')
    $runRoot = Join-Path $root "target/parity-runs/$runId"
    $env:TM_PARITY_DIR = Join-Path $runRoot 'ledger'
    $env:TM_PARITY_RUN_ID = $runId
    if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $root 'target/parity-build' }
    New-Item -ItemType Directory -Path $env:TM_PARITY_DIR | Out-Null
    if (-not $Report) { $Report = Join-Path $runRoot 'report.md' }
    $Report = [IO.Path]::GetFullPath($Report)
    $embedded = Join-Path $root 'docs/parity-ledger.md'
    if ($CheckEmbedded -and $Report -eq $embedded) { throw 'Use a separate fresh report with -CheckEmbedded.' }
    Write-Host "Parity run $runId, ledger $env:TM_PARITY_DIR"
    # Cargo's job count alone does not limit concurrent full-population cases.
    if (-not $env:RUST_TEST_THREADS) { $env:RUST_TEST_THREADS = [string][Math]::Min(2, $Jobs) }
    Invoke-Checked 'cargo' @('test', '--workspace', '--locked', '--jobs', "$Jobs")
    Invoke-Checked 'cargo' @('run', '-p', 'tm-parity', '--bin', 'parity-report', '--locked', '--jobs', "$Jobs", '--', '--out', $Report)
    if (-not (Test-Path -LiteralPath $Report -PathType Leaf)) { throw "No report at $Report" }
    if ($CheckEmbedded) { & "$PSScriptRoot/compare-parity.ps1" -Fresh $Report -Embedded $embedded }
    Write-Host "Verified report $Report"
}
finally {
    foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process') }
    Pop-Location
}
