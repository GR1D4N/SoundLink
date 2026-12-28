# Builds the release executable and copies it to dist\SoundLink.exe.
param(
    [switch]$Debug
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if ($Debug) {
        cargo build
        $exe = Join-Path $root "target\debug\SoundLink.exe"
    } else {
        cargo build --release
        $exe = Join-Path $root "target\release\SoundLink.exe"
    }
    # cargo communicates failures through its exit code and stderr, which
    # $ErrorActionPreference does not turn into a terminating error.
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
    if (-not (Test-Path $exe)) { throw "Не найден $exe" }
    New-Item -ItemType Directory -Force (Join-Path $root "dist") | Out-Null
    Copy-Item $exe (Join-Path $root "dist\SoundLink.exe") -Force
    Write-Host "Готово: dist\SoundLink.exe"
} finally {
    Pop-Location
}
