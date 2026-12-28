# Removes the per-user installation, shortcuts and protocol/file associations.
# User data in %APPDATA%\SoundLink is kept.
$ErrorActionPreference = "Stop"
# A running player locks SoundLink.exe inside the install folder.
Get-Process SoundLink -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

$installDir = Join-Path $env:LOCALAPPDATA "Programs\SoundLink"
$classes = "HKCU:\Software\Classes"

function Get-KeyDefault([string]$path) {
    if (-not (Test-Path $path)) { return $null }
    (Get-ItemProperty -Path $path -ErrorAction SilentlyContinue).'(Default)'
}

function Test-OurValue([string]$value) {
    if (-not $value) { return $false }
    $lower = $value.ToLowerInvariant()
    # Ordinal compare: -like would treat brackets in %LOCALAPPDATA% as wildcards.
    return $lower.Contains($installDir.ToLowerInvariant()) -or $lower.Contains("soundlink.exe")
}

# Another player may have taken the association over since we installed it, so a
# key is only removed while its registration still points at our executable.
function Test-OurKey([string]$path) {
    $command = Get-KeyDefault (Join-Path $path "shell\open\command")
    if ($command) { return Test-OurValue $command }
    $default = Get-KeyDefault $path
    return $default -eq "SoundLink.Config" -or (Test-OurValue $default)
}

foreach ($key in @("$classes\soundlink", "$classes\.link", "$classes\.lp", "$classes\SoundLink.Config")) {
    if (-not (Test-Path $key)) { continue }
    if (Test-OurKey $key) { Remove-Item $key -Recurse -Force }
    else { Write-Host "Чужая ассоциация, оставляем: $key" }
}

# Entry in "Установленные приложения".
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\SoundLink"
if (Test-Path $uninstallKey) { Remove-Item $uninstallKey -Recurse -Force }

if (Test-Path $installDir) {
    try {
        # Includes the copied uninstall.ps1.
        Remove-Item $installDir -Recurse -Force
    } catch {
        # Started from installDir, this script cannot delete the file it runs from:
        # empty the folder and report the single leftover instead of failing here.
        Get-ChildItem $installDir -Force |
            Where-Object { $_.FullName -ne $PSCommandPath } |
            Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
        Write-Warning "Удалите вручную $installDir: отсюда запущен $PSCommandPath"
    }
}

$shortcutPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\SoundLink.lnk"
if (Test-Path $shortcutPath) { Remove-Item $shortcutPath -Force }
Write-Host "SoundLink удалён. Данные в %APPDATA%\SoundLink не тронуты."
