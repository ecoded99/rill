[CmdletBinding()]
param([string]$BuildDirectory = (Join-Path $env:LOCALAPPDATA 'RillTarget'))

$ErrorActionPreference = 'Stop'
$project = Split-Path $PSScriptRoot -Parent
Set-Location -LiteralPath $project
if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = $BuildDirectory }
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
Copy-Item -LiteralPath (Join-Path $env:CARGO_TARGET_DIR 'release/rill-host.exe') -Destination (Join-Path $sidecar 'rill-host-x86_64-pc-windows-msvc.exe')

Set-Location -LiteralPath (Join-Path $project 'desktop')
npm.cmd ci --no-audit --no-fund
if ($LASTEXITCODE) { exit $LASTEXITCODE }
npm.cmd run tauri build -- --bundles nsis
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$setup = Get-ChildItem (Join-Path $env:CARGO_TARGET_DIR 'release/bundle/nsis') -Filter '*.exe' |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $setup) { throw 'The NSIS installer was not generated.' }
$out = Join-Path $project 'dist'
New-Item -ItemType Directory -Force -Path $out | Out-Null
Copy-Item -LiteralPath $setup.FullName -Destination (Join-Path $out 'Rill-Windows-x64-Setup.exe')
