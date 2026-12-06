//! The macOS menu bar: Dawn FM, Controls, View, Window and Help, laid out the way
//! Mac apps (Music among them) lay them out. Clicks are queued here and the UI is
//! woken to handle them, as with the tray and the Dock menu.

use std::sync::Mutex;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};

use tray_icon::menu::accelerator::{Accelerator, Code, Modifiers};
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
use tray_icon::menu::{
    AboutMetadata, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
};

#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
use crate::sync::MutexExt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    Settings,
    Quit,
    Toggle,
    Next,
    Prev,
    VolumeUp,
    VolumeDown,
    Lyrics,
    UpNext,
    Mini,
}

/// Platform-neutral menu accelerator descriptor synced from keyboard shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuAccel {
    pub command: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub key: egui::Key,
}

impl MenuAccel {
    const fn cmd(key: egui::Key) -> Self {
        Self {
            command: true,
            alt: false,
            ctrl: false,
            shift: false,
            key,
        }
    }

    /// Convert to a `tray_icon` accelerator if a modifier (`command`/`ctrl`/`alt`) is set
    /// and the key has a menu key-code equivalent. Bare keys return `None` so they never
    /// swallow text input in search boxes or forms.
    pub fn to_accelerator(self) -> Option<Accelerator> {
        if !self.command && !self.ctrl && !self.alt {
            return None;
        }
        let code = egui_key_to_code(self.key)?;
        let mut mods = Modifiers::empty();
        if self.command {
            #[cfg(target_os = "macos")]
            {
                mods |= Modifiers::META;
            }
            #[cfg(not(target_os = "macos"))]
            {
                mods |= Modifiers::CONTROL;
            }
        }
        if self.ctrl {
            mods |= Modifiers::CONTROL;
        }
        if self.alt {
            mods |= Modifiers::ALT;
        }
        if self.shift {
            mods |= Modifiers::SHIFT;
        }
        Some(Accelerator::new(mods, code))
    }
}

/// Accelerators displayed and handled by the native menu bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuAccelerators {
    pub settings: Option<MenuAccel>,
    pub toggle: Option<MenuAccel>,
    pub next: Option<MenuAccel>,
    pub prev: Option<MenuAccel>,
    pub volume_up: Option<MenuAccel>,
    pub volume_down: Option<MenuAccel>,
    pub lyrics: Option<MenuAccel>,
    pub up_next: Option<MenuAccel>,
    pub mini: Option<MenuAccel>,
}

impl MenuAccelerators {
    /// Built-in default accelerators matching Dawn FM's default shortcut map.
    pub fn app_defaults() -> Self {
        Self {
            settings: Some(MenuAccel::cmd(egui::Key::Comma)),
            toggle: Some(MenuAccel {
                command: false,
                alt: false,
                ctrl: false,
                shift: false,
                key: egui::Key::Space,
            }),
            next: Some(MenuAccel::cmd(egui::Key::ArrowRight)),
            prev: Some(MenuAccel::cmd(egui::Key::ArrowLeft)),
            volume_up: Some(MenuAccel::cmd(egui::Key::ArrowUp)),
            volume_down: Some(MenuAccel::cmd(egui::Key::ArrowDown)),
            lyrics: Some(MenuAccel::cmd(egui::Key::L)),
            up_next: Some(MenuAccel {
                command: false,
                alt: false,
                ctrl: false,
                shift: false,
                key: egui::Key::Q,
            }),
            mini: Some(MenuAccel {
                command: true,
                alt: true,
                ctrl: false,
                shift: false,
                key: egui::Key::M,
            }),
        }
    }
}

/// Map an `egui::Key` to a `tray_icon` physical key `Code` supported by native menus.
pub fn egui_key_to_code(key: egui::Key) -> Option<Code> {
    Some(match key {
        egui::Key::A => Code::KeyA,
        egui::Key::B => Code::KeyB,
        egui::Key::C => Code::KeyC,
        egui::Key::D => Code::KeyD,
        egui::Key::E => Code::KeyE,
        egui::Key::F => Code::KeyF,
        egui::Key::G => Code::KeyG,
        egui::Key::H => Code::KeyH,
        egui::Key::I => Code::KeyI,
        egui::Key::J => Code::KeyJ,
        egui::Key::K => Code::KeyK,
        egui::Key::L => Code::KeyL,
        egui::Key::M => Code::KeyM,
        egui::Key::N => Code::KeyN,
        egui::Key::O => Code::KeyO,
        egui::Key::P => Code::KeyP,
        egui::Key::Q => Code::KeyQ,
        egui::Key::R => Code::KeyR,
        egui::Key::S => Code::KeyS,
        egui::Key::T => Code::KeyT,
        egui::Key::U => Code::KeyU,
        egui::Key::V => Code::KeyV,
        egui::Key::W => Code::KeyW,
        egui::Key::X => Code::KeyX,
        egui::Key::Y => Code::KeyY,
        egui::Key::Z => Code::KeyZ,
        egui::Key::Num0 => Code::Digit0,
        egui::Key::Num1 => Code::Digit1,
        egui::Key::Num2 => Code::Digit2,
        egui::Key::Num3 => Code::Digit3,
        egui::Key::Num4 => Code::Digit4,
        egui::Key::Num5 => Code::Digit5,
        egui::Key::Num6 => Code::Digit6,
        egui::Key::Num7 => Code::Digit7,
        egui::Key::Num8 => Code::Digit8,
        egui::Key::Num9 => Code::Digit9,
        egui::Key::ArrowUp => Code::ArrowUp,
        egui::Key::ArrowDown => Code::ArrowDown,
        egui::Key::ArrowLeft => Code::ArrowLeft,
        egui::Key::ArrowRight => Code::ArrowRight,
        egui::Key::Space => Code::Space,
        egui::Key::Tab => Code::Tab,
        egui::Key::Enter => Code::Enter,
        egui::Key::Backspace => Code::Backspace,
        egui::Key::Delete => Code::Delete,
        egui::Key::Escape => Code::Escape,
        egui::Key::Insert => Code::Insert,
        egui::Key::Home => Code::Home,
        egui::Key::End => Code::End,
        egui::Key::PageUp => Code::PageUp,
        egui::Key::PageDown => Code::PageDown,
        egui::Key::Comma => Code::Comma,
        egui::Key::Period => Code::Period,
        egui::Key::Slash => Code::Slash,
        egui::Key::Backslash => Code::Backslash,
        egui::Key::Semicolon => Code::Semicolon,
        egui::Key::Quote => Code::Quote,
        egui::Key::Backtick => Code::Backquote,
        egui::Key::OpenBracket => Code::BracketLeft,
        egui::Key::CloseBracket => Code::BracketRight,
        egui::Key::Minus => Code::Minus,
        egui::Key::Equals => Code::Equal,
        egui::Key::F1 => Code::F1,
        egui::Key::F2 => Code::F2,
        egui::Key::F3 => Code::F3,
        egui::Key::F4 => Code::F4,
        egui::Key::F5 => Code::F5,
        egui::Key::F6 => Code::F6,
        egui::Key::F7 => Code::F7,
        egui::Key::F8 => Code::F8,
        egui::Key::F9 => Code::F9,
        egui::Key::F10 => Code::F10,
        egui::Key::F11 => Code::F11,
        egui::Key::F12 => Code::F12,
        egui::Key::F13 => Code::F13,
        egui::Key::F14 => Code::F14,
        egui::Key::F15 => Code::F15,
        egui::Key::F16 => Code::F16,
        egui::Key::F17 => Code::F17,
        egui::Key::F18 => Code::F18,
        egui::Key::F19 => Code::F19,
        egui::Key::F20 => Code::F20,
        _ => return None,
    })
}

static PENDING: Mutex<Vec<Cmd>> = Mutex::new(Vec::new());

#[cfg(target_os = "macos")]
static WAKE: Mutex<Option<Box<dyn Fn() + Send + 'static>>> = Mutex::new(None);

#[cfg(target_os = "macos")]
static LAST_ACCELS: Mutex<Option<MenuAccelerators>> = Mutex::new(None);

#[cfg(target_os = "macos")]
static CAPTURING: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
std::thread_local! {
    static CURRENT_MENU: std::cell::RefCell<Option<Menu>> = const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "macos")]
const REPO: &str = "https://github.com/wenujacodes/DawnFM";

/// Menu ids, and what each does.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const ITEMS: &[(&str, Cmd)] = &[
    ("mb-settings", Cmd::Settings),
    ("mb-quit", Cmd::Quit),
    ("mb-toggle", Cmd::Toggle),
    ("mb-next", Cmd::Next),
    ("mb-prev", Cmd::Prev),
    ("mb-vol-up", Cmd::VolumeUp),
    ("mb-vol-down", Cmd::VolumeDown),
    ("mb-lyrics", Cmd::Lyrics),
    ("mb-queue", Cmd::UpNext),
    ("mb-mini", Cmd::Mini),
];

/// Clicks since the last call.
pub fn take() -> Vec<Cmd> {
    std::mem::take(&mut *PENDING.lock_unpoisoned())
}

#[cfg(target_os = "macos")]
fn item(id: &str, text: &str, mods: Modifiers, key: Option<Code>, capturing: bool) -> MenuItem {
    let accel = (!capturing).then(|| key.map(|k| Accelerator::new(mods, k))).flatten();
    MenuItem::with_id(id, text, true, accel)
}

#[cfg(target_os = "macos")]
fn item_accel(id: &str, text: &str, accel: Option<MenuAccel>, capturing: bool) -> MenuItem {
    let accel = (!capturing)
        .then(|| accel.and_then(MenuAccel::to_accelerator))
        .flatten();
    MenuItem::with_id(id, text, true, accel)
}

#[cfg(target_os = "macos")]
fn predefined_or_placeholder(
    capturing: bool,
    label: &str,
    predefined: impl FnOnce() -> PredefinedMenuItem,
) -> Box<dyn IsMenuItem> {
    if capturing {
        Box::new(MenuItem::new(label, false, None))
    } else {
        Box::new(predefined())
    }
}

#[cfg(target_os = "macos")]
fn build_and_install(accels: &MenuAccelerators) {
    let capturing = CAPTURING.load(Ordering::SeqCst);
    let cmd = Modifiers::META;
    let version = env!("CARGO_PKG_VERSION");
    let about = AboutMetadata {
        name: Some("Dawn FM".into()),
        version: Some(version.into()),
        short_version: Some(version.into()),
        copyright: Some("GPL-3.0 · Based on BitChord by jackychan4891".into()),
        ..Default::default()
    };
    let sep = PredefinedMenuItem::separator;

    let app = Submenu::new("Dawn FM", true);
    let controls = Submenu::new("Controls", true);
    let view = Submenu::new("View", true);
    let window = Submenu::new("Window", true);
    let help = Submenu::new("Help", true);

    let hide_item = predefined_or_placeholder(capturing, "Hide Dawn FM", || {
        PredefinedMenuItem::hide(Some("Hide Dawn FM"))
    });
    let hide_others_item = predefined_or_placeholder(capturing, "Hide Others", || {
        PredefinedMenuItem::hide_others(None)
    });
    let fullscreen_item = predefined_or_placeholder(capturing, "Enter Full Screen", || {
        PredefinedMenuItem::fullscreen(None)
    });
    let close_window_item = predefined_or_placeholder(capturing, "Close", || {
        PredefinedMenuItem::close_window(None)
    });
    let minimize_item = predefined_or_placeholder(capturing, "Minimize", || {
        PredefinedMenuItem::minimize(None)
    });

    let built = (|| -> tray_icon::menu::Result<Menu> {
        app.append_items(&[
            &PredefinedMenuItem::about(Some("About Dawn FM"), Some(about)),
            &sep(),
            &item_accel("mb-settings", "Settings…", accels.settings, capturing),
            &sep(),
            &PredefinedMenuItem::services(None),
            &sep(),
            hide_item.as_ref(),
            hide_others_item.as_ref(),
            &PredefinedMenuItem::show_all(None),
            &sep(),
            // Ours, not AppKit's terminate: the app saves its state on the way out.
            &item("mb-quit", "Quit Dawn FM", cmd, Some(Code::KeyQ), capturing),
        ])?;
        controls.append_items(&[
            &item_accel("mb-toggle", "Play / Pause", accels.toggle, capturing),
            &item_accel("mb-next", "Next", accels.next, capturing),
            &item_accel("mb-prev", "Previous", accels.prev, capturing),
            &sep(),
            &item_accel("mb-vol-up", "Increase Volume", accels.volume_up, capturing),
            &item_accel("mb-vol-down", "Decrease Volume", accels.volume_down, capturing),
        ])?;
        view.append_items(&[
            &item_accel("mb-lyrics", "Lyrics", accels.lyrics, capturing),
            &item_accel("mb-queue", "Up Next", accels.up_next, capturing),
            &sep(),
            &item_accel("mb-mini", "Mini Player", accels.mini, capturing),
            fullscreen_item.as_ref(),
        ])?;
        window.append_items(&[
            close_window_item.as_ref(),
            minimize_item.as_ref(),
            &PredefinedMenuItem::maximize(Some("Zoom")),
            &sep(),
            &PredefinedMenuItem::bring_all_to_front(None),
        ])?;
        help.append_items(&[
            &MenuItem::with_id("mb-site", "Dawn FM on GitHub", true, None),
            &MenuItem::with_id("mb-issue", "Report a Problem…", true, None),
        ])?;
        Menu::with_items(&[&app, &controls, &view, &window, &help])
    })();
    let menu = match built {
        Ok(m) => m,
        Err(e) => return log::warn!("menubar: couldn't build the menu: {e}"),
    };
    menu.init_for_nsapp();
    window.set_as_windows_menu_for_nsapp();
    help.set_as_help_menu_for_nsapp();
    // Keep the current menu alive for AppKit and drop any superseded menu cleanly.
    CURRENT_MENU.with(|slot| *slot.borrow_mut() = Some(menu));
}

/// Build the menu bar and route its clicks. Call once, on the main thread, once the
/// app has finished launching. Also takes over the menu click handler for the
/// tray's Show and Quit (there is one handler per process).
#[cfg(target_os = "macos")]
pub fn install(wake: impl Fn() + Send + 'static) {
    *WAKE.lock_unpoisoned() = Some(Box::new(wake));
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let id = e.id.as_ref();
        match id {
            "mb-site" => open(REPO),
            "mb-issue" => open(&format!("{REPO}/issues/new")),
            _ => {
                if let Some((_, c)) = ITEMS.iter().find(|(i, _)| *i == id) {
                    PENDING.lock_unpoisoned().push(*c);
                    if let Some(wake) = WAKE.lock_unpoisoned().as_ref() {
                        wake();
                    }
                }
            }
        }
    }));

    let mut last = LAST_ACCELS.lock_unpoisoned();
    let initial = last.get_or_insert_with(MenuAccelerators::app_defaults).clone();
    drop(last);
    build_and_install(&initial);
    log::info!("menubar: installed");
}

#[cfg(not(target_os = "macos"))]
pub fn install(_wake: impl Fn() + Send + 'static) {}

/// Temporarily strip all macOS menu bar key equivalents while capturing a
/// keyboard shortcut so AppKit does not swallow `Cmd+W`, `Cmd+H`, `Cmd+Q`, etc.
/// Restores full accelerators and predefined items when `on` returns to `false`.
#[cfg(target_os = "macos")]
pub fn set_capturing(on: bool) {
    if CAPTURING.swap(on, Ordering::SeqCst) == on {
        return;
    }
    let accels = LAST_ACCELS
        .lock_unpoisoned()
        .clone()
        .unwrap_or_else(MenuAccelerators::app_defaults);
    build_and_install(&accels);
}

#[cfg(not(target_os = "macos"))]
pub fn set_capturing(_on: bool) {}

/// Rebuild the macOS menu bar with updated accelerators (avoiding `muda`'s
/// `set_accelerator(None)` no-op bug on macOS). No-op if unchanged.
#[cfg(target_os = "macos")]
pub fn sync(accels: &MenuAccelerators) {
    let mut last = LAST_ACCELS.lock_unpoisoned();
    if last.as_ref() == Some(accels) {
        return;
    }
    *last = Some(accels.clone());
    drop(last);
    if CAPTURING.load(Ordering::SeqCst) {
        return;
    }
    build_and_install(accels);
}

#[cfg(not(target_os = "macos"))]
pub fn sync(_accels: &MenuAccelerators) {}

#[cfg(target_os = "macos")]
fn open(url: &str) {
    let _ = std::process::Command::new("open").arg(url).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique() {
        let mut ids: Vec<_> = ITEMS.iter().map(|(i, _)| *i).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), ITEMS.len());
    }

    #[test]
    fn bare_keys_do_not_install_menu_accelerators() {
        let space = MenuAccel {
            command: false,
            alt: false,
            ctrl: false,
            shift: false,
            key: egui::Key::Space,
        };
        assert_eq!(space.to_accelerator(), None);

        let shift_l = MenuAccel {
            command: false,
            alt: false,
            ctrl: false,
            shift: true,
            key: egui::Key::L,
        };
        assert_eq!(shift_l.to_accelerator(), None);
    }

    #[test]
    fn modified_keys_map_to_accelerators() {
        let mini = MenuAccel {
            command: true,
            alt: true,
            ctrl: false,
            shift: false,
            key: egui::Key::M,
        };
        let expected_cmd = if cfg!(target_os = "macos") {
            Modifiers::META
        } else {
            Modifiers::CONTROL
        };
        assert_eq!(
            mini.to_accelerator(),
            Some(Accelerator::new(expected_cmd | Modifiers::ALT, Code::KeyM))
        );
    }
}
