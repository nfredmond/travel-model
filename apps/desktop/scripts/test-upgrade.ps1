#requires -Version 7
<#
  Install only on a fresh, disposable GitHub-hosted Windows runner. The
  local package verifier never launches an installer. Keep the two scopes
  separate. The sentinels test retention, not study compatibility.
#>
[CmdletBinding()]
param([Parameter(Mandatory)] [string]$Assets)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $IsWindows -or $env:GITHUB_ACTIONS -cne 'true' -or
    $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or $env:RUNNER_OS -cne 'Windows' -or
    $env:GITHUB_REPOSITORY -cne 'nfredmond/travel-model' -or -not $env:RUNNER_TEMP) {
    throw 'This installation test requires a disposable GitHub-hosted Windows runner in the Travel Model repository.'
}
. "$PSScriptRoot/package-common.ps1"
if ($script:PackageConfig.identifier -cne 'io.github.nfredmond.travel-model' -or
    $script:PackageConfig.productName -cne 'Travel Model' -or
    [version]$script:PackageVersion -le [version]'0.1.0') { throw 'Unexpected Windows upgrade identity or version' }
if ($env:TM_APP_DIR -or $env:TM_PACK_DIR -or $env:TM_DATA_CACHE) { throw 'Expected default test profile paths' }
$name = $script:PackageConfig.productName
$binary = "$($script:PackageConfig.mainBinaryName).exe"
$version = $script:PackageVersion
$nsis = Join-Path $env:LOCALAPPDATA $name
$msi = Join-Path $env:ProgramFiles $name
$profileRoot = Join-Path $env:LOCALAPPDATA $script:PackageConfig.identifier
$userKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$name"
$machineKey = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall'
$markers = @{}
$build = [IO.Path]::GetFullPath("$script:DesktopRoot/src-tauri/target/release")
$inventory = Get-PackageInventory $build
$assetsRoot = (Resolve-Path -LiteralPath $Assets).Path
$previous = Join-Path $env:RUNNER_TEMP ('upgrade-' + [guid]::NewGuid().ToString('N'))

function Get-TravelModelRegistration {
    foreach ($key in Get-ChildItem -LiteralPath $machineKey) {
        if ($key.GetValue('DisplayName') -ceq $name) { $key }
    }
}

function Assert-ProfileFiles {
    foreach ($item in $markers.GetEnumerator()) {
        if ((Get-FileHash -LiteralPath $item.Key).Hash -ne $item.Value) {
            throw "Upgrade changed a profile file: $($item.Key)"
        }
    }
}

function Invoke-TestInstaller([string]$Program, [string]$Arguments) {
    $process = Start-Process -FilePath $Program -ArgumentList $Arguments -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "Installer exited with $($process.ExitCode)" }
    Assert-ProfileFiles
}

function Get-PreviousInstaller([string]$File, [string]$Sha256) {
    $dest = Join-Path $previous $File
    $url = "https://github.com/nfredmond/travel-model/releases/download/v0.1.0/$File"
    Invoke-WebRequest -Uri $url -OutFile $dest -MaximumRetryCount 2 -ConnectionTimeoutSeconds 30
    if ((Get-FileHash -LiteralPath $dest).Hash -ne $Sha256) { throw "Unexpected checksum for $File" }
    return $dest
}

function Test-PreviousApp([string]$Directory) {
    $report = & (Join-Path $Directory $binary) --self-test | Out-String | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or $report.name -cne $name -or $report.version -cne '0.1.0' -or
        $report.identifier -cne $script:PackageConfig.identifier -or $report.ledger_comparisons -ne 29525) {
        throw 'The previous Windows build failed its identity check'
    }
}

function Test-CurrentApp([string]$Directory, [string]$Marker, [string]$MsiCode) {
    Assert-PackageContents $Directory $inventory -Marker $Marker -InstalledMsiProductCode $MsiCode
    if ($Marker -eq 'NSS') { Assert-InstalledIdentity $Directory }
    & "$PSScriptRoot/self-test.ps1" -Exe (Join-Path $Directory $binary) -ExpectedVersion $version
    Assert-ProfileFiles
}

function Get-OnlyMachineVersion([string]$Expected) {
    $apps = @(Get-TravelModelRegistration)
    if ($apps.Count -ne 1 -or $apps[0].GetValue('DisplayVersion') -ne $Expected) {
        throw "Expected exactly one MSI registration, version $Expected"
    }
    return $apps[0].PSChildName
}

# Reject existing installations, registrations, shortcuts or saved studies.
$installHistory = "HKCU:\Software\$($script:PackageConfig.bundle.publisher)\$name"
foreach ($path in $nsis, $msi, $userKey, $installHistory, "$profileRoot/runs", "$profileRoot/data-cache", "$profileRoot/state") {
    if (Test-Path -LiteralPath $path) { throw "Expected a clean runner, found $path" }
}
if (@(Get-TravelModelRegistration).Count) { throw 'Machine registration already exists' }
foreach ($special in 'Programs', 'DesktopDirectory', 'CommonPrograms') {
    if (Test-Path -LiteralPath (Join-Path ([Environment]::GetFolderPath($special)) "$name.lnk")) {
        throw 'Travel Model shortcut already exists'
    }
}
New-Item -ItemType Directory -Path $previous | Out-Null
$oldSetup = Get-PreviousInstaller 'travel-model_0.1.0_x64-setup.exe' 'd3e022fdd653d3a308f8d86ec23bed5092c75d856c4d90e2d4b16f386dde54d1'
$oldMsi = Get-PreviousInstaller 'travel-model_0.1.0_x64_en-US.msi' '9cdfc10ce84162760215cb8f1ba9a2201dd930e43c844c4d2b7063d1f9e59078'
$newSetup = Join-Path $assetsRoot "travel-model_${version}_x64-setup.exe"
$newMsi = Join-Path $assetsRoot "travel-model_${version}_x64_en-US.msi"
& "$PSScriptRoot/verify-package.ps1" -Setup $newSetup -Msi $newMsi

function Uninstall-TestSetup {
    Invoke-TestInstaller (Join-Path $nsis 'uninstall.exe') '/S'
    $limit = [datetime]::UtcNow.AddSeconds(120)
    while (((Test-Path -LiteralPath "$nsis/$binary") -or (Test-Path -LiteralPath $userKey)) -and
           [datetime]::UtcNow -lt $limit) { Start-Sleep -Seconds 2 }
    foreach ($path in "$nsis/$binary", $userKey,
             (Join-Path ([Environment]::GetFolderPath('Programs')) "$name.lnk"),
             (Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) "$name.lnk")) {
        if (Test-Path -LiteralPath $path) { throw "Setup removal left $path" }
    }
    Assert-ProfileFiles
}

function Add-ProfileMarkers([string]$Family) {
    foreach ($relative in 'runs/prior study/exports', 'data-cache/prior', 'state') {
        $dir = Join-Path $profileRoot $relative
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
        $path = Join-Path $dir "retained-$Family.txt"
        [IO.File]::WriteAllText($path, [guid]::NewGuid().ToString())
        $markers[$path] = (Get-FileHash -LiteralPath $path).Hash
    }
}

# The MSI looks up a remembered NSIS install directory. NSIS intentionally
# keeps it after removal, so exercise the machine default before per-user setup.
$windowsInstaller = Join-Path $env:SystemRoot 'System32/msiexec.exe'
foreach ($upgrade in $false, $true) {
    if ($upgrade) {
        Write-Host "Testing machine upgrade from 0.1.0 to $version"
        Invoke-TestInstaller $windowsInstaller ('/i "' + $oldMsi + '" /qn /norestart')
        Test-PreviousApp $msi
        $previousId = Get-OnlyMachineVersion '0.1.0'
        Add-ProfileMarkers 'MSI'
    } else { Write-Host "Testing fresh machine $version installation" }
    Invoke-TestInstaller $windowsInstaller ('/i "' + $newMsi + '" /qn /norestart')
    $currentId = Get-OnlyMachineVersion $version
    if ($upgrade -and $currentId -eq $previousId) { throw 'Expected a new MSI product code' }
    Test-CurrentApp $msi 'MSI' $currentId
    Invoke-TestInstaller $windowsInstaller ('/x "' + $newMsi + '" /qn /norestart')
    if ((Test-Path -LiteralPath "$msi/$binary") -or (Test-Path -LiteralPath "$msi/Uninstall $name.lnk") -or
        @(Get-TravelModelRegistration).Count) {
        throw 'Machine uninstall left the app, removal shortcut or registration'
    }
    Assert-ProfileFiles
}

Write-Host "Testing fresh per-user $version installation"
Invoke-TestInstaller $newSetup '/S'
Test-CurrentApp $nsis 'NSS'
Uninstall-TestSetup

Write-Host "Testing per-user upgrade from 0.1.0 to $version"
Invoke-TestInstaller $oldSetup '/S'
Test-PreviousApp $nsis
Add-ProfileMarkers 'NSIS'
Invoke-TestInstaller $newSetup '/S'
Test-CurrentApp $nsis 'NSS'
Uninstall-TestSetup
Write-Host 'Fresh installations, both upgrades, removal, package contents and profile retention passed.'
