# Installs SoundLink into %LOCALAPPDATA%\Programs\SoundLink, registers the
# soundlink:// protocol and the .link file association for the current user.
param(
    [switch]$NoBuild
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if (-not $NoBuild) {
    & (Join-Path $PSScriptRoot "build.ps1")
}
$exe = Join-Path $root "dist\SoundLink.exe"
if (-not (Test-Path $exe)) { throw "Сначала соберите приложение: scripts\build.ps1" }

$installDir = Join-Path $env:LOCALAPPDATA "Programs\SoundLink"
New-Item -ItemType Directory -Force $installDir | Out-Null
$target = Join-Path $installDir "SoundLink.exe"
# A running SoundLink.exe keeps the file locked and Copy-Item would fail.
Get-Process SoundLink -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300
Copy-Item $exe $target -Force

$icon = Join-Path $installDir "SoundLink.ico"
Copy-Item (Join-Path $root "assets\icon.ico") $icon -Force

# The uninstaller is copied next to the executable so that "Uninstall" from the
# settings app keeps working after this repository is gone.
$uninstallScript = Join-Path $installDir "uninstall.ps1"
Copy-Item (Join-Path $PSScriptRoot "uninstall.ps1") $uninstallScript -Force

# Start-menu shortcut.
$startMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$shortcutPath = Join-Path $startMenu "SoundLink.lnk"
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($shortcutPath)
$shortcut.TargetPath = $target
$shortcut.WorkingDirectory = $installDir
$shortcut.IconLocation = "$icon,0"
$shortcut.Description = "SoundLink"
$shortcut.Save()

# soundlink:// deep links.
$classes = "HKCU:\Software\Classes"
New-Item -Path "$classes\soundlink" -Force | Out-Null
Set-ItemProperty -Path "$classes\soundlink" -Name "(Default)" -Value "URL:SoundLink Protocol"
Set-ItemProperty -Path "$classes\soundlink" -Name "URL Protocol" -Value ""
New-Item -Path "$classes\soundlink\DefaultIcon" -Force | Out-Null
Set-ItemProperty -Path "$classes\soundlink\DefaultIcon" -Name "(Default)" -Value "$icon,0"
New-Item -Path "$classes\soundlink\shell\open\command" -Force | Out-Null
Set-ItemProperty -Path "$classes\soundlink\shell\open\command" -Name "(Default)" -Value "`"$target`" `"%1`""

# .link / legacy .lp config association.
foreach ($ext in @(".link", ".lp")) {
    New-Item -Path "$classes\$ext" -Force | Out-Null
    Set-ItemProperty -Path "$classes\$ext" -Name "(Default)" -Value "SoundLink.Config"
}
New-Item -Path "$classes\SoundLink.Config" -Force | Out-Null
Set-ItemProperty -Path "$classes\SoundLink.Config" -Name "(Default)" -Value "SoundLink Config"
New-Item -Path "$classes\SoundLink.Config\DefaultIcon" -Force | Out-Null
Set-ItemProperty -Path "$classes\SoundLink.Config\DefaultIcon" -Name "(Default)" -Value "$icon,0"
New-Item -Path "$classes\SoundLink.Config\shell\open\command" -Force | Out-Null
Set-ItemProperty -Path "$classes\SoundLink.Config\shell\open\command" -Name "(Default)" -Value "`"$target`" `"%1`""

# "Установленные приложения" entry (HKCU, no admin rights needed).
$uninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\SoundLink"
New-Item -Path $uninstallKey -Force | Out-Null
Set-ItemProperty -Path $uninstallKey -Name "DisplayName" -Value "SoundLink"
Set-ItemProperty -Path $uninstallKey -Name "DisplayVersion" -Value "1.0.0"
Set-ItemProperty -Path $uninstallKey -Name "Publisher" -Value "SoundLink"
Set-ItemProperty -Path $uninstallKey -Name "UninstallString" `
    -Value "powershell.exe -ExecutionPolicy Bypass -File `"$uninstallScript`""
Set-ItemProperty -Path $uninstallKey -Name "DisplayIcon" -Value "$icon,0"
Set-ItemProperty -Path $uninstallKey -Name "NoModify" -Value 1 -Type DWord
Set-ItemProperty -Path $uninstallKey -Name "NoRepair" -Value 1 -Type DWord
# EstimatedSize is measured in kilobytes.
$estimatedSize = [int][math]::Ceiling((Get-Item $target).Length / 1KB)
Set-ItemProperty -Path $uninstallKey -Name "EstimatedSize" -Value $estimatedSize -Type DWord

Write-Host "Установлено: $target"
Write-Host "Зарегистрированы: soundlink://, .link, запись в «Установленных приложениях»"
