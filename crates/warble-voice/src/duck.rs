// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Turns other apps down while someone talks, and up again after.

#[derive(Default)]
pub struct Others {
    now: Option<f32>,
    /// What each of them was at before, by the name the system has for it.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    before: Vec<(String, f32)>,
}

impl Others {
    /// Takes this share off everyone else's loudness, or gives it back.
    pub fn duck(&mut self, by: Option<f32>) {
        if by == self.now {
            return;
        }
        self.now = by;
        match by {
            Some(by) => self.lower((1.0 - by).clamp(0.0, 1.0)),
            None => self.restore(),
        }
    }

    // There is no way to turn other apps down on macOS.
    #[cfg(not(any(target_os = "linux", windows)))]
    fn lower(&mut self, _: f32) {}

    #[cfg(not(any(target_os = "linux", windows)))]
    fn restore(&mut self) {}
}

#[cfg(target_os = "linux")]
mod linux {
    use std::process::{Command, Stdio};

    use super::Others;

    /// PipeWire answers to this as well, so one tool is enough.
    fn pactl(args: &[&str]) -> Option<String> {
        let mut c = Command::new("pactl");
        let out = c.args(args).env("LC_ALL", "C").stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The number, the process and the loudness of everything that plays.
    pub(super) fn parse(text: &str) -> Vec<(String, u32, f32)> {
        let mut out = vec![];
        for block in text.split("Sink Input #").skip(1) {
            let id = block.lines().next().unwrap_or_default().trim().to_owned();
            let field = |name: &str| block.lines().map(str::trim).find_map(|l| l.strip_prefix(name)).map(str::trim);
            let pid = field("application.process.id = ").and_then(|p| p.trim_matches('"').parse().ok()).unwrap_or(0);
            let volume = field("Volume: ").and_then(|v| {
                let percent = v.split('/').nth(1)?.trim().strip_suffix('%')?;
                percent.parse::<f32>().ok()
            });
            if let Some(v) = volume {
                out.push((id, pid, v / 100.0));
            }
        }
        out
    }

    impl Others {
        pub(super) fn lower(&mut self, to: f32) {
            let all = pactl(&["list", "sink-inputs"]).unwrap_or_default();
            for (id, pid, volume) in parse(&all) {
                if pid == std::process::id() {
                    continue;
                }
                let _ = pactl(&["set-sink-input-volume", &id, &format!("{}%", (volume * to * 100.0).round())]);
                self.before.push((id, volume));
            }
        }

        pub(super) fn restore(&mut self) {
            for (id, volume) in self.before.drain(..) {
                let _ = pactl(&["set-sink-input-volume", &id, &format!("{}%", (volume * 100.0).round())]);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn reads_what_plays() {
            let text = "Sink Input #42\n\tDriver: PipeWire\n\tVolume: front-left: 49152 /  75% / -7.50 dB,   front-right: \
                        49152 /  75%\n\tProperties:\n\t\tapplication.process.id = \"1234\"\nSink Input #7\n\tMute: no\n";
            assert_eq!(super::parse(text), [("42".to_owned(), 1234, 0.75)]);
        }
    }
}

#[cfg(windows)]
mod win {
    use windows::Win32::Media::Audio::{
        IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
        eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::core::{Interface, Result};

    use super::Others;

    /// Calls `f` with the name and the volume of every other app that plays.
    fn each(mut f: impl FnMut(String, &ISimpleAudioVolume)) -> Result<()> {
        // SAFETY: plain calls into COM, each checked, on a thread that has set it up.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = all.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let list = manager.GetSessionEnumerator()?;
            for i in 0..list.GetCount()? {
                let one: IAudioSessionControl2 = list.GetSession(i)?.cast()?;
                if one.GetProcessId().unwrap_or(0) == std::process::id() {
                    continue;
                }
                let id = one.GetSessionInstanceIdentifier()?;
                let name = id.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(id.0 as *const _));
                f(name, &one.cast()?);
            }
        }
        Ok(())
    }

    impl Others {
        pub(super) fn lower(&mut self, to: f32) {
            let before = &mut self.before;
            let r = each(|name, v| {
                // SAFETY: the volume belongs to a session that was just listed.
                unsafe {
                    if let Ok(was) = v.GetMasterVolume() {
                        let _ = v.SetMasterVolume(was * to, std::ptr::null());
                        before.push((name, was));
                    }
                }
            });
            if let Err(e) = r {
                tracing::debug!("other apps can't be turned down: {e}");
            }
        }

        pub(super) fn restore(&mut self) {
            let before = std::mem::take(&mut self.before);
            let _ = each(|name, v| {
                if let Some((_, was)) = before.iter().find(|(n, _)| *n == name) {
                    // SAFETY: as above.
                    unsafe {
                        let _ = v.SetMasterVolume(*was, std::ptr::null());
                    }
                }
            });
        }
    }
}
