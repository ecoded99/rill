[CmdletBinding()]
param([string]$BuildDirectory)

$ErrorActionPreference = 'Stop'
$project = Split-Path $PSScriptRoot -Parent
Set-Location -LiteralPath $project
if (-not $env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = if ($BuildDirectory) { $BuildDirectory } else { Join-Path $project 'target' }
}
$env:CARGO_TARGET_DIR = [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR)
$lockPaths = @(
    (Join-Path $project '.rill-test/windows-build.lock')
    (Join-Path $env:CARGO_TARGET_DIR 'windows-build.lock')
) | Select-Object -Unique
$locks = @()
try {
    foreach ($path in $lockPaths) {
        New-Item -ItemType Directory -Force -Path (Split-Path $path -Parent) | Out-Null
        try {
            $locks += [IO.File]::Open($path, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
        } catch {
            throw "Could not lock the Windows build at $path. If another build is running, wait for it to finish."
        }
    }

    $metadata = cargo metadata --locked --no-deps --format-version 1
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $packages = ($metadata | ConvertFrom-Json).packages
    $hostVersion = ($packages | Where-Object name -eq 'rill-host').version
    $desktopVersion = ($packages | Where-Object name -eq 'rill-desktop').version
    $tauri = Get-Content -Raw desktop/src-tauri/tauri.conf.json | ConvertFrom-Json
    $frontend = Get-Content -Raw desktop/package.json | ConvertFrom-Json
    if (!$desktopVersion -or $hostVersion -ne $desktopVersion -or
        $tauri.version -ne $desktopVersion -or $frontend.version -ne $desktopVersion) {
        throw 'The Rust host, Rust desktop, Tauri bundle, and frontend versions must match.'
    }
    if (-not $env:CXX) {
        $compiler = Get-Command clang-cl.exe -ErrorAction SilentlyContinue
        if ($compiler) { $env:CXX = $compiler.Source }
        else {
            $ndk = Get-Item "$env:LOCALAPPDATA/Android/Sdk/ndk/*/toolchains/llvm/prebuilt/windows-x86_64/bin/clang-cl.exe" -ErrorAction SilentlyContinue |
                Sort-Object FullName -Descending | Select-Object -First 1
            if ($ndk) { $env:CXX = $ndk.FullName }
        }
    }
    if (-not $env:CXX) { throw 'Install clang-cl with Visual Studio or the Android NDK, then rerun the build.' }
    if (-not $env:CXXFLAGS) { $env:CXXFLAGS = '/MT /DNTDDI_WIN11_GE=0x0A000010' }
    if ($env:RUSTFLAGS -notmatch 'crt-static') {
        $env:RUSTFLAGS = ($env:RUSTFLAGS + ' -C target-feature=+crt-static').Trim()
    }

    cargo build --locked --release -p rill-host
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $sidecar = Join-Path $project 'desktop/src-tauri/binaries'
    New-Item -ItemType Directory -Force -Path $sidecar | Out-Null
    $hostExe = Join-Path $env:CARGO_TARGET_DIR 'release/rill-host.exe'
    $builtHostVersion = & $hostExe --version
    if ($LASTEXITCODE -or $builtHostVersion -ne "rill-host $desktopVersion") {
        throw 'The built host version does not match the desktop bundle.'
    }
    $stagedHost = Join-Path $sidecar 'rill-host-x86_64-pc-windows-msvc.exe'
    Copy-Item -LiteralPath $hostExe -Destination $stagedHost
    if ((Get-FileHash -LiteralPath $hostExe).Hash -ne (Get-FileHash -LiteralPath $stagedHost).Hash) {
        throw 'The staged host does not match the host from this build.'
    }

    Set-Location -LiteralPath (Join-Path $project 'desktop')
    npm.cmd ci --no-audit --no-fund
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $bundleStarted = [DateTime]::UtcNow
    $bundleArgs = @('run', 'tauri', 'build', '--', '--bundles', 'nsis')
    if ($env:TAURI_SIGNING_PRIVATE_KEY) {
        $bundleArgs += @('--config', (Join-Path $project 'desktop/src-tauri/tauri.updates.conf.json'))
    }
    npm.cmd @bundleArgs -- --locked
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $setup = Get-Item -LiteralPath (Join-Path $env:CARGO_TARGET_DIR "release/bundle/nsis/$($tauri.productName)_${desktopVersion}_x64-setup.exe")
    if ($setup.LastWriteTimeUtc -lt $bundleStarted) {
        throw 'The versioned NSIS installer was not rebuilt by this run.'
    }
    $desktopExe = Get-Item -LiteralPath (Join-Path $env:CARGO_TARGET_DIR 'release/rill-desktop.exe')
    if ($setup.VersionInfo.ProductVersion -ne $desktopVersion -or
        $desktopExe.VersionInfo.ProductVersion -ne $desktopVersion) {
        throw 'The finished installer or desktop executable version does not match the build.'
    }
    $out = Join-Path $project 'dist'
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    $installer = Join-Path $out 'Rill-Windows-x64-Setup.exe'
    Copy-Item -LiteralPath $setup.FullName -Destination $installer
    if ($env:TAURI_SIGNING_PRIVATE_KEY) {
        $signature = Get-Item -LiteralPath "$($setup.FullName).sig"
        if ($signature.LastWriteTimeUtc -lt $bundleStarted) { throw 'The installer signature was not rebuilt by this run.' }
        Copy-Item -LiteralPath $signature.FullName -Destination "$installer.sig"
    }
    Write-Output "Built Rill $desktopVersion for Windows x64."
    Get-FileHash -LiteralPath $installer, $stagedHost
} finally {
    foreach ($lock in $locks) { $lock.Dispose() }
}
