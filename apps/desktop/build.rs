// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Puts the languages into the program, builds the one part that has to be written in Swift, and gives the Windows
//! program its icon.

fn main() {
    languages();
    println!("cargo::rerun-if-changed=mac/lock.swift");
    println!("cargo::rerun-if-env-changed=WARBLE_CHANNEL");
    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    // Only a Mac has the compiler for this. Elsewhere, the code can still be checked, but not linked.
    if target == "macos" && cfg!(target_os = "macos") {
        swift();
    }
    if target == "windows" {
        icon();
        // The N editions of Windows come without these, and Warble should start there all the same.
        if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc") {
            for dll in ["mf.dll", "mfplat.dll", "mfreadwrite.dll"] {
                println!("cargo::rustc-link-arg-bins=/DELAYLOAD:{dll}");
            }
            println!("cargo::rustc-link-arg-bins=delayimp.lib");
        }
    }
}

fn languages() {
    println!("cargo::rerun-if-changed=languages");
    let dir = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it")).join("languages");
    let files = std::fs::read_dir(dir).expect("the languages are there").flatten().map(|f| f.path());
    let mut files: Vec<_> = files.filter(|f| f.extension().is_some_and(|e| e == "ftl")).collect();
    files.sort();
    let mut code = String::from("static LANGUAGES: &[(&str, &str)] = &[");
    for f in files {
        let name = f.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        code += &format!("({name:?}, include_str!({:?})),", f.display().to_string());
    }
    code += "];";
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets it"));
    std::fs::write(out.join("languages.rs"), code).expect("the list of languages can be written");
}

fn swift() {
    let out = std::env::var("OUT_DIR").expect("cargo sets it");
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        _ => "x86_64",
    };
    let done = std::process::Command::new("xcrun")
        .args(["swiftc", "-O", "-parse-as-library", "-emit-library", "-static", "-module-name", "WarbleLock"])
        .args([
            "-target",
            &format!("{arch}-apple-macos13.0"),
            "-o",
            &format!("{out}/libwarble_lock.a"),
            "mac/lock.swift",
        ])
        .status()
        .expect("Xcode's command line tools are needed");
    assert!(done.success(), "mac/lock.swift doesn't build");
    println!("cargo::rustc-link-search=native={out}");
    println!("cargo::rustc-link-lib=static=warble_lock");
    println!("cargo::rustc-link-search=native=/usr/lib/swift");
    for f in ["CryptoKit", "Foundation", "LocalAuthentication", "Security"] {
        println!("cargo::rustc-link-lib=framework={f}");
    }
}

fn icon() {
    println!("cargo::rerun-if-changed=assets/app");
    let dev = std::env::var("WARBLE_CHANNEL").is_ok_and(|c| c.eq_ignore_ascii_case("dev"));
    let (icon, name) =
        if dev { ("assets/app/dev/warble.ico", "Warble Dev") } else { ("assets/app/warble.ico", "Warble") };
    let mut r = winresource::WindowsResource::new();
    r.set_icon(icon).set("ProductName", name).set("FileDescription", name);
    r.set("LegalCopyright", "Copyright (C) The Warble Contributors");
    if let Err(e) = r.compile() {
        println!("cargo::warning=the program has no icon: {e}");
    }
}
