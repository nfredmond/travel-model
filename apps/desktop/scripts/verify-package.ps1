<#
.SYNOPSIS
  Compares package contents with current source resources and the release binary.
  Extracts installers without installing them. Uses the existing 7-Zip CLI.
  Portable checks need only PowerShell 7. No GUI is launched.
#>
#requires -Version 7
param(
    [string]$BuildDir = "$PSScriptRoot/../src-tauri/target/release",
    [string]$PortableZip,
    [string]$Directory,
    [string]$Setup,
    [string]$Msi,
    [string]$SevenZip = '7z',
    [switch]$Installed
)
. "$PSScriptRoot/package-common.ps1"
$inventory = Get-PackageInventory ([IO.Path]::GetFullPath($BuildDir))
if (-not ($PortableZip -or $Directory -or $Setup -or $Msi)) { throw 'Specify PortableZip, Directory, Setup, or Msi' }

function Expand-With7Zip([string]$Archive, [string]$Destination, [string[]]$Members = @()) {
    & $SevenZip x -y "-o$Destination" $Archive @Members | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "7-Zip failed ($LASTEXITCODE): $Archive" }
}

if ($Installed -and -not $Directory) { throw 'Use -Installed with the current-user installation directory.' }
if ($Directory) {
    $Directory = [IO.Path]::GetFullPath($Directory)
    if ($Installed) {
        Assert-PackageContents $Directory $inventory -Marker NSS
        Assert-InstalledIdentity $Directory
    } else {
        Assert-PackageContents $Directory $inventory
    }
}
if ($PortableZip) {
    $unpack = New-PackageScratch 'portable-unpack'
    Expand-Archive -LiteralPath $PortableZip -DestinationPath $unpack
    Assert-PackageContents $unpack $inventory -Portable
}
if ($Setup) {
    $Setup = [IO.Path]::GetFullPath($Setup)
    $setupInfo = (Get-Item -LiteralPath $Setup).VersionInfo
    if ($setupInfo.ProductName -cne $script:PackageConfig.productName) { throw "Wrong setup product name: $($setupInfo.ProductName)" }
    if ($setupInfo.ProductVersion -cne $script:PackageVersion) { throw "Wrong setup version: $($setupInfo.ProductVersion)" }
    $manifest = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Setup))
    $level = [regex]::Match($manifest, 'requestedExecutionLevel\s+level="(\w+)"')
    if (-not $level.Success -or $level.Groups[1].Value -ne 'asInvoker') { throw 'Setup manifest must request asInvoker' }
    $unpack = New-PackageScratch 'nsis-unpack'
    Expand-With7Zip $Setup $unpack
    # NSIS support files are not installed app resources. Keep the extracted copy.
    # Inventory validation below checks all remaining files, including pack extras.
    foreach ($support in '$PLUGINSDIR', '$TEMP') {
        $supportDir = Join-Path $unpack $support
        if (Test-Path -LiteralPath $supportDir) {
            $held = New-PackageScratch 'nsis-support'
            Move-Item -LiteralPath $supportDir -Destination $held
        }
    }
    Assert-PackageContents $unpack $inventory -Marker NSS
}
if ($Msi) {
    $Msi = [IO.Path]::GetFullPath($Msi)
    $unpack = New-PackageScratch 'msi-unpack'
    $cabinet = Join-Path $unpack 'cabinet'
    $payload = Join-Path $unpack 'payload'
    New-Item -ItemType Directory -Path $cabinet, $payload | Out-Null
    # Reading the MSI database and extracting its cabinet does not register an app.
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $database = $installer.OpenDatabase($Msi, 0)
    function Read-MsiTable([string]$Query, [int]$Columns) {
        $view = $database.OpenView($Query)
        try {
            $view.Execute() | Out-Null
            while ($null -ne ($record = $view.Fetch())) {
                $values = for ($i = 1; $i -le $Columns; $i++) { $record.StringData($i) }
                Write-Output -NoEnumerate $values
            }
        } finally { $view.Close() | Out-Null }
    }
    $properties = @{}
    foreach ($row in Read-MsiTable 'SELECT `Property`, `Value` FROM `Property`' 2) { $properties[$row[0]] = $row[1] }
    $platform = $installer.SummaryInformation($Msi, 0).Property(7)
    $shortcutIds = @(
        foreach ($row in Read-MsiTable 'SELECT `Shortcut_`, `PropertyKey`, `PropVariantValue` FROM `MsiShortcutProperty`' 3) {
            if ($row[0] -ceq 'ApplicationStartMenuShortcut' -and $row[1] -ceq 'System.AppUserModel.ID') { $row[2] }
        }
    )
    Assert-MsiIdentity $properties $platform $shortcutIds
    $dirs = @{}
    foreach ($row in Read-MsiTable 'SELECT `Directory`, `Directory_Parent`, `DefaultDir` FROM `Directory`' 3) { $dirs[$row[0]] = @($row[1], $row[2]) }
    $components = @{}
    foreach ($row in Read-MsiTable 'SELECT `Component`, `Directory_` FROM `Component`' 2) { $components[$row[0]] = $row[1] }
    function Get-MsiRelativeDirectory([string]$Id) {
        if ($Id -eq 'INSTALLDIR') { return '' }
        if (-not $dirs.ContainsKey($Id)) { throw "Unknown MSI directory: $Id" }
        $parts = $dirs[$Id]
        if (-not $parts[0]) { throw "MSI payload is outside INSTALLDIR: $Id" }
        $parent = Get-MsiRelativeDirectory $parts[0]
        $name = ($parts[1].Split(':')[0].Split('|') | Select-Object -Last 1)
        if ($name -eq '.') { return $parent }
        return ($parent + '/' + $name).TrimStart('/')
    }
    foreach ($row in Read-MsiTable 'SELECT `Cabinet` FROM `Media`' 1) {
        $cab = $row[0]
        if (-not $cab.StartsWith('#')) { throw "Expected embedded MSI cabinet: $cab" }
        $cab = $cab.Substring(1)
        if ([IO.Path]::GetFileName($cab) -ne $cab) { throw "Unsafe cabinet name: $cab" }
        Expand-With7Zip $Msi $cabinet @($cab)
        Expand-With7Zip (Join-Path $cabinet $cab) $cabinet
    }
    foreach ($row in Read-MsiTable 'SELECT `File`, `Component_`, `FileName` FROM `File`' 3) {
        $subdir = Get-MsiRelativeDirectory $components[$row[1]]
        $name = ($row[2].Split('|') | Select-Object -Last 1)
        $relative = ($subdir + '/' + $name).TrimStart('/')
        $dest = [IO.Path]::GetFullPath((Join-Path $payload $relative))
        if (-not $dest.StartsWith($payload + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { throw "Unsafe MSI path: $relative" }
        if (Test-Path -LiteralPath $dest) { throw "Duplicate MSI file: $relative" }
        New-Item -ItemType Directory -Force -Path (Split-Path $dest -Parent) | Out-Null
        Copy-Item -LiteralPath (Join-Path $cabinet $row[0]) -Destination $dest
    }
    Assert-PackageContents $payload $inventory -Marker MSI
}
