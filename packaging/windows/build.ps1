# Builds the desktop app and its Windows installer, and prints the installer's
# path. Needs NSIS 3 (winget install NSIS.NSIS).

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..").Path

$makensis = @(
    (Get-Command makensis -ErrorAction SilentlyContinue).Source
    "${env:ProgramFiles(x86)}\NSIS\makensis.exe"
    "$env:LOCALAPPDATA\tauri\NSIS\makensis.exe" # downloaded by Tauri
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $makensis) {
    throw 'NSIS was not found. Install it with: winget install NSIS.NSIS'
}

$target = 'x86_64-pc-windows-msvc'
$savedFlags = $env:RUSTFLAGS
Push-Location $root
try {
    # Link the C runtime statically, so the app also starts on computers
    # without the Visual C++ redistributable.
    $env:RUSTFLAGS = "$savedFlags -C target-feature=+crt-static".Trim()
    cargo build --release --locked -p susuharai-gui --target $target
    if ($LASTEXITCODE) { throw 'cargo build failed' }

    $metadata = cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
    if ($LASTEXITCODE) { throw 'cargo metadata failed' }
} finally {
    $env:RUSTFLAGS = $savedFlags
    Pop-Location
}

$version = ($metadata.packages | Where-Object name -EQ 'susuharai-gui').version
$exe = Join-Path $metadata.target_directory "$target\release\susuharai-gui.exe"
$outDir = Join-Path $root 'target\installer'
$installer = Join-Path $outDir "susuharai-$version-x64-setup.exe"
New-Item -ItemType Directory -Force $outDir | Out-Null

& $makensis /V2 /WX /INPUTCHARSET UTF8 "/DVERSION=$version" "/DAPP_EXE=$exe" `
    "/DOUT_FILE=$installer" "$PSScriptRoot\installer.nsi"
if ($LASTEXITCODE) { throw 'makensis failed' }
$installer
