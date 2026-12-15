#requires -Version 7
<#
.SYNOPSIS
  Build the Windows app from locked dependencies and omit personal paths
  from the binary. Use -NoBundle for the app alone.
#>
param([switch]$NoBundle)
. "$PSScriptRoot/package-common.ps1"

$previous = $env:CARGO_ENCODED_RUSTFLAGS
Push-Location -LiteralPath $script:DesktopRoot
try {
    # The unit separator keeps a path containing spaces in one argument.
    $separator = [char]31
    $argsForRust = @()
    if ($previous) {
        $argsForRust += $previous.Split($separator)
    } elseif ($env:RUSTFLAGS) {
        $argsForRust += $env:RUSTFLAGS.Trim() -split '\s+'
    }
    $argsForRust += Get-ReleasePathFlags
    $env:CARGO_ENCODED_RUSTFLAGS = $argsForRust -join $separator
    $cli = @('build', '--ci')
    if ($NoBundle) { $cli += '--no-bundle' }
    & node node_modules/@tauri-apps/cli/tauri.js @cli -- --locked
    if ($LASTEXITCODE -ne 0) { throw "Tauri build failed ($LASTEXITCODE)" }
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'src-tauri/target' }
    $exe = Join-Path $target "release/$($script:PackageConfig.mainBinaryName).exe"
    Assert-ReleasePaths (Resolve-Path -LiteralPath $exe).Path
    Write-Host 'The app binary passed the local path check.'
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $previous
    Pop-Location
}
