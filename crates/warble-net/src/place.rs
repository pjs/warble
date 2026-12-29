// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! How well this computer is placed to pass things on for others.

/// A cable and a power plug make a computer a better host than Wi-Fi and a battery.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Place {
    pub wired: bool,
    pub mains: bool,
}

impl Place {
    /// Asks the system, which may take a moment.
    pub fn look() -> Self {
        Self { wired: wired(), mains: mains() }
    }
}

/// Whether the way to the internet is a cable. A VPN hides that, and then the answer is no.
fn wired() -> bool {
    use netdev::interface::types::InterfaceType as T;
    let kinds = [T::Ethernet, T::Ethernet3Megabit, T::FastEthernetT, T::FastEthernetFx, T::GigabitEthernet];
    netdev::get_default_interface().is_ok_and(|i| kinds.contains(&i.if_type))
}

#[cfg(target_os = "linux")]
fn mains() -> bool {
    let read = |p: std::path::PathBuf| std::fs::read_to_string(p).unwrap_or_default().trim().to_owned();
    let Ok(all) = std::fs::read_dir("/sys/class/power_supply") else { return true };
    let mut battery = false;
    for d in all.flatten().map(|d| d.path()) {
        match read(d.join("type")).as_str() {
            "Mains" | "USB" if read(d.join("online")) == "1" => return true,
            // The battery of a mouse says nothing about the computer.
            "Battery" if read(d.join("scope")) != "Device" => battery = true,
            _ => {}
        }
    }
    !battery
}

#[cfg(windows)]
fn mains() -> bool {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut s = SYSTEM_POWER_STATUS::default();
    // SAFETY: it fills in the struct that it is given.
    unsafe { GetSystemPowerStatus(&mut s) }.is_ok() && s.ACLineStatus == 1
}

#[cfg(target_os = "macos")]
fn mains() -> bool {
    use objc2_core_foundation::{CFRetained, CFString, CFType};
    use std::ptr::NonNull;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> Option<NonNull<CFType>>;
        fn IOPSGetProvidingPowerSourceType(info: NonNull<CFType>) -> Option<NonNull<CFString>>;
    }
    // SAFETY: the first gives an object of its own, and the second a text that lives as long as that.
    unsafe {
        let Some(info) = IOPSCopyPowerSourcesInfo().map(|i| CFRetained::from_raw(i)) else { return false };
        IOPSGetProvidingPowerSourceType(CFRetained::as_ptr(&info)).is_some_and(|t| t.as_ref().to_string() == "AC Power")
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn mains() -> bool {
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn it_can_be_asked() {
        // What comes out depends on the computer, but asking must work on each of them.
        println!("{:?}", super::Place::look());
    }
}
