//! Customizable keyboard shortcuts: identifiers, cross-platform bindings,
//! input matching/capture, formatting, persistence, and conflict detection.

use std::collections::BTreeMap;

/// Every user-configurable keyboard shortcut in Dawn FM.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum ShortcutId {
    TogglePlay,
    NextTrack,
    PrevTrack,
    VolumeUp,
    VolumeDown,
    ToggleLyrics,
    NowPlayingLyrics,
    NowPlayingUpNext,
    Fullscreen,
    MiniPlayer,
    Search,
    Back,
    Forward,
    Settings,
    QuitWindow,
}

impl ShortcutId {
    /// All shortcut identifiers in display order.
    pub const ALL: [Self; 15] = [
        Self::TogglePlay,
        Self::NextTrack,
        Self::PrevTrack,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::ToggleLyrics,
        Self::NowPlayingLyrics,
        Self::NowPlayingUpNext,
        Self::Fullscreen,
        Self::MiniPlayer,
        Self::Search,
        Self::Back,
        Self::Forward,
        Self::Settings,
        Self::QuitWindow,
    ];

    /// Human-readable label shown in Settings › Keyboard shortcuts.
    pub fn label(self) -> &'static str {
        match self {
            Self::TogglePlay => "Play / Pause",
            Self::NextTrack => "Next track",
            Self::PrevTrack => "Previous track",
            Self::VolumeUp => "Volume up",
            Self::VolumeDown => "Volume down",
            Self::ToggleLyrics => "Toggle lyrics",
            Self::NowPlayingLyrics => "Open lyrics",
            Self::NowPlayingUpNext => "Open Up Next",
            Self::Fullscreen => "Toggle fullscreen",
            Self::MiniPlayer => "Toggle mini player",
            Self::Search => "Search",
            Self::Back => "Navigate back",
            Self::Forward => "Navigate forward",
            Self::Settings => "Settings",
            Self::QuitWindow => "Close / Quit window",
        }
    }

    /// Built-in default binding for this action.
    pub fn default_binding(self) -> Binding {
        match self {
            Self::TogglePlay => Binding::key(egui::Key::Space),
            Self::NextTrack => Binding::cmd(egui::Key::ArrowRight),
            Self::PrevTrack => Binding::cmd(egui::Key::ArrowLeft),
            Self::VolumeUp => Binding::cmd(egui::Key::ArrowUp),
            Self::VolumeDown => Binding::cmd(egui::Key::ArrowDown),
            Self::ToggleLyrics => Binding::cmd(egui::Key::L),
            Self::NowPlayingLyrics => Binding::key(egui::Key::L),
            Self::NowPlayingUpNext => Binding::key(egui::Key::Q),
            Self::Fullscreen => Binding::key(egui::Key::F),
            Self::MiniPlayer => Binding {
                command: true,
                ctrl: false,
                alt: true,
                shift: false,
                key: egui::Key::M,
            },
            Self::Search => Binding::cmd(egui::Key::F),
            Self::Back => Binding {
                command: false,
                ctrl: false,
                alt: true,
                shift: false,
                key: egui::Key::ArrowLeft,
            },
            Self::Forward => Binding {
                command: false,
                ctrl: false,
                alt: true,
                shift: false,
                key: egui::Key::ArrowRight,
            },
            Self::Settings => Binding::cmd(egui::Key::Comma),
            Self::QuitWindow => Binding::cmd(egui::Key::W),
        }
    }
}

/// A cross-platform keyboard shortcut binding.
///
/// Using explicit booleans avoids `egui::Modifiers`'s `mac_cmd` / `ctrl` ambiguity
/// between macOS (`command` = ⌘, `ctrl` = ⌃) and Windows/Linux (`command` = Ctrl).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Binding {
    #[serde(default)]
    pub command: bool,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    pub key: egui::Key,
}

impl Binding {
    /// A binding with no modifiers.
    pub const fn key(key: egui::Key) -> Self {
        Self {
            command: false,
            ctrl: false,
            alt: false,
            shift: false,
            key,
        }
    }

    /// A binding with `Cmd` (macOS) / `Ctrl` (Windows/Linux).
    pub const fn cmd(key: egui::Key) -> Self {
        Self {
            command: true,
            ctrl: false,
            alt: false,
            shift: false,
            key,
        }
    }

    /// Construct a binding from live `egui::Modifiers` and a key.
    pub fn from_input(m: egui::Modifiers, key: egui::Key) -> Self {
        let binding = if cfg!(target_os = "macos") {
            Self {
                command: m.command || m.mac_cmd,
                ctrl: m.ctrl,
                alt: m.alt,
                shift: m.shift,
                key,
            }
        } else {
            Self {
                command: m.command || m.ctrl,
                ctrl: false,
                alt: m.alt,
                shift: m.shift,
                key,
            }
        };
        binding.normalize()
    }

    /// Canonicalize platform modifier flags (`ctrl` collapses into `command` off macOS).
    pub fn normalize(self) -> Self {
        #[cfg(target_os = "macos")]
        {
            self
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self {
                command: self.command || self.ctrl,
                ctrl: false,
                ..self
            }
        }
    }

    /// Whether `m` exactly matches this binding's modifier state on the current OS.
    pub fn matches_input(&self, m: egui::Modifiers) -> bool {
        let b = self.normalize();
        if cfg!(target_os = "macos") {
            let cmd = m.command || m.mac_cmd;
            b.command == cmd && b.ctrl == m.ctrl && b.alt == m.alt && b.shift == m.shift
        } else {
            let cmd = m.command || m.ctrl;
            b.command == cmd && !b.ctrl && b.alt == m.alt && b.shift == m.shift
        }
    }
}

/// Conflict detected for a shortcut binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// Another configurable app shortcut uses the same binding.
    App(ShortcutId),
    /// A built-in / OS-reserved shortcut uses the same binding.
    Reserved(&'static str),
}

/// User-configured shortcut table, persisted with serde.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Shortcuts {
    bindings: BTreeMap<ShortcutId, Option<Binding>>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        let mut bindings = BTreeMap::new();
        for id in ShortcutId::ALL {
            bindings.insert(id, Some(id.default_binding().normalize()));
        }
        Self { bindings }
    }
}

impl Shortcuts {
    /// Current binding for `id`, or `None` if explicitly cleared.
    /// Unknown/newly added IDs missing from older persisted state fall back to their default.
    pub fn get(&self, id: ShortcutId) -> Option<Binding> {
        match self.bindings.get(&id) {
            Some(opt) => opt.map(Binding::normalize),
            None => Some(id.default_binding().normalize()),
        }
    }

    /// Set (or clear with `None`) the binding for `id`.
    pub fn set(&mut self, id: ShortcutId, binding: Option<Binding>) {
        self.bindings.insert(id, binding.map(Binding::normalize));
    }

    /// Restore `id` to its built-in default binding.
    pub fn reset(&mut self, id: ShortcutId) {
        self.bindings
            .insert(id, Some(id.default_binding().normalize()));
    }

    /// Restore every shortcut to its built-in default binding.
    pub fn reset_all(&mut self) {
        *self = Self::default();
    }

    /// Whether `id` currently matches its built-in default binding.
    pub fn is_default(&self, id: ShortcutId) -> bool {
        self.get(id) == Some(id.default_binding().normalize())
    }

    /// True if `id` is bound and its exact modifiers + key were pressed this frame.
    pub fn matches(&self, id: ShortcutId, i: &egui::InputState) -> bool {
        let Some(b) = self.get(id) else {
            return false;
        };
        b.matches_input(i.modifiers) && i.key_pressed(b.key)
    }

    /// Like [`Self::matches`], but ignores key-repeat events.
    pub fn matches_no_repeat(&self, id: ShortcutId, i: &egui::InputState) -> bool {
        let Some(b) = self.get(id) else {
            return false;
        };
        i.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } if *key == b.key && b.matches_input(*modifiers)
            )
        })
    }

    /// Human-readable display label for a single `egui::Key`.
    pub fn format_key(key: egui::Key) -> &'static str {
        match key {
            egui::Key::ArrowLeft => "←",
            egui::Key::ArrowRight => "→",
            egui::Key::ArrowUp => "↑",
            egui::Key::ArrowDown => "↓",
            egui::Key::Space => "Space",
            egui::Key::Escape => "Esc",
            egui::Key::Minus => "-",
            egui::Key::Quote => "'",
            _ => key.symbol_or_name(),
        }
    }

    /// Format live `egui::Modifiers` using OS-native modifier symbols/names.
    pub fn format_modifiers(m: egui::Modifiers) -> String {
        if cfg!(target_os = "macos") {
            format_modifier_flags(m.command || m.mac_cmd, m.ctrl, m.alt, m.shift)
        } else {
            format_modifier_flags(m.command || m.ctrl, false, m.alt, m.shift)
        }
    }

    /// Format a binding for display using OS-native modifier symbols/names.
    pub fn format_binding(b: Binding) -> String {
        let b = b.normalize();
        let mut out = format_modifier_flags(b.command, b.ctrl, b.alt, b.shift);
        out.push_str(Self::format_key(b.key));
        out
    }

    /// Capture a newly pressed key combination from `egui::InputState`.
    ///
    /// Ignores standalone modifier key presses and returns `Some(Err("Escape cancels"))`
    /// when `Escape` is pressed. Also handles `Event::Copy`, `Event::Cut`, and
    /// `Event::Paste` since `egui_winit` intercepts `Cmd/Ctrl+C/X/V` into those events.
    pub fn capture_from_input(i: &egui::InputState) -> Option<Result<Binding, &'static str>> {
        for event in &i.events {
            match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } => {
                    if is_modifier_key(*key) {
                        continue;
                    }
                    if *key == egui::Key::Escape {
                        return Some(Err("Escape cancels"));
                    }
                    return Some(Ok(Binding::from_input(*modifiers, *key)));
                }
                egui::Event::Copy => return Some(Ok(Binding::cmd(egui::Key::C))),
                egui::Event::Cut => return Some(Ok(Binding::cmd(egui::Key::X))),
                egui::Event::Paste(_) => return Some(Ok(Binding::cmd(egui::Key::V))),
                _ => {}
            }
        }
        None
    }

    /// Conflicts for the current binding of `id` (empty if cleared or unique).
    pub fn conflicts(&self, id: ShortcutId) -> Vec<Conflict> {
        let Some(binding) = self.get(id) else {
            return Vec::new();
        };
        self.conflicts_for_binding(Some(id), binding)
    }

    /// Conflicts for a candidate `binding`, optionally excluding `exclude`.
    pub fn conflicts_for_binding(
        &self,
        exclude: Option<ShortcutId>,
        binding: Binding,
    ) -> Vec<Conflict> {
        let norm = binding.normalize();
        let mut out = Vec::new();

        for other in ShortcutId::ALL {
            if Some(other) == exclude {
                continue;
            }
            if self.get(other) == Some(norm) {
                out.push(Conflict::App(other));
            }
        }

        if let Some(reason) = reserved_conflict(norm) {
            out.push(Conflict::Reserved(reason));
        }

        out
    }
}

fn format_modifier_flags(command: bool, ctrl: bool, alt: bool, shift: bool) -> String {
    let mut out = String::new();
    if cfg!(target_os = "macos") {
        if ctrl {
            out.push('⌃');
        }
        if alt {
            out.push('⌥');
        }
        if shift {
            out.push('⇧');
        }
        if command {
            out.push('⌘');
        }
    } else {
        if command || ctrl {
            out.push_str("Ctrl+");
        }
        if alt {
            out.push_str("Alt+");
        }
        if shift {
            out.push_str("Shift+");
        }
    }
    out
}

fn is_modifier_key(key: egui::Key) -> bool {
    matches!(
        key,
        egui::Key::ShiftLeft
            | egui::Key::ShiftRight
            | egui::Key::ControlLeft
            | egui::Key::ControlRight
            | egui::Key::AltLeft
            | egui::Key::AltRight
            | egui::Key::SuperLeft
            | egui::Key::SuperRight
            | egui::Key::Fn
    )
}

fn reserved_conflict(norm: Binding) -> Option<&'static str> {
    if norm == Binding::cmd(egui::Key::Q) {
        return Some("Quit app");
    }
    if norm == Binding::cmd(egui::Key::Plus)
        || norm == Binding::cmd(egui::Key::Equals)
        || norm == Binding::cmd(egui::Key::Minus)
        || norm == Binding::cmd(egui::Key::Num0)
    {
        return Some("Zoom");
    }
    if norm == Binding::cmd(egui::Key::C) {
        return Some("Copy");
    }
    if norm == Binding::cmd(egui::Key::V) {
        return Some("Paste");
    }
    if norm == Binding::cmd(egui::Key::X) {
        return Some("Cut");
    }
    if norm == Binding::cmd(egui::Key::A) {
        return Some("Select all");
    }
    if norm == Binding::cmd(egui::Key::Z) {
        return Some("Undo");
    }
    if norm
        == (Binding {
            command: true,
            ctrl: false,
            alt: false,
            shift: true,
            key: egui::Key::Z,
        })
    {
        return Some("Redo");
    }

    #[cfg(target_os = "macos")]
    {
        if norm == Binding::cmd(egui::Key::H) {
            return Some("Hide Dawn FM");
        }
        if norm
            == (Binding {
                command: true,
                ctrl: false,
                alt: true,
                shift: false,
                key: egui::Key::H,
            })
        {
            return Some("Hide Others");
        }
        if norm == Binding::cmd(egui::Key::M) {
            return Some("Minimize");
        }
        if norm
            == (Binding {
                command: true,
                ctrl: true,
                alt: false,
                shift: false,
                key: egui::Key::F,
            })
        {
            return Some("macOS Fullscreen");
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        if norm == Binding::cmd(egui::Key::Y) {
            return Some("Redo");
        }
        if norm
            == (Binding {
                command: false,
                ctrl: false,
                alt: true,
                shift: false,
                key: egui::Key::F4,
            })
        {
            return Some("Close window");
        }
        if norm == Binding::key(egui::Key::F11) {
            return Some("Fullscreen");
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_have_no_conflicts() {
        let shortcuts = Shortcuts::default();
        for id in ShortcutId::ALL {
            assert!(
                shortcuts.conflicts(id).is_empty(),
                "default shortcut {id:?} has unexpected conflicts: {:?}",
                shortcuts.conflicts(id)
            );
            assert!(shortcuts.is_default(id));
        }
    }

    #[test]
    fn duplicate_app_binding_triggers_conflict() {
        let mut shortcuts = Shortcuts::default();
        let search_binding = shortcuts.get(ShortcutId::Search).unwrap();
        shortcuts.set(ShortcutId::ToggleLyrics, Some(search_binding));

        assert_eq!(
            shortcuts.conflicts(ShortcutId::ToggleLyrics),
            vec![Conflict::App(ShortcutId::Search)]
        );
        assert_eq!(
            shortcuts.conflicts(ShortcutId::Search),
            vec![Conflict::App(ShortcutId::ToggleLyrics)]
        );
    }

    #[test]
    fn reserved_shortcuts_trigger_conflict() {
        let shortcuts = Shortcuts::default();

        assert_eq!(
            shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::Q)),
            vec![Conflict::Reserved("Quit app")]
        );
        assert_eq!(
            shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::Plus)),
            vec![Conflict::Reserved("Zoom")]
        );
        assert_eq!(
            shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::Equals)),
            vec![Conflict::Reserved("Zoom")]
        );
        assert_eq!(
            shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::Minus)),
            vec![Conflict::Reserved("Zoom")]
        );
        assert_eq!(
            shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::Num0)),
            vec![Conflict::Reserved("Zoom")]
        );

        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::H)),
                vec![Conflict::Reserved("Hide Dawn FM")]
            );
            assert_eq!(
                shortcuts.conflicts_for_binding(
                    None,
                    Binding {
                        command: true,
                        ctrl: false,
                        alt: true,
                        shift: false,
                        key: egui::Key::H,
                    }
                ),
                vec![Conflict::Reserved("Hide Others")]
            );
            assert_eq!(
                shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::M)),
                vec![Conflict::Reserved("Minimize")]
            );
            assert_eq!(
                shortcuts.conflicts_for_binding(
                    None,
                    Binding {
                        command: true,
                        ctrl: true,
                        alt: false,
                        shift: false,
                        key: egui::Key::F,
                    }
                ),
                vec![Conflict::Reserved("macOS Fullscreen")]
            );
        }

        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(
                shortcuts.conflicts_for_binding(
                    None,
                    Binding {
                        command: false,
                        ctrl: false,
                        alt: true,
                        shift: false,
                        key: egui::Key::F4,
                    }
                ),
                vec![Conflict::Reserved("Close window")]
            );
            assert_eq!(
                shortcuts.conflicts_for_binding(None, Binding::key(egui::Key::F11)),
                vec![Conflict::Reserved("Fullscreen")]
            );
        }
    }

    #[test]
    fn json_roundtrip_preserves_custom_and_cleared_bindings() {
        let mut shortcuts = Shortcuts::default();
        let custom = Binding {
            command: true,
            ctrl: false,
            alt: false,
            shift: true,
            key: egui::Key::P,
        };
        shortcuts.set(ShortcutId::TogglePlay, Some(custom));
        shortcuts.set(ShortcutId::Fullscreen, None);

        let json = serde_json::to_string(&shortcuts).expect("serialize shortcuts");
        let decoded: Shortcuts = serde_json::from_str(&json).expect("deserialize shortcuts");

        assert_eq!(decoded.get(ShortcutId::TogglePlay), Some(custom));
        assert_eq!(decoded.get(ShortcutId::Fullscreen), None);
        assert_eq!(
            decoded.get(ShortcutId::Search),
            Some(ShortcutId::Search.default_binding().normalize())
        );

        // Partial JSON missing newer ShortcutIds falls back to defaults.
        let partial: Shortcuts =
            serde_json::from_str(r#"{"bindings":{"Fullscreen":null}}"#).expect("partial");
        assert_eq!(partial.get(ShortcutId::Fullscreen), None);
        assert_eq!(
            partial.get(ShortcutId::TogglePlay),
            Some(ShortcutId::TogglePlay.default_binding().normalize())
        );
    }

    #[test]
    fn capture_ignores_standalone_modifiers_and_cancels_on_escape() {
        let mut input = egui::InputState::default();
        input.events.push(egui::Event::Key {
            key: egui::Key::SuperLeft,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        });
        assert_eq!(Shortcuts::capture_from_input(&input), None);

        input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        assert_eq!(
            Shortcuts::capture_from_input(&input),
            Some(Err("Escape cancels"))
        );

        input.events.clear();
        input.events.push(egui::Event::Key {
            key: egui::Key::K,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        });
        assert_eq!(
            Shortcuts::capture_from_input(&input),
            Some(Ok(Binding {
                command: true,
                ctrl: false,
                alt: false,
                shift: true,
                key: egui::Key::K,
            }))
        );
    }

    #[test]
    fn matches_and_reset_work() {
        let mut shortcuts = Shortcuts::default();
        let mut input = egui::InputState::default();
        input.modifiers = egui::Modifiers::COMMAND;
        input.events.push(egui::Event::Key {
            key: egui::Key::F,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        });

        assert!(shortcuts.matches(ShortcutId::Search, &input));
        assert!(!shortcuts.matches(ShortcutId::Fullscreen, &input));

        shortcuts.set(ShortcutId::Search, None);
        assert!(!shortcuts.matches(ShortcutId::Search, &input));
        assert!(!shortcuts.is_default(ShortcutId::Search));

        shortcuts.reset(ShortcutId::Search);
        assert!(shortcuts.is_default(ShortcutId::Search));
        assert!(shortcuts.matches(ShortcutId::Search, &input));
    }

    #[test]
    fn format_binding_uses_platform_conventions() {
        let b = Binding {
            command: true,
            ctrl: false,
            alt: true,
            shift: false,
            key: egui::Key::M,
        };
        let formatted = Shortcuts::format_binding(b);
        #[cfg(target_os = "macos")]
        assert_eq!(formatted, "⌥⌘M");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(formatted, "Ctrl+Alt+M");

        assert_eq!(
            Shortcuts::format_binding(Binding::key(egui::Key::Space)),
            "Space"
        );
    }

    #[test]
    fn capture_from_input_captures_clipboard_copy_cut_paste_and_triggers_reserved_conflict() {
        let shortcuts = Shortcuts::default();

        for (event, expected_key, expected_reason) in [
            (egui::Event::Copy, egui::Key::C, "Copy"),
            (egui::Event::Cut, egui::Key::X, "Cut"),
            (egui::Event::Paste(String::new()), egui::Key::V, "Paste"),
        ] {
            let mut input = egui::InputState::default();
            input.events.push(event);
            let captured = Shortcuts::capture_from_input(&input)
                .expect("clipboard event should capture")
                .expect("clipboard event should succeed");
            assert_eq!(captured, Binding::cmd(expected_key));
            assert_eq!(
                shortcuts.conflicts_for_binding(None, captured),
                vec![Conflict::Reserved(expected_reason)]
            );
        }

        assert_eq!(
            shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::A)),
            vec![Conflict::Reserved("Select all")]
        );
        assert_eq!(
            shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::Z)),
            vec![Conflict::Reserved("Undo")]
        );
        assert_eq!(
            shortcuts.conflicts_for_binding(
                None,
                Binding {
                    command: true,
                    ctrl: false,
                    alt: false,
                    shift: true,
                    key: egui::Key::Z,
                }
            ),
            vec![Conflict::Reserved("Redo")]
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            shortcuts.conflicts_for_binding(None, Binding::cmd(egui::Key::Y)),
            vec![Conflict::Reserved("Redo")]
        );
    }

    #[test]
    fn format_modifiers_formats_active_modifiers() {
        assert_eq!(Shortcuts::format_modifiers(egui::Modifiers::NONE), "");

        let mods = egui::Modifiers {
            alt: true,
            ctrl: true,
            shift: true,
            mac_cmd: true,
            command: true,
        };
        let formatted = Shortcuts::format_modifiers(mods);
        #[cfg(target_os = "macos")]
        assert_eq!(formatted, "⌃⌥⇧⌘");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(formatted, "Ctrl+Alt+Shift+");

        let cmd_only = egui::Modifiers::COMMAND;
        #[cfg(target_os = "macos")]
        assert_eq!(Shortcuts::format_modifiers(cmd_only), "⌘");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(Shortcuts::format_modifiers(cmd_only), "Ctrl+");
    }
}
