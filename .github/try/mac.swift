// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

// Hands for an app on a Mac: a line of JSON in, a line of JSON out. See `use.py`.

import AppKit
import ApplicationServices
import Carbon

func get(_ e: AXUIElement, _ what: String) -> AnyObject? {
    var v: AnyObject?
    return AXUIElementCopyAttributeValue(e, what as CFString, &v) == .success ? v : nil
}

func name(_ e: AXUIElement) -> String {
    for a in [kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute, kAXPlaceholderValueAttribute] {
        if let s = get(e, a) as? String, !s.isEmpty { return s }
    }
    return ""
}

let roles = ["button": ["AXButton", "AXCheckBox", "AXMenuButton", "AXPopUpButton"], "field": ["AXTextField", "AXTextArea"],
             "menu": ["AXMenuItem"]]

/// Goes over everything in the app until it is told to stop.
@discardableResult
func walk(_ e: AXUIElement, _ deep: Int = 0, _ see: (AXUIElement, String, String) -> Bool) -> Bool {
    if deep > 60 { return false }
    if see(e, name(e), get(e, kAXRoleAttribute) as? String ?? "") { return true }
    for k in get(e, kAXChildrenAttribute) as? [AXUIElement] ?? [] where walk(k, deep + 1, see) { return true }
    return false
}

func windows(_ pid: pid_t) -> [[String: Any]] {
    let all = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    return all.filter { ($0[kCGWindowOwnerPID as String] as? pid_t) == pid && ($0[kCGWindowLayer as String] as? Int) == 0 }
}

let keys: [String: CGKeyCode] = [
    "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11, "q": 12, "w": 13, "l": 37, "k": 40, ",": 43,
    "m": 46, "n": 45, "enter": 36, "tab": 48, "escape": 53, ";": 41,
]

func press(_ text: String) -> Bool {
    let parts = text.split(separator: "+").map(String.init)
    // A number is the place of a key, whatever the layout writes with it.
    guard let last = parts.last, let code = keys[last] ?? CGKeyCode(last) else { return false }
    var flags: CGEventFlags = []
    for p in parts.dropLast() {
        flags.insert(["cmd": .maskCommand, "shift": .maskShift, "alt": .maskAlternate, "ctrl": .maskControl][p] ?? [])
    }
    for down in [true, false] {
        let e = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)
        e?.flags = flags
        e?.post(tap: .cghidEventTap)
        usleep(20_000)
    }
    return true
}

func run(_ c: [String: Any]) -> [String: Any] {
    let pid = pid_t(c["pid"] as? Int ?? 0), app = AXUIElementCreateApplication(pid)
    switch c["do"] as? String ?? "" {
    case "may":
        return ["control": AXIsProcessTrusted(), "pictures": CGPreflightScreenCaptureAccess(), "listen": CGPreflightListenEventAccess()]
    case "tree":
        var out: [String] = []
        walk(app) { _, n, r in if !n.isEmpty { out.append("\(r): \(n.prefix(100))") }; return false }
        return ["tree": out]
    case let what where what == "has" || what == "press":
        let (want, part, kind) = (c["name"] as? String ?? "", c["part"] as? Bool ?? false, c["role"] as? String ?? "")
        var found: AXUIElement?
        walk(app) { e, n, r in
            if (n == want || part && n.contains(want)) && (roles[kind]?.contains(r) ?? true) { found = e }
            return found != nil
        }
        guard let e = found else { return ["ok": false] }
        if what == "has" { return ["ok": true] }
        if kind == "field" {
            return ["ok": AXUIElementSetAttributeValue(e, kAXFocusedAttribute as CFString, kCFBooleanTrue) == .success]
        }
        let r = AXUIElementPerformAction(e, kAXPressAction as CFString)
        return ["ok": r == .success, "code": r.rawValue]
    case "fill":
        var field: AXUIElement?
        walk(app) { e, _, r in
            if r == "AXTextField" || r == "AXSecureTextField" { field = e }
            return field != nil
        }
        guard let f = field else { return ["ok": false] }
        AXUIElementSetAttributeValue(f, kAXFocusedAttribute as CFString, kCFBooleanTrue)
        let r = AXUIElementSetAttributeValue(f, kAXValueAttribute as CFString, (c["text"] as? String ?? "") as CFString)
        return ["ok": r == .success, "code": r.rawValue]
    case "state":
        guard let w = get(app, kAXMainWindowAttribute) ?? get(app, kAXFocusedWindowAttribute) else { return ["ok": false] }
        let e = w as! AXUIElement
        return ["ok": true, "full": get(e, "AXFullScreen") as? Bool ?? false, "small": get(e, kAXMinimizedAttribute) as? Bool ?? false]
    case "window": return ["ok": !windows(pid).isEmpty, "windows": windows(pid).count]
    case "front":
        let a = NSRunningApplication(processIdentifier: pid)
        a?.activate()
        usleep(300_000)
        return ["ok": NSWorkspace.shared.frontmostApplication?.processIdentifier == pid]
    case "type":
        for ch in c["text"] as? String ?? "" {
            let u = Array(String(ch).utf16)
            for down in [true, false] {
                let e = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: down)
                e?.flags = []
                e?.keyboardSetUnicodeString(stringLength: u.count, unicodeString: u)
                e?.post(tap: .cghidEventTap)
            }
            usleep(8_000)
        }
        return ["ok": true]
    case "key": return ["ok": press(c["keys"] as? String ?? "")]
    case "layout":
        let id = c["id"] as? String ?? ""
        let all = TISCreateInputSourceList([kTISPropertyInputSourceID as String: id] as CFDictionary, true)?.takeRetainedValue() as? [TISInputSource]
        guard let s = all?.first else { return ["ok": false] }
        return ["on": TISEnableInputSource(s), "ok": TISSelectInputSource(s) == noErr]
    case "elsewhere":
        // Something that isn't Warble, as a game would be.
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        p.arguments = ["-a", "TextEdit"]
        try? p.run()
        p.waitUntilExit()
        usleep(1_000_000)
        return ["ok": NSWorkspace.shared.frontmostApplication?.processIdentifier != pid]
    case "clip": return ["text": NSPasteboard.general.string(forType: .string) ?? ""]
    case "shot":
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
        p.arguments = ["-x", c["path"] as? String ?? ""]
        try? p.run()
        p.waitUntilExit()
        return ["ok": p.terminationStatus == 0]
    case let other: return ["error": "there is no \(other)"]
    }
}

while let line = readLine() {
    let began = Date()
    let c = (try? JSONSerialization.jsonObject(with: Data(line.utf8))) as? [String: Any] ?? [:]
    var out = run(c)
    // What the system tells apps about the others only arrives while this turns.
    RunLoop.current.run(until: Date())
    out["ms"] = Int(Date().timeIntervalSince(began) * 1000)
    print(String(data: try! JSONSerialization.data(withJSONObject: out), encoding: .utf8)!)
    fflush(stdout)
}
