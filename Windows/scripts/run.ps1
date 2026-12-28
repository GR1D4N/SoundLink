# Runs SoundLink from sources (release by default).
param(
    [switch]$Debug
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if ($Debug) { cargo run } else { cargo run --release }
} finally {
    Pop-Location
}
