<#
.SYNOPSIS
  Packages existing Windows outputs. Does not build, install, or launch a GUI.
.EXAMPLE
  ./apps/desktop/scripts/package-release.ps1
#>
#requires -Version 7
param(
    [string]$BuildDir = "$PSScriptRoot/../src-tauri/target/release",
    [string]$OutputDir = '',
    [switch]$PortableOnly
)
. "$PSScriptRoot/package-common.ps1"
$BuildDir = [IO.Path]::GetFullPath($BuildDir)
if (-not $OutputDir) { $OutputDir = New-PackageScratch 'assets' }
$OutputDir = [IO.Path]::GetFullPath($OutputDir)
if (Test-Path -LiteralPath $OutputDir) {
    if (@(Get-ChildItem -LiteralPath $OutputDir -Force).Count) { throw "Output directory must be empty: $OutputDir" }
} else { New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null }

# Check generated notices without changing a source file during packaging.
& node "$PSScriptRoot/rust-notices.mjs" --check
if ($LASTEXITCODE -ne 0) { throw 'Rust notices are stale' }
& node "$PSScriptRoot/third-party-notices.mjs" --check
if ($LASTEXITCODE -ne 0) { throw 'Frontend notices are stale' }
$inventory = Get-PackageInventory $BuildDir
$version = $script:PackageVersion
$cargoText = Get-Content "$script:DesktopRoot/src-tauri/Cargo.toml" -Raw
$cargoVersion = [regex]::Match($cargoText, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
if ($version -ne $cargoVersion) { throw "Desktop package versions differ: $version and $cargoVersion" }
# Even a matching file version might contain an outdated comparison report.
& "$PSScriptRoot/self-test.ps1" -Exe $inventory["$($script:PackageConfig.mainBinaryName).exe"] -ExpectedVersion $version -ExpectedModelBuild (Get-ModelBuildId)
$base = "$($script:PackageConfig.mainBinaryName)_${version}_x64"
$stage = New-PackageScratch 'portable-stage'
# A failed installer check must not leave an apparent download in the
# release folder. Keep all candidate files together until every check passes.
$candidates = New-PackageScratch 'release-candidates'
foreach ($entry in $inventory.GetEnumerator()) {
    $dest = Join-Path $stage $entry.Key
    New-Item -ItemType Directory -Force -Path (Split-Path $dest -Parent) | Out-Null
    Copy-Item -LiteralPath $entry.Value -Destination $dest
}
$manifest = Get-ContentChecksums $inventory
[IO.File]::WriteAllText((Join-Path $stage 'CONTENTS-SHA256.txt'), $manifest)
[IO.File]::WriteAllText((Join-Path $candidates 'CONTENTS-SHA256.txt'), $manifest)
$zip = Join-Path $candidates "${base}_portable.zip"
Compress-Archive -Path "$stage/*" -DestinationPath $zip
& "$PSScriptRoot/verify-package.ps1" -PortableZip $zip -BuildDir $BuildDir

if (-not $PortableOnly) {
    # A prior product name or version may remain beside the current build.
    $installerBase = "$($script:PackageConfig.productName)_${version}_x64"
    $setup = Get-Item -LiteralPath "$BuildDir/bundle/nsis/$installerBase-setup.exe"
    $msi = Get-Item -LiteralPath "$BuildDir/bundle/msi/${installerBase}_en-US.msi"
    $setupFile = Join-Path $candidates "$base-setup.exe"
    $msiFile = Join-Path $candidates "${base}_en-US.msi"
    Copy-Item -LiteralPath $setup.FullName -Destination $setupFile
    Copy-Item -LiteralPath $msi.FullName -Destination $msiFile
    & "$PSScriptRoot/verify-package.ps1" -Setup $setupFile -Msi $msiFile -BuildDir $BuildDir
}
$lines = Get-ChildItem -LiteralPath $candidates -File | Sort-Object Name | ForEach-Object {
    "$((Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant())  $($_.Name)"
}
if (@(Get-ChildItem -LiteralPath $OutputDir -Force).Count) { throw "Output directory changed during packaging: $OutputDir" }
foreach ($file in Get-ChildItem -LiteralPath $candidates -File) {
    [IO.File]::Copy($file.FullName, (Join-Path $OutputDir $file.Name), $false)
}
[IO.File]::WriteAllText((Join-Path $OutputDir 'SHA256SUMS.txt'), ($lines -join "`n") + "`n")
Write-Host "Release assets: $OutputDir"
if ($env:GITHUB_ENV) { "ASSETS_DIR=$OutputDir" | Out-File -LiteralPath $env:GITHUB_ENV -Append -Encoding utf8 }
