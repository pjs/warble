# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# Small copies of the pictures in a folder, for `show.sh`: `small.ps1 <from> <to>`.
param([string]$from, [string]$to)
Add-Type -AssemblyName System.Drawing
foreach ($f in Get-ChildItem $from -Filter *.png) {
    try {
        $p = [System.Drawing.Image]::FromFile($f.FullName)
        $s = [Math]::Min(1, 1100 / [Math]::Max($p.Width, $p.Height))
        $b = New-Object System.Drawing.Bitmap $p, ([int]($p.Width * $s)), ([int]($p.Height * $s))
        $b.Save((Join-Path $to ($f.BaseName + '.jpg')), [System.Drawing.Imaging.ImageFormat]::Jpeg)
        $b.Dispose(); $p.Dispose()
    } catch { Write-Host "no small copy of $($f.Name): $_" }
}
