# Negative controls use copies under target/review-packaging. No build or install.
#requires -Version 7
param([string]$BuildDir = "$PSScriptRoot/../src-tauri/target/release")
. "$PSScriptRoot/package-common.ps1"
$inventory = Get-PackageInventory ([IO.Path]::GetFullPath($BuildDir))
$baseline = New-PackageScratch 'controls-baseline'
foreach ($entry in $inventory.GetEnumerator()) {
    $dest = Join-Path $baseline $entry.Key
    New-Item -ItemType Directory -Force -Path (Split-Path $dest -Parent) | Out-Null
    Copy-Item -LiteralPath $entry.Value -Destination $dest
}
[IO.File]::WriteAllText((Join-Path $baseline 'CONTENTS-SHA256.txt'), (Get-ContentChecksums $inventory))
Assert-PackageContents $baseline $inventory -Portable

$probe = Join-Path (New-PackageScratch 'path-check') 'diagnostic.bin'
[IO.File]::WriteAllText($probe, 'travel-model/crates/tm-run/src/lib.rs')
Assert-ReleasePaths $probe
foreach ($test in @(
    @{ Path = "$script:RepoRoot\crates\tm-run"; Encoding = [Text.Encoding]::UTF8 }
    @{ Path = "$script:RepoRoot\apps".Replace('\','/'); Encoding = [Text.Encoding]::Unicode }
)) {
    # Include an odd byte offset, as in an executable's string data.
    [IO.File]::WriteAllBytes($probe, [byte[]]@(1) + $test.Encoding.GetBytes($test.Path))
    $failure = $null
    try { Assert-ReleasePaths $probe } catch { $failure = $_.Exception.Message }
    if ($failure -notlike 'Executable contains a local build path.*') { throw 'Local path control failed' }
    Write-Host "KILLED: local path in $($test.Encoding.WebName)"
}

function Invoke-Control([string]$Name, [scriptblock]$Mutation, [string]$Expected = '') {
    $copy = New-PackageScratch 'control'
    Copy-Item -Path "$baseline/*" -Destination $copy -Recurse
    & $Mutation $copy
    $failure = $null
    try { Assert-PackageContents $copy $inventory -Portable } catch { $failure = $_.Exception.Message }
    if (-not $Expected) {
        if ($failure) { throw "No-op failed: $failure" }
        Write-Host "SURVIVED: $Name"
    } else {
        if (-not $failure -or -not $failure.Contains($Expected)) { throw "Wrong result for ${Name}: $failure; expected $Expected" }
        Write-Host "KILLED: $Name => $failure"
    }
}

# Run the no-op first. An empty directory changes no shipped file bytes.
Invoke-Control 'no-op empty directory' { param($d) New-Item -ItemType Directory -Path "$d/empty" | Out-Null }
Invoke-Control 'missing first-run guide' { param($d) Rename-Item -LiteralPath "$d/START-HERE.txt" -NewName 'guide.removed' } 'Package is missing START-HERE.txt'
Invoke-Control 'missing model pack' { param($d) Rename-Item -LiteralPath "$d/packs/mtc-tm1/pack.json" -NewName 'pack.json.removed' } 'Package is missing packs/mtc-tm1/pack.json'
$option = @($inventory.Keys | Where-Object { $_ -like 'packs/mtc-tm1/options/*/*.csv' })[0]
if (-not $option) { throw 'No pack option CSV for negative control' }
Invoke-Control 'changed option bytes' { param($d) [IO.File]::AppendAllText((Join-Path $d $option), "`n# negative control") } "Package bytes differ: $option"
Invoke-Control 'missing option license' { param($d) Rename-Item -LiteralPath "$d/packs/mtc-tm1/options/vehicles/LICENSE.txt" -NewName 'LICENSE.txt.removed' } 'Package is missing packs/mtc-tm1/options/vehicles/LICENSE.txt'
Invoke-Control 'missing frontend notice' { param($d) Rename-Item -LiteralPath "$d/licenses/MapLibre-GL-JS-and-npm-dependencies.txt" -NewName 'frontend.removed' } 'Package is missing licenses/MapLibre-GL-JS-and-npm-dependencies.txt'
Invoke-Control 'changed Rust notices' { param($d) [IO.File]::AppendAllText("$d/licenses/Rust-crates.txt", 'negative control') } 'Package bytes differ: licenses/Rust-crates.txt'
Invoke-Control 'changed binary' { param($d) [IO.File]::AppendAllText("$d/travel-model.exe", 'negative control') } 'Package bytes differ: travel-model.exe'
Invoke-Control 'extra pack file' { param($d) [IO.File]::WriteAllText("$d/packs/mtc-tm1/extra.csv", 'negative control') } 'Unexpected package file: packs/mtc-tm1/extra.csv'
Invoke-Control 'changed content manifest' { param($d) [IO.File]::AppendAllText("$d/CONTENTS-SHA256.txt", 'negative control') } 'Portable content checksum manifest differs'

$savedConfig = $script:PackageConfig
try {
    $script:PackageConfig = $savedConfig | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $script:PackageConfig.bundle.resources | Add-Member -NotePropertyName '../../../licenses/MapLibre-GL-JS-and-npm-dependencies.txt' -NotePropertyValue 'frontend-duplicate.txt'
    $failure = $null
    try { Get-PackageInventory ([IO.Path]::GetFullPath($BuildDir)) | Out-Null } catch { $failure = $_.Exception.Message }
    if ($failure -notlike 'Duplicate installer source for frontend-duplicate.txt and licenses/MapLibre-GL-JS-and-npm-dependencies.txt') {
        throw "Duplicate source control failed: $failure"
    }
    Write-Host "KILLED: duplicate installer source => $failure"
    $script:PackageConfig = $savedConfig | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $script:PackageConfig.bundle.resources.PSObject.Properties.Remove('../../../licenses/')
    $failure = $null
    try { Get-PackageInventory ([IO.Path]::GetFullPath($BuildDir)) | Out-Null } catch { $failure = $_.Exception.Message }
    if (-not $failure -or -not $failure.Contains('Required package resource is not mapped: licenses/Rust-crates.txt')) { throw "Resource-map control failed: $failure" }
    Write-Host "KILLED: missing licenses resource map => $failure"
} finally { $script:PackageConfig = $savedConfig }
$identity = (Get-Item -LiteralPath $inventory["$($script:PackageConfig.mainBinaryName).exe"]).VersionInfo
foreach ($field in 'ProductName', 'CompanyName', 'ProductVersion') {
    $copy = $identity | Select-Object ProductName, CompanyName, ProductVersion
    $copy.$field = 'Altered'
    $failure = $null
    try { Assert-AppMetadata $copy } catch { $failure = $_.Exception.Message }
    if ($failure -notlike 'Wrong executable *: Altered') { throw "Metadata control failed for $field" }
    Write-Host "KILLED: changed $field => $failure"
}
# Model the Windows Installer metadata independently of the file contents.
$msi = @{
    ProductName = $script:PackageConfig.productName
    ProductVersion = $script:PackageVersion
    Manufacturer = $script:PackageConfig.bundle.publisher
    UpgradeCode = $script:PackageConfig.bundle.windows.wix.upgradeCode
    ALLUSERS = '1'
}
$id = $script:PackageConfig.identifier
Assert-MsiIdentity $msi 'x64;0' @($id)
foreach ($case in @(
    @{ Field = 'ProductName'; Change = 'Wrong'; Expect = 'Wrong MSI product name' }
    @{ Field = 'ProductVersion'; Change = '90.0.0'; Expect = 'Wrong MSI product version' }
    @{ Field = 'Manufacturer'; Change = 'Other'; Expect = 'Wrong MSI publisher' }
    @{ Field = 'UpgradeCode'; Change = [guid]::Empty; Expect = 'Wrong MSI upgrade code' }
    @{ Field = 'ALLUSERS'; Change = '2'; Expect = 'per-machine MSI' }
    @{ Field = 'platform'; Change = 'Arm64;0'; Expect = 'Wrong MSI architecture' }
    @{ Field = 'shortcut'; Change = @(); Expect = 'MSI Start menu app ID' }
    @{ Field = 'shortcut'; Change = @($id, $id); Expect = 'MSI Start menu app ID' }
    @{ Field = 'shortcut'; Change = @("$id.new"); Expect = 'MSI Start menu app ID' }
)) {
    $properties = $msi.Clone()
    $platform = 'x64;0'
    $ids = @($id)
    switch ($case.Field) {
        'platform' { $platform = $case.Change }
        'shortcut' { $ids = $case.Change }
        default { $properties[$case.Field] = $case.Change }
    }
    $failure = $null
    try { Assert-MsiIdentity $properties $platform $ids } catch { $failure = $_.Exception.Message }
    if (-not $failure -or -not $failure.Contains($case.Expect)) { throw "MSI metadata control failed for $($case.Field): $failure" }
    Write-Host "KILLED: changed MSI $($case.Field) => $failure"
}
# Tiny independent binary fixtures exercise the format rule in both directions.
$reference = Join-Path (New-PackageScratch 'marker-reference') 'travel-model.exe'
$payload = New-PackageScratch 'marker-payload'
$binary = Join-Path $payload 'travel-model.exe'
$files = @{ 'travel-model.exe' = $reference }
$prefix = '__TAURI_BUNDLE_TYPE_VAR_'
foreach ($case in @(
    @{ Name = 'setup'; Source = 'UNK'; Actual = 'NSS'; Marker = 'NSS' }
    @{ Name = 'MSI'; Source = 'UNK'; Actual = 'MSI'; Marker = 'MSI' }
    @{ Name = 'no marker'; Source = ''; Actual = 'NSS'; Marker = 'NSS'; Invalid = $true }
    @{ Name = 'duplicate marker'; Source = "UNK${prefix}UNK"; Actual = 'MSI'; Marker = 'MSI'; Invalid = $true }
    @{ Name = 'prepatched build'; Source = 'NSS'; Actual = 'NSS'; Marker = 'NSS'; Invalid = $true }
    @{ Name = 'portable inside setup'; Source = 'UNK'; Actual = 'UNK'; Marker = 'NSS'; Reject = $true }
    @{ Name = 'setup inside MSI'; Source = 'UNK'; Actual = 'NSS'; Marker = 'MSI'; Reject = $true }
    @{ Name = 'MSI inside setup'; Source = 'UNK'; Actual = 'MSI'; Marker = 'NSS'; Reject = $true }
    @{ Name = 'altered byte after marker'; Source = 'UNK'; Actual = 'NSS'; Marker = 'NSS'; Reject = $true; Alter = $true }
)) {
    $source = if ($case.Source) { $prefix + $case.Source } else { '' }
    $tail = if ($case['Alter']) { 'B' } else { 'A' }
    [IO.File]::WriteAllText($reference, "MZ`0${source}A")
    [IO.File]::WriteAllText($binary, "MZ`0$prefix$($case.Actual)$tail")
    $failure = $null
    try { Assert-PackageContents $payload $files -Marker $case.Marker } catch { $failure = $_.Exception.Message }
    $expected = if ($case['Invalid']) { 'Expected one unmodified Tauri bundle marker in the release executable' }
                elseif ($case['Reject']) { 'Package bytes differ: travel-model.exe' }
    if ($failure -cne $expected) { throw "Unexpected marker result for $($case.Name): $failure (expected $expected)" }
    if ($failure) { Write-Host "KILLED: $($case.Name) => $failure" }
    else { Write-Host "SURVIVED: $($case.Name)" }
}
# Model the shortcut generated at installation, using only a disposable
# directory and an invented product code. Never invoke the shortcut.
[IO.File]::WriteAllText($reference, "MZ`0${prefix}UNK")
[IO.File]::WriteAllText($binary, "MZ`0${prefix}MSI")
$product = [guid]::NewGuid().ToString('B')
$removal = "Uninstall $($script:PackageConfig.productName).lnk"
$shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $payload $removal))
$shortcut.TargetPath = "$env:SystemRoot\System32\msiexec.exe"
$shortcut.Arguments = "/x $product"
foreach ($case in @(
    @{ Name = 'missing installed shortcut'; Reason = 'Missing MSI removal shortcut' }
    @{ Name = 'shortcut in cabinet'; Reason = "Unexpected package file: $removal" }
    @{ Name = 'wrong removal code'; Reason = 'Wrong MSI removal shortcut target or product code' }
    @{ Name = 'wrong removal target'; Reason = 'Wrong MSI removal shortcut target or product code' }
)) {
    $code = $product
    switch ($case.Name) {
        'shortcut in cabinet' {
            $shortcut.Save()
            Assert-PackageContents $payload $files -Marker MSI -InstalledMsiProductCode $product
            $code = ''
        }
        'wrong removal code' { $code = [guid]::NewGuid().ToString('B') }
        'wrong removal target' { $shortcut.TargetPath = $binary; $shortcut.Save() }
    }
    $failure = $null
    try { Assert-PackageContents $payload $files -Marker MSI -InstalledMsiProductCode $code }
    catch { $failure = $_.Exception.Message }
    if ($failure -cne $case.Reason) { throw "Unexpected result for $($case.Name): $failure" }
    Write-Host "KILLED: $($case.Name) => $failure"
}
Write-Host 'Packaging controls passed. Unchanged copies passed and 36 defects failed as expected.'
