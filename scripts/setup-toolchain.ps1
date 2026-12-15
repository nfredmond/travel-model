#Requires -RunAsAdministrator
<#
.SYNOPSIS
  Installs the Windows build toolchain for this project, for all users.

.DESCRIPTION
  1. Visual Studio 2022 Build Tools with the C++ workload (MSVC compiler,
     linker, and Windows SDK). Rust's MSVC target and Tauri both need it.
  2. Rust (rustup with the stable toolchain) under C:\ProgramData\rust,
     with RUSTUP_HOME, CARGO_HOME, and PATH set machine-wide.

  Safe to run again: each step is skipped when already in place.
  A transcript is written to C:\ProgramData\rust\setup-toolchain.log and the
  outcome (OK or FAILED) to C:\ProgramData\rust\setup-toolchain.status.

.PARAMETER GrantUser
  Account that gets write access to the Rust folder, so cargo can keep its
  download cache there without elevation. Defaults to the account running
  the script. Other accounts can read and run the toolchain.

.EXAMPLE
  Start-Process pwsh -Verb RunAs -ArgumentList '-NoProfile','-File','scripts\setup-toolchain.ps1'
#>
param(
    [string]$GrantUser = "$env:USERDOMAIN\$env:USERNAME",
    [string]$Root = 'C:\ProgramData\rust'
)

$ErrorActionPreference = 'Stop'
$statusFile = Join-Path $Root 'setup-toolchain.status'
New-Item -ItemType Directory -Force $Root | Out-Null
Remove-Item $statusFile -ErrorAction SilentlyContinue
Start-Transcript -Path (Join-Path $Root 'setup-toolchain.log') -Append | Out-Null

try {
    # --- 1. MSVC build tools -------------------------------------------------
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $vcPath = $null
    if (Test-Path $vswhere) {
        $vcPath = & $vswhere -products * -latest `
            -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
            -property installationPath
    }
    if ($vcPath) {
        Write-Host "MSVC build tools already installed at $vcPath"
    } else {
        Write-Host 'Installing Visual Studio 2022 Build Tools (C++ workload). This takes a while.'
        winget install --id Microsoft.VisualStudio.2022.BuildTools --exact --source winget `
            --accept-package-agreements --accept-source-agreements --disable-interactivity `
            --override '--quiet --wait --norestart --nocache --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
        # 3010 means installed, restart pending.
        if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 3010) {
            throw "Build Tools install failed with exit code $LASTEXITCODE"
        }
        $vcPath = & $vswhere -products * -latest `
            -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
            -property installationPath
        if (-not $vcPath) { throw 'Build Tools installer finished but the C++ tools were not found.' }
    }

    # --- 2. Rust -------------------------------------------------------------
    $rustupHome = Join-Path $Root 'rustup'
    $cargoHome = Join-Path $Root 'cargo'
    $cargoBin = Join-Path $cargoHome 'bin'
    [Environment]::SetEnvironmentVariable('RUSTUP_HOME', $rustupHome, 'Machine')
    [Environment]::SetEnvironmentVariable('CARGO_HOME', $cargoHome, 'Machine')
    $env:RUSTUP_HOME = $rustupHome
    $env:CARGO_HOME = $cargoHome

    if (Test-Path (Join-Path $cargoBin 'rustup.exe')) {
        Write-Host 'rustup already installed; updating the stable toolchain.'
        & (Join-Path $cargoBin 'rustup.exe') update stable
        if ($LASTEXITCODE -ne 0) { throw "rustup update failed with exit code $LASTEXITCODE" }
    } else {
        Write-Host 'Installing rustup and the stable Rust toolchain.'
        $init = Join-Path $env:TEMP 'rustup-init.exe'
        Invoke-WebRequest 'https://win.rustup.rs/x86_64' -OutFile $init
        & $init -y --default-toolchain stable --profile default --no-modify-path
        if ($LASTEXITCODE -ne 0) { throw "rustup-init failed with exit code $LASTEXITCODE" }
        Remove-Item $init -ErrorAction SilentlyContinue
    }

    $machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    if (($machinePath -split ';') -notcontains $cargoBin) {
        [Environment]::SetEnvironmentVariable('Path', ($machinePath.TrimEnd(';') + ';' + $cargoBin), 'Machine')
        Write-Host "Added $cargoBin to the machine PATH."
    }

    # cargo writes its registry cache under CARGO_HOME, so the developer account
    # needs Modify there. Everyone else keeps the inherited read and execute.
    icacls $Root /grant "${GrantUser}:(OI)(CI)M" /T /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls failed for $GrantUser with exit code $LASTEXITCODE" }

    # --- 3. Verify -----------------------------------------------------------
    $rustc = & (Join-Path $cargoBin 'rustc.exe') --version
    $cargo = & (Join-Path $cargoBin 'cargo.exe') --version
    if ($LASTEXITCODE -ne 0) { throw 'cargo did not run after install.' }
    Write-Host "Installed: $rustc; $cargo; MSVC at $vcPath"
    "OK`n$rustc`n$cargo`n$vcPath" | Set-Content $statusFile
} catch {
    "FAILED`n$($_.Exception.Message)" | Set-Content $statusFile
    Write-Error $_
    exit 1
} finally {
    Stop-Transcript | Out-Null
}
