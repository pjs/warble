# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# Starts Warble for the first time on screens of several sizes and scales, and looks whether its window is all on them:
# `screens.ps1 <program> <folder>`. It changes the screen's settings, so it is only for GitHub's machines.
param([string]$program, [string]$out)
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw "this changes the screen's settings, so it only runs on GitHub's machines" }
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class Screen {
    [StructLayout(LayoutKind.Sequential)] public struct Box { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] struct Info { public int Size; public Box All, Work; public uint Flags; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct Mode {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Device;
        public ushort Spec, Driver, Size, Extra; public uint Fields;
        public int X, Y; public uint Turn, Fixed;
        public short Color, Duplex, YRes, TT, Collate;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Form;
        public ushort LogPixels; public uint Bits, W, H, Flags, Hz;
        public uint A, B, C, D, E, F, G, I;
    }
    delegate bool See(IntPtr window, IntPtr more);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
    [DllImport("user32.dll")] static extern bool EnumWindows(See see, IntPtr more);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr w, StringBuilder s, int n);
    [DllImport("user32.dll")] static extern IntPtr MonitorFromPoint(long p, uint how);
    [DllImport("user32.dll")] static extern bool GetMonitorInfo(IntPtr m, ref Info i);
    [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr w);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr w, int what, out Box b, int size);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern bool EnumDisplaySettings(string d, int n, ref Mode m);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int ChangeDisplaySettings(ref Mode m, uint flags);
    [DllImport("user32.dll")] static extern int GetDisplayConfigBufferSizes(uint f, out uint paths, out uint modes);
    [DllImport("user32.dll")] static extern int QueryDisplayConfig(uint f, ref uint np, byte[] p, ref uint nm, byte[] m, IntPtr t);
    [DllImport("user32.dll")] static extern int DisplayConfigGetDeviceInfo(byte[] p);
    [DllImport("user32.dll")] static extern int DisplayConfigSetDeviceInfo(byte[] p);

    public static void Real() { SetThreadDpiAwarenessContext(new IntPtr(-4)); }
    static Mode New() { var m = new Mode(); m.Size = (ushort)Marshal.SizeOf(typeof(Mode)); return m; }
    public static string[] Sizes() {
        var all = new SortedSet<string>(); var m = New();
        for (int i = 0; EnumDisplaySettings(null, i, ref m); i++) all.Add(m.W + "x" + m.H);
        var s = new string[all.Count]; all.CopyTo(s); return s;
    }
    public static int Size(uint w, uint h) {
        var m = New(); EnumDisplaySettings(null, -1, ref m);
        m.W = w; m.H = h; m.Fields = 0x80000 | 0x100000;
        return ChangeDisplaySettings(ref m, 0);
    }
    static byte[] Head(int type, int size) {
        uint np, nm; GetDisplayConfigBufferSizes(2, out np, out nm);
        byte[] p = new byte[72 * np], m = new byte[64 * nm];
        int r = QueryDisplayConfig(2, ref np, p, ref nm, m, IntPtr.Zero);
        if (r != 0 || np == 0) throw new Exception("no screen is told of: " + r);
        var b = new byte[size];
        BitConverter.GetBytes(type).CopyTo(b, 0); BitConverter.GetBytes(size).CopyTo(b, 4);
        Array.Copy(p, 0, b, 8, 12);
        return b;
    }
    static readonly int[] Steps = { 100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500 };
    /// There is no official way to do this. It is how Windows' own settings do it.
    public static string Scale(int percent) {
        var g = Head(-3, 32); int r = DisplayConfigGetDeviceInfo(g);
        if (r != 0) return "can't be read: " + r;
        int min = BitConverter.ToInt32(g, 20), max = BitConverter.ToInt32(g, 28), to = Array.IndexOf(Steps, percent) + min;
        if (to > max) return "goes only to " + Steps[max - min] + " %";
        var s = Head(-4, 24); BitConverter.GetBytes(to).CopyTo(s, 20);
        r = DisplayConfigSetDeviceInfo(s);
        return r == 0 ? "" : "can't be set: " + r;
    }
    public static int[] Work() {
        var i = new Info(); i.Size = Marshal.SizeOf(typeof(Info));
        GetMonitorInfo(MonitorFromPoint(0, 1), ref i);
        return new[] { i.Work.L, i.Work.T, i.Work.R, i.Work.B, i.All.R, i.All.B };
    }
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr w, IntPtr after, int x, int y, int cx, int cy, uint how);
    [StructLayout(LayoutKind.Sequential)] struct Bar { public int Size; public IntPtr W; public uint Call, Edge; public Box B; public IntPtr More; }
    [DllImport("shell32.dll")] static extern IntPtr SHAppBarMessage(uint what, ref Bar b);
    /// A second bar at the left (0) or the top (1) takes its room as the taskbar does.
    public static void Dock(IntPtr w, uint edge, int thick) {
        var b = new Bar { W = w, Call = 0x8001, Edge = edge }; b.Size = Marshal.SizeOf(typeof(Bar));
        SHAppBarMessage(0, ref b);
        b.B = edge == 0 ? new Box { R = thick, B = 1080 } : new Box { R = 1920, B = thick };
        SHAppBarMessage(2, ref b);
        SHAppBarMessage(3, ref b);
        SetWindowPos(w, IntPtr.Zero, b.B.L, b.B.T, b.B.R - b.B.L, b.B.B - b.B.T, 0x14);
    }
    public static void Undock(IntPtr w) {
        var b = new Bar { W = w }; b.Size = Marshal.SizeOf(typeof(Bar));
        SHAppBarMessage(1, ref b);
    }
    static IntPtr last;
    public static bool Move(int x, int y, int w, int h) { return SetWindowPos(last, IntPtr.Zero, x, y, w, h, 0x14); }
    public static int[] Window(uint pid) {
        int[] found = null;
        EnumWindows((w, _) => {
            uint p; GetWindowThreadProcessId(w, out p);
            var s = new StringBuilder(200); GetWindowText(w, s, 200);
            Box b;
            if (p == pid && IsWindowVisible(w) && s.Length > 0 && DwmGetWindowAttribute(w, 9, out b, 16) == 0) {
                found = new[] { b.L, b.T, b.R, b.B, (int)GetDpiForWindow(w) };
                last = w;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }
}
'@
[Screen]::Real()
New-Item $out -ItemType Directory -Force | Out-Null
Write-Host "sizes there are: $([Screen]::Sizes() -join ' ')"
$bad = 0
foreach ($try in '1024x768 100', '1366x768 100', '1366x768 125', '1920x1080 100', '1920x1080 125', '1920x1080 150') {
    $size, $percent = $try.Split(' ')
    $w, $h = $size.Split('x')
    [void][Screen]::Scale(100)
    $r = [Screen]::Size($w, $h)
    if ($r -ne 0) { Write-Host "--   $size can't be set: $r"; continue }
    Start-Sleep 2
    $why = [Screen]::Scale([int]$percent)
    if ($why) { Write-Host "--   $size at $percent %: the scale $why"; continue }
    Start-Sleep 3
    $env:WARBLE_DIR = Join-Path ([IO.Path]::GetTempPath()) "warble-$([Guid]::NewGuid())"
    $env:WARBLE_INSIDE = '1'
    $p = Start-Process $program -PassThru
    $at = $null
    foreach ($n in 1..150) { Start-Sleep -Milliseconds 200; if ($at = [Screen]::Window($p.Id)) { break } }
    Start-Sleep 3
    $at = [Screen]::Window($p.Id)
    $k = [Screen]::Work()
    $fits = $at -and $at[0] -ge $k[0] -and $at[1] -ge $k[1] -and $at[2] -le $k[2] -and $at[3] -le $k[3]
    if (-not $fits) { $bad++ }
    $says = if ($fits) { 'ok  ' } else { 'MISS' }
    Write-Host "$says $size at $percent %: the window is at $($at[0..3] -join ', ') with $($at[4]) dpi, the room is $($k[0..3] -join ', ')"
    $image = New-Object System.Drawing.Bitmap $k[4], $k[5]
    $g = [System.Drawing.Graphics]::FromImage($image)
    $g.CopyFromScreen(0, 0, 0, 0, $image.Size)
    $image.Save((Join-Path $out "screen-$size-$percent.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $image.Dispose()
    Stop-Process $p -Force
    Start-Sleep 1
}

function Start-It {
    $p = Start-Process $program -PassThru
    foreach ($n in 1..150) { Start-Sleep -Milliseconds 200; if ([Screen]::Window($p.Id)) { break } }
    Start-Sleep 3
    return $p
}
function Stop-It($p) {
    Start-Process $program quit -Wait
    if (-not $p.WaitForExit(15000)) { Write-Host 'it did not end'; Stop-Process $p -Force }
}

# The place from the last time, on a screen as many laptops have it. Then with a second bar at the top, and at the left.
[void][Screen]::Scale(100); [void][Screen]::Size(1920, 1080); Start-Sleep 2; [void][Screen]::Scale(150); Start-Sleep 3
Add-Type -AssemblyName System.Windows.Forms
foreach ($side in 'bottom', 'top', 'left') {
    $bar = $null
    if ($side -ne 'bottom') {
        $bar = New-Object System.Windows.Forms.Form -Property @{ FormBorderStyle = 'None'; ShowInTaskbar = $false; BackColor = 'DarkBlue' }
        $bar.Show()
        [Screen]::Dock($bar.Handle, $(if ($side -eq 'left') { 0 } else { 1 }), 84)
        Start-Sleep 2
    }
    $r = [Screen]::Work()
    $env:WARBLE_DIR = Join-Path ([IO.Path]::GetTempPath()) "warble-$([Guid]::NewGuid())"
    $p = Start-It
    $at = [Screen]::Window($p.Id); $k = [Screen]::Work()
    $fits = $at[0] -ge $k[0] -and $at[1] -ge $k[1] -and $at[2] -le $k[2] -and $at[3] -le $k[3]
    if (-not $fits) { $bad++ }
    Write-Host "$(if ($fits) { 'ok  ' } else { 'MISS' }) taskbar ${side}: the first window is at $($at[0..3] -join ', '), the room is $($k[0..3] -join ', ')"
    # Where, how large, and whether it has to stay there.
    $places = @(@('as an earlier version left it', 76, 76, 1800, 1008, $false), @('far down', 300, 500, 1400, 900, $false),
        @('far to the right', 900, 100, 1400, 800, $false), @('within', 200, 150, 1400, 800, $true),
        @('a little too far down', 200, ($r[3] - 790), 1400, 800, $true))
    foreach ($q in $places) {
        [void][Screen]::Window($p.Id)
        [void][Screen]::Move($q[1], $q[2], $q[3], $q[4])
        Start-Sleep 2
        $was = [Screen]::Window($p.Id)
        Stop-It $p
        $p = Start-It
        $at = [Screen]::Window($p.Id); $k = [Screen]::Work()
        # To the side, Warble leaves up to 12 points outside as they are. That is 18 pixels here, at 150 %.
        $fits = $at[0] -ge $k[0] - 18 -and $at[1] -ge $k[1] -and $at[2] -le $k[2] + 18 -and $at[3] -le $k[3]
        $same = -not (0..3 | Where-Object { [Math]::Abs($at[$_] - $was[$_]) -gt 2 })
        $good = if ($q[5]) { $same } else { $fits }
        if (-not $good) { $bad++ }
        Write-Host "$(if ($good) { 'ok  ' } else { 'MISS' }) taskbar ${side}, $($q[0]): from $($was[0..3] -join ', ') to $($at[0..3] -join ', '), the room is $($k[0..3] -join ', ')"
    }
    Stop-It $p
    if ($bar) { [Screen]::Undock($bar.Handle); $bar.Close(); Start-Sleep 2 }
}
exit [int]($bad -gt 0)
