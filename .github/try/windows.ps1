# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# Hands for an app on Windows: a line of JSON in, a line of JSON out. See `use.py`. It is for the PowerShell that comes
# with Windows.
$ErrorActionPreference = 'Stop'
$utf8 = New-Object System.Text.UTF8Encoding $false
[Console]::InputEncoding = $utf8
[Console]::OutputEncoding = $utf8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class Hand {
    [StructLayout(LayoutKind.Sequential)] struct Key { public ushort Vk, Scan; public uint Flags, Time; public IntPtr Extra; }
    // As big as the one for the mouse, which Windows wants to see.
    [StructLayout(LayoutKind.Explicit, Size = 40)] struct Input { [FieldOffset(0)] public uint Type; [FieldOffset(8)] public Key Key; }
    delegate bool See(IntPtr window, IntPtr more);
    [DllImport("user32.dll")] static extern uint SendInput(uint n, Input[] all, int size);
    [DllImport("user32.dll")] static extern bool EnumWindows(See see, IntPtr more);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr w, StringBuilder s, int n);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr w);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr w, int how);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr w);
    [DllImport("user32.dll")] static extern bool BringWindowToTop(IntPtr w);
    [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool on);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr w, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();

    static void Send(ushort vk, ushort scan, uint flags) {
        var i = new Input { Type = 1, Key = new Key { Vk = vk, Scan = scan, Flags = flags } };
        if (SendInput(1, new[] { i }, Marshal.SizeOf(typeof(Input))) != 1) throw new Exception("Windows took no key");
        System.Threading.Thread.Sleep(8);
    }
    public static void Press(ushort[] keys) {
        foreach (var k in keys) Send(k, 0, 0);
        for (int i = keys.Length - 1; i >= 0; i--) Send(keys[i], 0, 2);
    }
    public static void Write(string text) { foreach (var c in text) { Send(0, c, 4); Send(0, c, 6); } }
    public static IntPtr[] Windows(uint pid) {
        var all = new List<IntPtr>();
        EnumWindows((w, _) => {
            uint p; GetWindowThreadProcessId(w, out p);
            var s = new StringBuilder(200); GetWindowText(w, s, 200);
            if (p == pid && IsWindowVisible(w) && s.Length > 0) all.Add(w);
            return true;
        }, IntPtr.Zero);
        return all.ToArray();
    }
    public static bool Front(IntPtr w) {
        for (int i = 0; i < 4 && GetForegroundWindow() != w; i++) {
            var name = new StringBuilder(200);
            GetClassName(GetForegroundWindow(), name, 200);
            // The start menu and the search keep every key for themselves until they are closed.
            if (name.ToString() == "Windows.UI.Core.CoreWindow") { Press(new ushort[] { 0x1B }); System.Threading.Thread.Sleep(400); }
            // Windows only lets a program do this that was just given a key, or that shares its keys with the one in front.
            Press(new ushort[] { 0x87 });
            uint p; uint other = GetWindowThreadProcessId(GetForegroundWindow(), out p), me = GetCurrentThreadId();
            bool shares = other != 0 && other != me && AttachThreadInput(me, other, true);
            if (IsIconic(w)) ShowWindow(w, 9);
            BringWindowToTop(w);
            SetForegroundWindow(w);
            if (shares) AttachThreadInput(me, other, false);
            System.Threading.Thread.Sleep(200);
        }
        return GetForegroundWindow() == w;
    }
}
'@
[void][Hand]::SetProcessDPIAware()

$A = [System.Windows.Automation.AutomationElement]
$T = [System.Windows.Automation.ControlType]
$roles = @{ button = @($T::Button, $T::CheckBox, $T::RadioButton, $T::SplitButton); field = @($T::Edit, $T::Document) }
$keys = @{ cmd = 0x11; ctrl = 0x11; shift = 0x10; alt = 0x12; enter = 0x0D; escape = 0x1B; tab = 0x09; ',' = 0xBC }

function All([int]$id, $condition) {
    foreach ($w in [Hand]::Windows($id)) {
        $top = $A::FromHandle($w)
        foreach ($e in $top.FindAll([System.Windows.Automation.TreeScope]::Subtree, $condition)) { $e }
    }
}

function Find($c) {
    $condition = [System.Windows.Automation.Condition]::TrueCondition
    if (-not $c.part) { $condition = New-Object System.Windows.Automation.PropertyCondition $A::NameProperty, $c.name }
    foreach ($e in (All $c.pid $condition)) {
        try {
            $now = $e.Current
            if ($c.part -and -not $now.Name.Contains($c.name)) { continue }
            if ($c.role -and $roles[$c.role] -notcontains $now.ControlType) { continue }
            return $e
        } catch [System.Windows.Automation.ElementNotAvailableException] { continue }
    }
}

function Press($e) {
    $p = $null
    if ($e.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$p)) { $p.Invoke(); return 'invoke' }
    if ($e.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$p)) { $p.Toggle(); return 'toggle' }
    if ($e.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$p)) { $p.Select(); return 'select' }
    if ($e.TryGetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern, [ref]$p)) { $p.Expand(); return 'expand' }
    return $null
}

function Answer($c) {
    switch ($c.do) {
        'tree' {
            $lines = foreach ($e in (All $c.pid ([System.Windows.Automation.Condition]::TrueCondition))) {
                try { if ($e.Current.Name) { "$($e.Current.ControlType.ProgrammaticName -replace '^ControlType\.'): $($e.Current.Name)" } } catch { }
            }
            return @{ tree = @($lines) }
        }
        'has' { return @{ ok = $null -ne (Find $c) } }
        'press' {
            $e = Find $c
            if ($null -eq $e) { return @{ ok = $false } }
            if ($c.role -eq 'field') { $e.SetFocus(); return @{ ok = $true } }
            $how = Press $e
            return @{ ok = $null -ne $how; how = $how }
        }
        'window' { return @{ ok = @([Hand]::Windows($c.pid)).Count -gt 0 } }
        'front' {
            $w = @([Hand]::Windows($c.pid))
            return @{ ok = $w.Count -gt 0 -and [Hand]::Front($w[0]) }
        }
        'type' { [Hand]::Write($c.text); return @{ ok = $true } }
        'key' {
            $codes = foreach ($k in $c.keys.Split('+')) { if ($keys.ContainsKey($k)) { $keys[$k] } else { [int][char]$k.ToUpper() } }
            [Hand]::Press([uint16[]]@($codes))
            return @{ ok = $true }
        }
        'elsewhere' {
            # Something that isn't Warble, as a game would be.
            if ($null -eq $script:other -or $script:other.HasExited) {
                $script:other = New-Object System.Diagnostics.Process
                $script:other.StartInfo.FileName = 'charmap.exe'
                [void]$script:other.Start()
                [void]$script:other.WaitForInputIdle(5000)
                Start-Sleep -Milliseconds 500
            }
            $w = @([Hand]::Windows($script:other.Id))
            return @{ ok = $w.Count -gt 0 -and [Hand]::Front($w[0]) }
        }
        'files' {
            $list = New-Object System.Collections.Specialized.StringCollection
            [void]$list.Add($c.path)
            [System.Windows.Forms.Clipboard]::SetFileDropList($list)
            return @{ ok = $true }
        }
        'clip' { return @{ text = [System.Windows.Forms.Clipboard]::GetText() } }
        'shot' {
            $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
            $image = New-Object System.Drawing.Bitmap $b.Width, $b.Height
            $g = [System.Drawing.Graphics]::FromImage($image)
            $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
            $image.Save($c.path, [System.Drawing.Imaging.ImageFormat]::Png)
            $g.Dispose(); $image.Dispose()
            return @{ ok = $true }
        }
        default { return @{ error = "there is no $($c.do)" } }
    }
}

while ($null -ne ($line = [Console]::In.ReadLine())) {
    $began = [Diagnostics.Stopwatch]::StartNew()
    try { $said = Answer (ConvertFrom-Json $line) } catch { $said = @{ error = "$_" } }
    $said['ms'] = $began.ElapsedMilliseconds
    [Console]::Out.WriteLine((ConvertTo-Json $said -Compress -Depth 4))
    [Console]::Out.Flush()
}
