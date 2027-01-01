// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Everything that is different on every system: the tray, notifications, shortcuts that work in games, the lock in
//! front of the identity, and files.

#[cfg(not(windows))]
pub mod ask;
mod camera;
pub mod early;
#[cfg(windows)]
pub mod end;
mod files;
mod game;
#[cfg(any(target_os = "macos", all(test, unix)))]
mod hand;
mod keys;
mod lock;
pub mod login;
#[cfg(target_os = "linux")]
mod look;
#[cfg(target_os = "macos")]
pub mod menu;
#[cfg(target_os = "macos")]
mod nearby;
mod notes;
pub mod one;
#[cfg(target_os = "macos")]
mod opened;
#[cfg(any(windows, test))]
pub mod rescue;
pub mod secret;
mod tray;
#[cfg(windows)]
mod trial;
pub mod update;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub use camera::Camera;
pub use files::{
    Chosen, Want, choose, downloads, forget_opened, free_name, nice, open_dir, open_file, open_folder, open_settings,
    show_file,
};
pub use game::is_game_in_front;
pub use keys::may_ask;
pub use login::links;
pub use notes::{Look, Note};
use warble_keys::Help;
use warble_ui::window::Waker;
use zeroize::Zeroizing;

use crate::app::{App, Prefs, Update};
use crate::live::prefs::Kept;
use crate::live::{Live, Wake};
use crate::model::Id;
use crate::t;

/// Whether this is the nightly build, which lives beside the other one.
pub const DEV: bool = matches!(option_env!("WARBLE_CHANNEL"), Some(c) if c.eq_ignore_ascii_case("dev"));

pub const APP_ID: &str = if DEV { "io.github.pjs.warble.dev" } else { "io.github.pjs.warble" };
pub const NAME: &str = if DEV { "Warble Dev" } else { "Warble" };
/// How the links that open this copy start. Its folders, icons and windows go by the same name.
pub const SCHEME: &str = if DEV { "warble-dev" } else { "warble" };
/// The app's icon, 256 pixels wide.
pub const ICON: &[u8] = if DEV {
    include_bytes!("../../assets/app/dev/warble-256.png")
} else {
    include_bytes!("../../assets/app/warble-256.png")
};

/// The icon, 32 pixels wide, for places that show it small.
pub const SMALL_ICON: &[u8] = if DEV {
    include_bytes!("../../assets/app/dev/tray-32.png")
} else {
    include_bytes!("../../assets/app/tray-32.png")
};

/// Whether the windows are Wayland's. There, a window can't ask to stay above others, but its own menu may offer it.
pub fn is_wayland() -> bool {
    cfg!(all(unix, not(target_os = "macos"))) && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|w| !w.is_empty())
}

/// Whether the system is set to show no animations. On Linux, [`News::Calm`] says so.
#[cfg(target_os = "windows")]
pub fn is_calm() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    // A number that is zero for no, which is how Windows writes a yes or no here.
    let mut moves: i32 = 1;
    let to = std::ptr::from_mut(&mut moves).cast();
    // SAFETY: it writes one number of this size there.
    let asked = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(to), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    asked.is_ok() && moves == 0
}

#[cfg(target_os = "macos")]
pub fn is_calm() -> bool {
    let all = objc2_app_kit::NSWorkspace::sharedWorkspace();
    // SAFETY: every Mac since 10.12 has this, and it is a plain yes or no.
    unsafe { objc2::msg_send![&all, accessibilityDisplayShouldReduceMotion] }
}

/// Why there is no picture from a camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoCamera {
    Missing,
    /// The system doesn't allow it, or something else has it.
    Blocked,
}

/// What the system has to say.
pub enum News {
    /// One of the shortcuts that work everywhere went down or up.
    Key(&'static str, bool),
    Open,
    /// What the desktop gave along for bringing the window to the front. It comes before whatever does that.
    #[cfg(target_os = "linux")]
    Token(String),
    Mute,
    Deafen,
    StopSharing,
    Leave,
    Settings,
    Quit,
    /// A line of a Mac's menu bar was picked.
    #[cfg(target_os = "macos")]
    Menu(menu::Line),
    /// To end without a question, because a command or the system says so.
    End,
    /// A notification was clicked, about this message.
    Chat(Id, Option<String>),
    /// The button of one, to answer that message.
    Reply(Id, String),
    MuteRoom(Id),
    /// Warble was opened again, maybe with a link.
    Link(String),
    /// A call was taken or turned down from outside the window.
    Answer(Id, bool),
    /// The system has asked who is there.
    Unlocked(Option<Zeroizing<[u8; 32]>>),
    /// A game hides the talk key.
    Hidden(Option<String>, String),
    /// Something has changed about the helper that sees the talk key in such games.
    Helper(Help),
    /// This desktop gives apps no shortcuts.
    NoKeys,
    /// What the desktop calls the keys of the shortcuts that it was asked for, and whether it can show them.
    Given(Vec<(&'static str, String)>, bool),
    /// What was pressed for a shortcut that is being recorded.
    Pressed(String),
    /// Warble's talk command was run: on, off, or the other way around.
    Talk(Option<bool>),
    /// The system shows Warble's notifications, or not. Windows doesn't say so.
    #[cfg(not(windows))]
    Notes(bool),
    /// The system lets Warble look for friends on the local network, or not. Only a Mac asks before that.
    #[cfg(target_os = "macos")]
    Nearby(bool),
    /// The desktop is set to less motion, or not.
    #[cfg(target_os = "linux")]
    Calm(bool),
    /// The desktop is set to dark, or not. Elsewhere, the windows know that themselves.
    #[cfg(target_os = "linux")]
    Dark(bool),
    /// Where the desktop puts the buttons of a window.
    #[cfg(target_os = "linux")]
    Buttons(crate::model::Buttons),
    /// The camera shows nothing, and why.
    NoCamera(NoCamera),
    /// What a code in front of the camera says.
    Scanned(String),
    Update(Update),
    /// A notice about updates was opened here. It is new, or known already, or nobody signed it who may.
    Notice(Option<bool>),
}

/// The parts of the system that keep running next to the windows.
pub struct System {
    wake: Waker<Wake>,
    tray: Option<tray::Tray>,
    keys: keys::Keys,
    update: update::Updater,
    looks: Option<bool>,
    notes: notes::Notes,
    /// What the notifications about messages say, by chat.
    noted: HashMap<String, Note>,
    login: Option<bool>,
    #[cfg(target_os = "macos")]
    nearby: bool,
    #[cfg(target_os = "macos")]
    _menu: tray_icon::menu::Menu,
}

/// Hands something to the windows from any thread.
pub fn tell(wake: &Waker<Wake>, n: News) {
    wake.wake(Wake::System(n));
}

impl System {
    pub fn start(wake: Waker<Wake>, dir: &Path) -> Self {
        #[cfg(target_os = "macos")]
        opened::listen(wake.clone());
        #[cfg(target_os = "linux")]
        look::watch(wake.clone());
        Self {
            tray: tray::Tray::start(wake.clone()),
            keys: keys::Keys::start(wake.clone()),
            update: update::Updater::start(wake.clone(), dir),
            looks: None,
            notes: notes::Notes::start(wake.clone()),
            noted: HashMap::new(),
            login: None,
            #[cfg(target_os = "macos")]
            nearby: false,
            #[cfg(target_os = "macos")]
            _menu: menu::show(),
            wake,
        }
    }

    /// Follows the preferences.
    pub fn settle(&mut self, p: &Prefs) {
        self.keys.set(p);
        if self.login != Some(p.login) && self.login.is_some() {
            login::set(p.login);
        }
        self.login = Some(p.login);
    }

    /// Someone is signed in, so Warble may start with the computer. `put` says whether it has seen to that before. Gives
    /// true if someone took it out again in the system's own settings, which counts like the switch in Warble.
    pub fn stay(&mut self, login: bool, put: &mut bool) -> bool {
        let on = login::is_on();
        let out = login && *put && !on;
        if out {
            self.login = Some(false);
        } else if on != login || on && !login::is_right() {
            login::set(login);
        }
        *put = login && !out;
        out
    }

    /// Someone is signed in, so the network is in use, and from now on Warble notices whether the system lets it.
    pub fn look_nearby(&mut self) {
        #[cfg(target_os = "macos")]
        if !std::mem::replace(&mut self.nearby, true) {
            nearby::watch(self.wake.clone());
        }
    }

    /// Shows in the tray how things stand.
    pub fn show(&mut self, a: &App) {
        if let Some(t) = &mut self.tray {
            t.show(a);
        }
        self.keys.busy(a.voice.is_some() || a.call.is_some());
        self.keys.record(a.capture.is_some());
    }

    /// Whether there is a way back to a closed window.
    pub fn can_hide(&self) -> bool {
        self.tray.as_ref().is_some_and(tray::Tray::is_there)
    }

    /// Looks whether the system shows Warble's notifications. Someone may have changed that in its settings.
    pub fn look_at_notes(&self) {
        self.notes.look();
    }

    pub fn note(&mut self, n: Note) {
        if n.msg.is_some() {
            self.noted.insert(n.id.clone(), n.clone());
        }
        self.notes.show(n);
    }

    /// These messages were deleted, so no notification shows them any more.
    pub fn unsay(&mut self, msgs: &[String]) {
        for (id, _) in self.noted.extract_if(|_, n| n.msg.as_ref().is_some_and(|m| msgs.contains(m))) {
            self.notes.close(id);
        }
    }

    /// Nobody is signed in here any more, so nothing that was written to them is shown.
    pub fn unsay_all(&mut self) {
        self.noted.clear();
        self.notes.clear();
    }

    /// A message was changed. If a notification still shows it, that says the new text.
    pub fn say_anew(&mut self, msg: &str, text: String) {
        if let Some(n) = self.noted.values_mut().find(|n| n.msg.as_deref() == Some(msg)) {
            n.text = text;
            self.notes.change(n.clone());
        }
    }

    /// A chat was read, so what it said outside the window is no news any more.
    pub fn read(&mut self, chat: &str) {
        let missed = format!("missed {}", chat.trim_start_matches('@'));
        self.noted.remove(chat);
        for id in [chat.to_owned(), missed, format!("knock {chat}")] {
            self.notes.close(id);
        }
    }

    /// Shows a call outside the window, or takes it away again.
    pub fn call(&mut self, a: &App, who: &Id, on: bool) {
        if on {
            let text = crate::view::dialogs::leaves(a).unwrap_or_else(|| t!("Calls you on Warble"));
            self.notes.call(who, a.name(who), text, Look::of(a, who, ""));
        } else {
            self.notes.end_call(who);
        }
    }

    /// The first time the window closes, Warble says that it is still there.
    pub fn say_hidden(&mut self, in_voice: bool) {
        let still = if self.can_hide() {
            let from = match crate::app::Os::here() {
                crate::app::Os::Mac => t!("from the menu bar"),
                _ => t!("from the tray menu"),
            };
            t!("Closing the window keeps your rooms reachable. Quit {from}.", from = from)
        } else {
            t!("Your rooms stay reachable. Open Warble again to see it or to quit.")
        };
        let text = if in_voice { format!("{} {still}", t!("You’re still in voice.")) } else { still };
        self.notes.show(Note { title: t!("Warble is still running"), text, ..Note::default() });
    }

    // ---- the lock ----

    /// Finds out whether the system can lock something away. That can change while Warble runs.
    pub fn find_lock(&self) {
        let wake = self.wake.clone();
        let _ = std::thread::Builder::new().name("lock".into()).spawn(move || {
            let works = lock::works();
            wake.wake(Wake::Do(Box::new(move |_, a| a.no_lock = !works)));
        });
    }

    /// Makes a key that the system only gives out to the person at this computer.
    pub fn make_lock(&self, then: impl FnOnce(&mut Live, &mut App, Option<Zeroizing<[u8; 32]>>) + Send + 'static) {
        let wake = self.wake.clone();
        let _ = std::thread::Builder::new().name("lock".into()).spawn(move || {
            let key = lock::make().map_err(|e| log::warn!("the system has no lock for the identity: {e}")).ok();
            wake.wake(Wake::Do(Box::new(move |l, a| then(l, a, key))));
        });
    }

    /// Asks who is there. The answer comes as news.
    pub fn ask_who(&self, why: &str) {
        let (wake, why) = (self.wake.clone(), why.to_owned());
        let _ = std::thread::Builder::new().name("lock".into()).spawn(move || {
            let key = lock::open(&why).map_err(|e| log::info!("the lock stays closed: {e}")).ok();
            tell(&wake, News::Unlocked(key));
        });
    }

    /// Asks the desktop for the shortcuts again.
    pub fn ask_keys(&mut self) {
        self.keys.ask_again();
    }

    /// Lets the desktop show the shortcuts that it gave out.
    pub fn open_keys(&mut self) {
        self.keys.open_desktop();
    }

    // ---- the talk key helper ----

    pub fn install_helper(&mut self) {
        self.keys.install_helper();
    }

    pub fn remove_helper(&mut self) {
        self.keys.remove_helper();
    }

    pub fn helper_changed(&mut self) {
        self.keys.helper_changed();
    }

    // ---- updates ----

    /// Whether Warble looks for updates by itself.
    pub fn look_for_updates(&mut self, on: bool) {
        if self.looks != Some(on) {
            self.looks = Some(on);
            self.update.set(on);
        }
    }

    pub fn check_updates(&mut self) {
        self.update.check();
    }

    /// A friend has a newer one, and this is the signed list of it.
    pub fn newer_seen(&mut self, who: String, list: String) {
        self.update.seen(who, list);
    }

    /// A notice about updates. Someone may have opened it here.
    pub fn notice(&mut self, text: String, opened: bool) {
        self.update.notice(text, opened);
    }

    /// Installs the update that is ready, to start again with it.
    pub fn install(&mut self, args: Vec<String>) -> Result<(), update::Stop> {
        self.update.install(args)
    }
}

/// Where Warble keeps everything of its own.
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("WARBLE_DIR").filter(|d| !d.is_empty()) {
        return d.into();
    }
    let var = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "windows") {
        var("LOCALAPPDATA").unwrap_or_else(|| home().join("AppData").join("Local")).join(NAME)
    } else if cfg!(target_os = "macos") {
        home().join("Library").join("Application Support").join(NAME)
    } else {
        let name = SCHEME;
        var("XDG_DATA_HOME").filter(|d| d.is_absolute()).unwrap_or_else(|| home().join(".local/share")).join(name)
    }
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(std::env::temp_dir)
}

pub fn bots_folder(k: &Kept) -> PathBuf {
    k.bots.clone().unwrap_or_else(|| warble_core::bots::usual_folder(&home()))
}

/// What this system is called, such as `Windows 11 25H2`.
pub fn name() -> String {
    #[cfg(target_os = "windows")]
    {
        // Windows 11 still calls itself 10 in most places. The build tells them apart.
        let v = windows_version::OsVersion::current();
        format!("{} {}", if v.build >= 22000 { "Windows 11" } else { "Windows 10" }, login::release()).trim().into()
    }
    #[cfg(target_os = "macos")]
    {
        let v = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
        format!("macOS {}.{}", v.majorVersion, v.minorVersion)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let all = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        let get = |k: &str| {
            let v = all.lines().find_map(|l| l.strip_prefix(k))?.trim_matches('"').to_owned();
            (!v.is_empty()).then_some(v)
        };
        match (get("NAME="), get("VERSION_ID=")) {
            (Some(n), Some(v)) => format!("{n} {v}"),
            (Some(n), None) => n,
            _ => "Linux".into(),
        }
    }
}

/// The same for the signed lists of releases, which say what a version needs.
pub fn system() -> warble_update::System {
    #[cfg(target_os = "windows")]
    let (name, version) = ("windows", windows_version::OsVersion::current().build.to_string());
    #[cfg(target_os = "macos")]
    let (name, version) = {
        let v = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
        ("macos", format!("{}.{}", v.majorVersion, v.minorVersion))
    };
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let (name, version) = {
        // SAFETY: it is there in every glibc, takes nothing, and changes nothing.
        unsafe extern "C" {
            safe fn gnu_get_libc_version() -> *const std::ffi::c_char;
        }
        // SAFETY: the text belongs to the library and stays.
        let v = unsafe { std::ffi::CStr::from_ptr(gnu_get_libc_version()) };
        ("glibc", v.to_string_lossy().into_owned())
    };
    #[cfg(not(any(windows, target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    let (name, version) = ("", String::new());
    warble_update::System { name, version }
}

/// What this computer is called on a list of devices.
pub fn machine() -> warble_core::Machine {
    // On a Mac the network's name for it is made from the one in the settings, without spaces and with an end.
    #[cfg(target_os = "macos")]
    #[expect(deprecated, reason = "what is to take its place doesn't know that name")]
    let given = objc2_foundation::NSHost::currentHost().localizedName().map(|n| n.to_string());
    #[cfg(not(target_os = "macos"))]
    let given: Option<String> = None;
    let mut name = given.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
        let name = gethostname::gethostname().to_string_lossy().into_owned();
        let ends = [".localdomain", ".local", ".lan", ".home"];
        ends.iter().find_map(|end| name.strip_suffix(end)).map(str::to_owned).unwrap_or(name)
    });
    if name.is_empty() || name == "localhost" {
        name = if cfg!(target_os = "macos") { "Mac".into() } else { "PC".into() };
    }
    warble_core::Machine { name, system: self::name() }
}

/// Whether this account can have programs that run as administrator. Only Windows asks for that.
pub fn is_admin() -> bool {
    #[cfg(windows)]
    return warble_keys::is_admin();
    #[cfg(not(windows))]
    true
}

/// Whether the sound of what is shared can go along without the voices of the call.
pub fn desk_keys() -> Option<crate::app::DeskKeys> {
    warble_keys::by_desktop().then(Default::default)
}

pub fn shares_sound() -> bool {
    warble_screen::find::shares_sound()
}

pub fn free_space(dir: &Path) -> u64 {
    fs4::available_space(dir).unwrap_or(0)
}

/// Whether so little is free that not even the database can be opened. A file system without a size can't tell.
pub fn is_full(dir: &Path) -> bool {
    fs4::available_space(dir).is_ok_and(|n| n < 8 << 20) && fs4::total_space(dir).is_ok_and(|n| n > 0)
}
