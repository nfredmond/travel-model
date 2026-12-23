# Shared resource inventory for the portable archive and installer checks.
# Requires PowerShell 7. Does not build, install, or launch the app.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$script:RepoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../..'))
$script:DesktopRoot = Join-Path $script:RepoRoot 'apps/desktop'
$script:PackageConfig = Get-Content (Join-Path $script:DesktopRoot 'src-tauri/tauri.conf.json') -Raw | ConvertFrom-Json

$script:PackageVersion = (Get-Content -LiteralPath "$script:DesktopRoot/package.json" -Raw | ConvertFrom-Json).version

function Get-ReleasePathFlags {
    # rustc applies the last matching prefix. Keep useful crate and source
    # paths in diagnostics without recording the developer's account name.
    $roots = @(
        @{ Path = $env:USERPROFILE; Label = 'builder' }
        @{ Path = $env:CARGO_HOME; Label = 'cargo' }
        @{ Path = $script:RepoRoot; Label = 'travel-model' }
    )
    foreach ($root in $roots) {
        if (-not $root.Path) { continue }
        $path = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath($root.Path))
        if ($path -eq [IO.Path]::GetPathRoot($path)) { continue }
        "--remap-path-prefix=$path=$($root.Label)"
    }
}

function Assert-ReleasePaths([string]$Binary) {
    # Latin-1 gives a one-to-one view of bytes. Search UTF-8 and both
    # alignments of UTF-16LE without decoding other executable content.
    $raw = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($Binary))
    foreach ($base in $script:RepoRoot, $env:USERPROFILE) {
        if (-not $base) { continue }
        $path = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath($base))
        if ($path -eq [IO.Path]::GetPathRoot($path)) { continue }
        foreach ($separator in '\', '/') {
            $prefix = $path.Replace('\', $separator) + $separator
            foreach ($encoding in [Text.Encoding]::UTF8, [Text.Encoding]::Unicode) {
                $needle = [Text.Encoding]::Latin1.GetString($encoding.GetBytes($prefix))
                if ($raw.Contains($needle, [StringComparison]::OrdinalIgnoreCase)) {
                    throw 'Executable contains a local build path. Rebuild with scripts/build-release.ps1.'
                }
            }
        }
    }
}

function Get-ModelBuildId {
    # Run the engine's build script directly. A Cargo cache entry can predate
    # a source or dependency change even when the product version is unchanged.
    $work = New-PackageScratch 'identity'
    $program = Join-Path $work 'model-identity.exe'
    $manifest = Join-Path $script:RepoRoot 'crates/tm-run'
    $saved = $env:CARGO_MANIFEST_DIR
    try {
        & rustc --edition 2024 (Join-Path $manifest 'build.rs') -o $program
        if ($LASTEXITCODE -ne 0) { throw 'Could not build the engine identity check' }
        $env:CARGO_MANIFEST_DIR = $manifest
        $lines = & $program
        if ($LASTEXITCODE -ne 0) { throw 'Could not read the engine identity' }
        $matchesFound = @($lines | Select-String -CaseSensitive -Pattern '^cargo:rustc-env=TM_BUILD_ID=([a-f0-9]{32})$')
        if ($matchesFound.Count -ne 1) { throw 'Expected one engine build identity' }
        return $matchesFound[0].Matches[0].Groups[1].Value
    } finally {
        $env:CARGO_MANIFEST_DIR = $saved
    }
}

function Assert-AppMetadata($Info) {
    # Names alone cannot distinguish an executable left by an earlier product.
    if ($Info.ProductName -cne $script:PackageConfig.productName) { throw "Wrong executable product name: $($Info.ProductName)" }
    if ($Info.CompanyName -cne $script:PackageConfig.bundle.publisher) { throw "Wrong executable publisher: $($Info.CompanyName)" }
    if ($Info.ProductVersion -cne $script:PackageVersion) { throw "Wrong executable version: $($Info.ProductVersion)" }
}

function Assert-MsiIdentity($Properties, [string]$Platform, [string[]]$ShortcutIds) {
    if ($Properties.ProductName -cne $script:PackageConfig.productName) { throw "Wrong MSI product name: $($Properties.ProductName)" }
    if ($Properties.ProductVersion -cne $script:PackageVersion) { throw "Wrong MSI product version: $($Properties.ProductVersion)" }
    if ($Properties.Manufacturer -cne $script:PackageConfig.bundle.publisher) { throw "Wrong MSI publisher: $($Properties.Manufacturer)" }
    if ([guid]$Properties.UpgradeCode -ne [guid]$script:PackageConfig.bundle.windows.wix.upgradeCode) { throw "Wrong MSI upgrade code: $($Properties.UpgradeCode)" }
    if ($Platform.Split(';')[0] -cne 'x64') { throw "Wrong MSI architecture: $Platform" }
    if ($Properties.ALLUSERS -cne '1') { throw 'Expected a per-machine MSI' }
    if ($ShortcutIds.Count -ne 1 -or $ShortcutIds[0] -cne $script:PackageConfig.identifier) {
        throw 'Missing or incorrect MSI Start menu app ID'
    }
}

# Read the actual current-user registration and shortcuts after silent setup.
# A successful installation alone does not establish upgrade compatibility.
function Assert-InstalledIdentity([string]$Directory) {
    $name = $script:PackageConfig.productName
    $expectedDir = Join-Path $env:LOCALAPPDATA $name
    if ($Directory -ne $expectedDir) { throw "Unexpected installation folder: $Directory" }
    $binary = "$($script:PackageConfig.mainBinaryName).exe"
    $key = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$name"
    $entry = Get-ItemProperty -LiteralPath $key
    if ($entry.DisplayName -cne $name -or $entry.DisplayVersion -cne $script:PackageVersion -or
        $entry.Publisher -cne $script:PackageConfig.bundle.publisher -or $entry.MainBinaryName -cne $binary -or
        $entry.InstallLocation.Trim('"') -ne $expectedDir -or
        $entry.UninstallString.Trim('"') -ne (Join-Path $expectedDir 'uninstall.exe')) {
        throw 'Unexpected per-user app registration'
    }
    $shell = New-Object -ComObject Shell.Application
    foreach ($special in 'Programs', 'DesktopDirectory') {
        $folder = [Environment]::GetFolderPath($special)
        $shortcut = Join-Path $folder "$name.lnk"
        if (-not (Test-Path -LiteralPath $shortcut -PathType Leaf)) { throw "Missing $special shortcut" }
        $item = $shell.Namespace($folder).ParseName("$name.lnk")
        if ($item.ExtendedProperty('System.AppUserModel.ID') -cne $script:PackageConfig.identifier) {
            throw "Wrong $special shortcut app ID"
        }
        if ($item.GetLink.Path -ne (Join-Path $expectedDir $binary)) { throw "Wrong $special shortcut target" }
        Write-Host "Verified $special shortcut target and app ID $($script:PackageConfig.identifier)"
    }
    Write-Host "Verified current-user registration for $name $script:PackageVersion"
}

function Get-PackageInventory([string]$BuildDir) {
    $files = [Collections.Generic.SortedDictionary[string,string]]::new([StringComparer]::Ordinal)
    $files.Add("$($script:PackageConfig.mainBinaryName).exe", (Join-Path $BuildDir "$($script:PackageConfig.mainBinaryName).exe"))
    foreach ($property in $script:PackageConfig.bundle.resources.PSObject.Properties) {
        $source = [IO.Path]::GetFullPath((Join-Path "$script:DesktopRoot/src-tauri" $property.Name))
        $destination = $property.Value.Replace('\', '/').TrimEnd('/')
        if ([IO.Path]::IsPathRooted($destination) -or $destination.Split('/') -contains '..') { throw "Unsafe resource destination: $destination" }
        if (Test-Path -LiteralPath $source -PathType Container) {
            foreach ($file in Get-ChildItem -LiteralPath $source -Recurse -File -Force) {
                if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Resource is a link: $($file.FullName)" }
                $name = [IO.Path]::GetRelativePath($source, $file.FullName).Replace('\', '/')
                $files.Add("$destination/$name", $file.FullName)
            }
        } else { $files.Add($destination, $source) }
    }
    # Tauri indexes installer resources by source path. Two destinations for
    # the same file can appear in the ZIP while only one reaches the installer.
    $sources = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $files.GetEnumerator()) {
        if (-not (Test-Path -LiteralPath $entry.Value -PathType Leaf)) { throw "Missing package source: $($entry.Value)" }
        $source = [IO.Path]::GetFullPath($entry.Value)
        if ($sources.ContainsKey($source)) {
            throw "Duplicate installer source for $($sources[$source]) and $($entry.Key)"
        }
        $sources.Add($source, $entry.Key)
    }
    $binary = $files["$($script:PackageConfig.mainBinaryName).exe"]
    Assert-AppMetadata (Get-Item -LiteralPath $binary).VersionInfo
    Assert-ReleasePaths $binary
    # Check coverage independently of the resource map so deleting a mapping fails.
    foreach ($required in 'START-HERE.txt', 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-NOTICES.md', 'licenses/Rust-crates.txt', 'licenses/MapLibre-GL-JS-and-npm-dependencies.txt', 'packs/mtc-tm1/pack.json') {
        if (-not $files.ContainsKey($required)) { throw "Required package resource is not mapped: $required" }
    }
    foreach ($dir in 'licenses', 'packs/mtc-tm1') {
        foreach ($file in Get-ChildItem -LiteralPath (Join-Path $script:RepoRoot $dir) -Recurse -File -Force) {
            $name = [IO.Path]::GetRelativePath($script:RepoRoot, $file.FullName).Replace('\', '/')
            if (-not $files.ContainsKey($name)) { throw "Resource map omits $name" }
        }
    }
    return ,$files
}

function Get-ContentChecksums($Inventory) {
    $lines = foreach ($entry in $Inventory.GetEnumerator()) {
        "$((Get-FileHash -LiteralPath $entry.Value -Algorithm SHA256).Hash.ToLowerInvariant())  $($entry.Key)"
    }
    return ($lines -join "`n") + "`n"
}

function Get-InstallerBinaryHash([string]$Binary, [ValidateSet('NSS', 'MSI')][string]$Marker) {
    # Tauri replaces the bundle type in the executable during packaging.
    # Derive the entire expected file from the release build, never from the installer.
    $bytes = [IO.File]::ReadAllBytes($Binary)
    $raw = [Text.Encoding]::Latin1.GetString($bytes)
    $prefix = '__TAURI_BUNDLE_TYPE_VAR_'
    $offset = $raw.IndexOf($prefix, [StringComparison]::Ordinal)
    if ($offset -lt 0 -or $offset -ne $raw.LastIndexOf($prefix, [StringComparison]::Ordinal) -or
        -not $raw.Contains($prefix + 'UNK', [StringComparison]::Ordinal)) {
        throw 'Expected one unmodified Tauri bundle marker in the release executable'
    }
    [Text.Encoding]::ASCII.GetBytes($Marker).CopyTo($bytes, $offset + $prefix.Length)
    return [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes))
}

function Assert-PackageContents([string]$Directory, $Inventory, [switch]$Portable,
    [ValidateSet('NSS', 'MSI')][string]$Marker, [string]$InstalledMsiProductCode) {
    if ($Portable -and $Marker) { throw 'Portable files must match the release build exactly' }
    # Windows Installer creates this shortcut from its Shortcut table. It is
    # not a cabinet file. Only a verified installation may have one.
    $removal = "Uninstall $($script:PackageConfig.productName).lnk"
    if ($InstalledMsiProductCode) {
        if ($Marker -cne 'MSI' -or $InstalledMsiProductCode -ne ([guid]$InstalledMsiProductCode).ToString('B')) {
            throw 'Expected a registered MSI product code'
        }
        $path = Join-Path $Directory $removal
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw 'Missing MSI removal shortcut' }
        $link = (New-Object -ComObject WScript.Shell).CreateShortcut($path)
        if ($link.TargetPath -ne "$env:SystemRoot\System32\msiexec.exe" -or
            $link.Arguments -ne "/x $InstalledMsiProductCode") {
            throw 'Wrong MSI removal shortcut target or product code'
        }
    }
    foreach ($entry in $Inventory.GetEnumerator()) {
        $actual = Join-Path $Directory $entry.Key
        if (-not (Test-Path -LiteralPath $actual -PathType Leaf)) { throw "Package is missing $($entry.Key)" }
        $expected = if ($Marker -and $entry.Key -eq "$($script:PackageConfig.mainBinaryName).exe") {
            Get-InstallerBinaryHash $entry.Value $Marker
        } else {
            (Get-FileHash -LiteralPath $entry.Value -Algorithm SHA256).Hash
        }
        if ((Get-FileHash -LiteralPath $actual -Algorithm SHA256).Hash -ne $expected) {
            throw "Package bytes differ: $($entry.Key)"
        }
    }
    foreach ($file in Get-ChildItem -LiteralPath $Directory -Recurse -File -Force) {
        $name = [IO.Path]::GetRelativePath($Directory, $file.FullName).Replace('\', '/')
        if ($name -eq 'CONTENTS-SHA256.txt' -and $Portable) { continue }
        if ($Marker -eq 'NSS' -and $name -eq 'uninstall.exe') { continue }
        if ($InstalledMsiProductCode -and $name -ceq $removal) { continue }
        if (-not $Inventory.ContainsKey($name)) { throw "Unexpected package file: $name" }
    }
    if ($Portable) {
        $manifest = Join-Path $Directory 'CONTENTS-SHA256.txt'
        if (-not (Test-Path -LiteralPath $manifest) -or [IO.File]::ReadAllText($manifest) -cne (Get-ContentChecksums $Inventory)) { throw 'Portable content checksum manifest differs' }
    }
    Write-Host "Package bytes match: $($Inventory.Count) files in $Directory"
}

function New-PackageScratch([string]$Name) {
    $parent = Join-Path $script:RepoRoot 'target/review-packaging'
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    $path = Join-Path $parent "$Name-$([guid]::NewGuid().ToString('N'))"
    New-Item -ItemType Directory -Path $path | Out-Null
    return $path
}
