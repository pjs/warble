# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# GitHub's Windows starts with the questions of a new computer over everything. This answers them, so the desktop is there.
$at = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OOBE'
New-Item $at -Force | Out-Null
Set-ItemProperty $at DisablePrivacyExperience 1 -Type DWord
$names = 'WWAHost', 'CloudExperienceHost', 'CloudExperienceHostBroker', 'UserOOBEBroker', 'SystemSettings'
foreach ($try in 1..5) {
    $found = @(Get-Process $names -ErrorAction SilentlyContinue)
    Write-Host "in the way: $($found.ProcessName -join ', ')"
    $found | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep 2
}
Get-Process | Where-Object MainWindowTitle | ForEach-Object { Write-Host "a window: $($_.ProcessName), $($_.MainWindowTitle)" }
# Its own window belongs to this program, but others of it are only in the way.
Get-Process wsl, wslhost, WindowsTerminal -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
(New-Object -ComObject Shell.Application).MinimizeAll()
Get-Process StartMenuExperienceHost, SearchHost -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep 2
exit 0
