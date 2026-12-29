// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Turns other apps down while someone talks, and up again after.
//!
//! Windows and Linux remember how loud each app was and start it at that the next time. So an app that ends while it is
//! turned down would stay quiet for good. What every app was at before is kept, also in a file, until the app has it back.

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Something that plays.
#[derive(Clone, Debug, PartialEq)]
struct Playing {
    /// What the system calls this one.
    id: String,
    /// What it remembers the loudness by, which stays the same when the app starts again.
    app: String,
    /// How loud each of its channels is, where 1 is all of it.
    at: Vec<f32>,
}

trait System {
    /// Shows every other app that plays, and sets it to what comes back.
    fn each(&mut self, f: &mut dyn FnMut(Playing) -> Option<Vec<f32>>);
    /// Whether something may have begun to play since the last time.
    fn is_new(&mut self) -> bool;
    /// Nobody waits for something new any more.
    fn rest(&mut self) {}
}

/// Where an app was, and where it was put.
#[derive(Clone, Debug, PartialEq)]
struct Down {
    was: Vec<f32>,
    now: Vec<f32>,
}

pub struct Others {
    by: Option<f32>,
    /// What was turned down, by the name that the system has for it.
    down: Vec<(String, Down)>,
    /// The apps that aren't back at what they were.
    owed: BTreeMap<String, Down>,
    keep: Option<PathBuf>,
    system: Box<dyn System>,
}

fn near(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.015)
}

/// The same loudness for another number of channels. An app can play one sound in mono and another in stereo.
fn fit(at: &[f32], n: usize) -> Vec<f32> {
    if at.len() == n { at.to_vec() } else { vec![at.iter().copied().fold(0.0, f32::max); n] }
}

impl Others {
    /// What is left to be turned up again is kept in this file.
    pub fn new(keep: Option<PathBuf>) -> Self {
        Self::on(keep, Box::<sys::Sound>::default())
    }

    fn on(keep: Option<PathBuf>, system: Box<dyn System>) -> Self {
        let text = keep.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
        Self { by: None, down: vec![], owed: text.lines().filter_map(read).collect(), keep, system }
    }

    /// Takes this share off everyone else's loudness, or gives it back.
    pub fn duck(&mut self, by: Option<f32>) {
        if by == self.by {
            match by {
                None if !self.owed.is_empty() && self.system.is_new() => self.raise(),
                // Something else began to play while someone talks.
                Some(by) if self.system.is_new() => self.lower(by),
                _ => {}
            }
            return;
        }
        self.by = by;
        // Another share starts from what it was before, too.
        self.raise();
        if let Some(by) = by {
            self.lower(by);
        }
    }

    /// Turns down whatever isn't yet.
    fn lower(&mut self, by: f32) {
        let to = (1.0 - by).clamp(0.0, 1.0);
        let mut all = vec![];
        self.system.each(&mut |p| {
            if self.down.iter().any(|(id, _)| *id == p.id) {
                return None;
            }
            // It may have started at what it was turned down to the last time.
            let was = match self.owed.get(&p.app) {
                Some(o) if near(&fit(&o.now, p.at.len()), &p.at) => fit(&o.was, p.at.len()),
                _ => p.at,
            };
            // The system writes whole percents.
            let now = was.iter().map(|v| (v * to * 100.0).round() / 100.0).collect();
            all.push((p.id, p.app, Down { was, now }));
            None
        });
        if all.is_empty() {
            return;
        }
        self.owed.extend(all.iter().map(|(_, app, d)| (app.clone(), d.clone())));
        self.save();
        let new = self.down.len();
        self.down.extend(all.into_iter().map(|(id, _, d)| (id, d)));
        let down = &self.down[new..];
        self.system.each(&mut |p| down.iter().find(|(id, _)| *id == p.id).map(|(_, d)| d.now.clone()));
    }

    /// Gives everything that plays back what it had. Whoever isn't there now gets it when it plays again.
    fn raise(&mut self) {
        if self.owed.is_empty() {
            return;
        }
        let (down, owed) = (std::mem::take(&mut self.down), &self.owed);
        let mut done = vec![];
        self.system.each(&mut |p| {
            let d = down.iter().find(|(id, _)| *id == p.id).map(|(_, d)| d).or_else(|| owed.get(&p.app))?;
            done.push(p.app);
            // If it isn't where it was put, then someone else has set it, and it stays like that.
            near(&fit(&d.now, p.at.len()), &p.at).then(|| fit(&d.was, p.at.len()))
        });
        if !done.is_empty() {
            self.owed.retain(|app, _| !done.contains(app));
            self.save();
        }
        if self.owed.is_empty() {
            self.system.rest();
        }
    }

    fn save(&self) {
        let Some(file) = &self.keep else { return };
        let r = if self.owed.is_empty() {
            std::fs::remove_file(file)
        } else {
            std::fs::write(file, self.owed.iter().map(write).collect::<String>())
        };
        if let Err(e) = r
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("how loud other apps were can't be kept: {e}");
        }
    }
}

fn write((app, d): (&String, &Down)) -> String {
    let list = |l: &[f32]| l.iter().map(f32::to_string).collect::<Vec<_>>().join(" ");
    let app: String = app.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    format!("{}\t{}\t{app}\n", list(&d.was), list(&d.now))
}

fn read(line: &str) -> Option<(String, Down)> {
    let list = |s: &str| -> Option<Vec<f32>> {
        let l: Option<Vec<f32>> = s.split(' ').map(|v| v.parse().ok().filter(|v| (0.0..=2.0).contains(v))).collect();
        l.filter(|l| !l.is_empty())
    };
    let mut parts = line.splitn(3, '\t');
    let (was, now, app) = (list(parts.next()?)?, list(parts.next()?)?, parts.next()?);
    Some((app.to_owned(), Down { was, now }))
}

/// There is no way to turn other apps down on macOS.
#[cfg(not(any(target_os = "linux", windows)))]
mod sys {
    #[derive(Default)]
    pub struct Sound;

    impl super::System for Sound {
        fn each(&mut self, _: &mut dyn FnMut(super::Playing) -> Option<Vec<f32>>) {}
        fn is_new(&mut self) -> bool {
            false
        }
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{Playing, System};

    /// PipeWire answers to this as well, so one tool is enough.
    fn pactl(args: &[&str]) -> Command {
        let mut c = Command::new("pactl");
        c.args(args).env("LC_ALL", "C").stdin(Stdio::null()).stderr(Stdio::null());
        c
    }

    fn ask(args: &[&str]) -> Option<String> {
        let out = pactl(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Everything that plays, and the process it is from.
    pub(super) fn parse(text: &str) -> Vec<(u32, Playing)> {
        let mut out = vec![];
        for block in text.split("Sink Input #").skip(1) {
            let id = block.lines().next().unwrap_or_default().trim().to_owned();
            let field = |name: &str| block.lines().map(str::trim).find_map(|l| l.strip_prefix(name)).map(str::trim);
            let fact = |name: &str| field(&format!("{name} = ")).map(|v| v.trim_matches('"'));
            let at: Vec<f32> = field("Volume: ")
                .unwrap_or_default()
                .split('/')
                .filter_map(|v| Some(v.trim().strip_suffix('%')?.parse::<f32>().ok()? / 100.0))
                .collect();
            // WirePlumber goes by the first of these that there is.
            let app = ["media.role", "application.id", "application.name", "media.name", "node.name"];
            let app = app.iter().find_map(|k| Some(format!("{k}:{}", fact(k)?))).unwrap_or_else(|| id.clone());
            if !at.is_empty() {
                let pid = fact("application.process.id").and_then(|p| p.parse().ok()).unwrap_or(0);
                out.push((pid, Playing { id, app, at }));
            }
        }
        out
    }

    /// Hears from the system when something begins to play.
    struct Watch {
        child: Child,
        /// When something last changed.
        at: Arc<Mutex<Option<Instant>>>,
        over: Arc<AtomicBool>,
    }

    impl Watch {
        fn start() -> Option<Self> {
            let mut child = pactl(&["subscribe"]).stdout(Stdio::piped()).spawn().ok()?;
            let out = BufReader::new(child.stdout.take()?);
            // What plays already counts as new.
            let at = Arc::new(Mutex::new(Some(Instant::now())));
            let over = Arc::new(AtomicBool::new(false));
            let (to, end) = (at.clone(), over.clone());
            let read = move || {
                for l in out.lines().map_while(Result::ok).filter(|l| l.contains("on sink-input #")) {
                    if !l.contains("'remove'") {
                        *to.lock().expect("nobody panics here") = Some(Instant::now());
                    }
                }
                end.store(true, Ordering::Relaxed);
            };
            std::thread::Builder::new().name("other-apps".into()).spawn(read).ok()?;
            Some(Self { child, at, over })
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    #[derive(Default)]
    pub struct Sound {
        watch: Option<Watch>,
        tried: Option<Instant>,
    }

    impl System for Sound {
        fn each(&mut self, f: &mut dyn FnMut(Playing) -> Option<Vec<f32>>) {
            for (pid, p) in parse(&ask(&["list", "sink-inputs"]).unwrap_or_default()) {
                if pid == std::process::id() {
                    continue;
                }
                let id = p.id.clone();
                if let Some(to) = f(p) {
                    let to: Vec<String> = to.iter().map(|v| format!("{}%", (v * 100.0).round())).collect();
                    let mut args = vec!["set-sink-input-volume", &id];
                    args.extend(to.iter().map(String::as_str));
                    let _ = ask(&args);
                }
            }
        }

        fn is_new(&mut self) -> bool {
            if self.watch.as_ref().is_some_and(|w| w.over.load(Ordering::Relaxed)) {
                self.watch = None;
            }
            let Some(w) = &self.watch else {
                // The sound service may be starting again.
                if self.tried.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
                    self.tried = Some(Instant::now());
                    self.watch = Watch::start();
                }
                return false;
            };
            // Something that has just begun gets its loudness from the system a moment later.
            let mut at = w.at.lock().expect("nobody panics here");
            at.take_if(|t| t.elapsed() > Duration::from_millis(300)).is_some()
        }

        fn rest(&mut self) {
            (self.watch, self.tried) = (None, None);
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::time::{Duration, Instant};

    use windows::Win32::Media::Audio::{
        IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
        eConsole, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    };
    use windows::core::{Interface, PWSTR, Result};

    use super::{Playing, System};

    fn text(t: PWSTR) -> String {
        // SAFETY: the system made this text for the caller, who frees it.
        unsafe {
            let s = t.to_string().unwrap_or_default();
            CoTaskMemFree(Some(t.0 as *const _));
            s
        }
    }

    fn each(f: &mut dyn FnMut(Playing) -> Option<Vec<f32>>) -> Result<()> {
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
                let volume: ISimpleAudioVolume = one.cast()?;
                let id = text(one.GetSessionInstanceIdentifier()?);
                let app = text(one.GetSessionIdentifier()?);
                let at = vec![volume.GetMasterVolume()?];
                if let Some(to) = f(Playing { id, app, at }).and_then(|v| v.first().copied()) {
                    volume.SetMasterVolume(to, std::ptr::null())?;
                }
            }
        }
        Ok(())
    }

    #[derive(Default)]
    pub struct Sound {
        looked: Option<Instant>,
    }

    impl System for Sound {
        fn each(&mut self, f: &mut dyn FnMut(Playing) -> Option<Vec<f32>>) {
            if let Err(e) = each(f) {
                tracing::debug!("other apps can't be turned down: {e}");
            }
        }

        fn is_new(&mut self) -> bool {
            // Looking takes no more than a moment here.
            let due = self.looked.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
            if due {
                self.looked = Some(Instant::now());
            }
            due
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    /// A system that remembers how loud each app was, like the real ones.
    #[derive(Default)]
    struct Table {
        plays: Vec<Playing>,
        kept: BTreeMap<String, Vec<f32>>,
        count: u32,
    }

    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<Table>>);

    impl Fake {
        fn play(&self, app: &str) {
            let t = &mut *self.0.borrow_mut();
            t.count += 1;
            let at = t.kept.get(app).cloned().unwrap_or(vec![1.0, 0.8]);
            t.plays.push(Playing { id: t.count.to_string(), app: app.into(), at });
        }
        fn set(&self, app: &str, at: f32) {
            let t = &mut *self.0.borrow_mut();
            t.plays.iter_mut().filter(|p| p.app == app).for_each(|p| p.at = vec![at; 2]);
            t.kept.insert(app.into(), vec![at; 2]);
        }
        fn end(&self, app: &str) {
            self.0.borrow_mut().plays.retain(|p| p.app != app);
        }
        fn at(&self, app: &str) -> Vec<f32> {
            self.0.borrow().plays.iter().find(|p| p.app == app).unwrap().at.clone()
        }
    }

    impl System for Fake {
        fn each(&mut self, f: &mut dyn FnMut(Playing) -> Option<Vec<f32>>) {
            let t = &mut *self.0.borrow_mut();
            for p in &mut t.plays {
                if let Some(to) = f(p.clone()) {
                    t.kept.insert(p.app.clone(), to.clone());
                    p.at = to;
                }
            }
        }
        fn is_new(&mut self) -> bool {
            true
        }
    }

    fn others(f: &Fake, keep: Option<PathBuf>) -> Others {
        Others::on(keep, Box::new(f.clone()))
    }

    #[test]
    fn everyone_gets_back_what_they_had() {
        let f = Fake::default();
        let mut o = others(&f, None);
        f.play("music");
        o.duck(Some(0.5));
        assert_eq!(f.at("music"), [0.5, 0.4]);
        o.duck(Some(0.25));
        assert_eq!(f.at("music"), [0.75, 0.6]);
        o.duck(None);
        assert_eq!(f.at("music"), [1.0, 0.8]);
        assert!(o.owed.is_empty());
        // Whoever moves the slider meanwhile has the last word.
        o.duck(Some(0.5));
        f.set("music", 0.3);
        o.duck(None);
        assert_eq!(f.at("music"), [0.3, 0.3]);
    }

    #[test]
    fn an_app_that_ends_meanwhile_isnt_left_quiet() {
        let f = Fake::default();
        let mut o = others(&f, None);
        for _ in 0..4 {
            f.play("clips");
            o.duck(Some(0.4));
            f.end("clips");
            o.duck(None);
        }
        f.play("clips");
        assert_eq!(f.at("clips"), [0.6, 0.48], "the system starts it where it was");
        o.duck(None);
        assert_eq!(f.at("clips"), [1.0, 0.8]);
        // It ends and starts again while someone talks.
        o.duck(Some(0.4));
        f.end("clips");
        f.play("clips");
        o.duck(None);
        assert_eq!(f.at("clips"), [1.0, 0.8]);
    }

    #[test]
    fn what_begins_meanwhile_goes_down_too() {
        let f = Fake::default();
        let mut o = others(&f, None);
        f.play("music");
        o.duck(Some(0.5));
        f.play("clips");
        o.duck(Some(0.5));
        assert_eq!((f.at("music"), f.at("clips")), (vec![0.5, 0.4], vec![0.5, 0.4]));
        o.duck(None);
        assert_eq!((f.at("music"), f.at("clips")), (vec![1.0, 0.8], vec![1.0, 0.8]));
    }

    #[test]
    fn mono_and_stereo_from_one_app() {
        let f = Fake::default();
        let mut o = others(&f, None);
        let play = |n: usize| {
            f.play("web");
            let t = &mut *f.0.borrow_mut();
            let at = t.kept.get("web").map_or(1.0, |k| k[0]);
            t.plays.last_mut().unwrap().at = vec![at; n];
        };
        for _ in 0..3 {
            play(2);
            play(1);
            o.duck(Some(0.4));
            f.end("web");
            o.duck(None);
        }
        play(2);
        assert_eq!(f.at("web"), [0.6, 0.6], "the system starts it where it was");
        o.duck(None);
        assert_eq!(f.at("web"), [1.0, 1.0]);
    }

    #[test]
    fn it_is_still_known_after_a_crash() {
        let file = std::env::temp_dir().join(format!("warble-duck-{}", std::process::id()));
        let f = Fake::default();
        let mut o = others(&f, Some(file.clone()));
        f.play("a\tgame");
        o.duck(Some(0.5));
        drop(o);
        let mut o = others(&f, Some(file.clone()));
        assert_eq!(o.owed.len(), 1);
        // A name that can't be written as it is only means that this app isn't found again.
        o.duck(None);
        f.play("game");
        o.duck(Some(0.5));
        drop(o);
        let mut o = others(&f, Some(file.clone()));
        o.duck(None);
        assert_eq!(f.at("game"), [1.0, 0.8]);
        std::fs::write(&file, "junk\n1\t\tx\n9 9\t1 1\ty\n").unwrap();
        assert!(others(&f, Some(file.clone())).owed.is_empty());
        let _ = std::fs::remove_file(file);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_what_plays() {
        let text = "Sink Input #42\n\tDriver: PipeWire\n\tVolume: front-left: 49152 /  75% / -7.50 dB,   front-right: \
                    39322 /  60% / -13.31 dB\n\t        balance -0.20\n\tProperties:\n\t\tapplication.name = \"mpv\"\n\t\t\
                    application.process.id = \"1234\"\nSink Input #7\n\tMute: no\n";
        let p = Playing { id: "42".into(), app: "application.name:mpv".into(), at: vec![0.75, 0.6] };
        assert_eq!(sys::parse(text), [(1234, p)]);
    }
}
