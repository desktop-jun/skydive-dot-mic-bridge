//! User-configured Skydive launch shortcuts.
//!
//! This crate never assumes a default shortcut (the application's default
//! lives in `smb_core::config`). The only shortcut that can be sent is one
//! explicitly parsed from the settings through
//! [`ShortcutSpec::parse`] (for example from
//! `smb_core::config::AppConfig::skydive_launch_shortcut`) and handed to the
//! controller. When no shortcut is configured, nothing is sent.
//!
//! [`WindowsShortcutSender`] sends a complete press-and-release sequence with
//! `SendInput`, which is the documented public Windows way to inject keyboard
//! input. It is used only to launch Skydive when the user has configured a
//! shortcut.

use std::fmt;
use std::mem::size_of;

/// Modifier keys of a [`ShortcutSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    /// `Ctrl` modifier.
    pub ctrl: bool,
    /// `Alt` modifier.
    pub alt: bool,
    /// `Shift` modifier.
    pub shift: bool,
    /// `Win` modifier.
    pub win: bool,
}

impl Modifiers {
    /// True when no modifier is set.
    pub fn is_empty(&self) -> bool {
        !(self.ctrl || self.alt || self.shift || self.win)
    }

    /// Canonical modifier prefix, for example `Ctrl+Shift`.
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.win {
            parts.push("Win");
        }
        parts.join("+")
    }
}

/// Named non-modifier keys supported in a [`ShortcutSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NamedKey {
    /// Space bar.
    Space,
    /// Enter / Return.
    Enter,
    /// Tab.
    Tab,
    /// Escape.
    Escape,
    /// Backspace.
    Backspace,
    /// Delete.
    Delete,
    /// Insert.
    Insert,
    /// Home.
    Home,
    /// End.
    End,
    /// Page Up.
    PageUp,
    /// Page Down.
    PageDown,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
}

impl NamedKey {
    /// Canonical name used in [`ShortcutSpec::canonical_string`].
    pub const fn label(self) -> &'static str {
        match self {
            Self::Space => "Space",
            Self::Enter => "Enter",
            Self::Tab => "Tab",
            Self::Escape => "Escape",
            Self::Backspace => "Backspace",
            Self::Delete => "Delete",
            Self::Insert => "Insert",
            Self::Home => "Home",
            Self::End => "End",
            Self::PageUp => "PageUp",
            Self::PageDown => "PageDown",
            Self::Up => "Up",
            Self::Down => "Down",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }

    /// Windows virtual-key code.
    pub const fn virtual_key(self) -> u8 {
        match self {
            Self::Space => 0x20,
            Self::Enter => 0x0D,
            Self::Tab => 0x09,
            Self::Escape => 0x1B,
            Self::Backspace => 0x08,
            Self::Delete => 0x2E,
            Self::Insert => 0x2D,
            Self::Home => 0x24,
            Self::End => 0x23,
            Self::PageUp => 0x21,
            Self::PageDown => 0x22,
            Self::Up => 0x26,
            Self::Down => 0x28,
            Self::Left => 0x25,
            Self::Right => 0x27,
        }
    }

    fn parse(token: &str) -> Option<Self> {
        let lower = token.to_ascii_lowercase();
        Some(match lower.as_str() {
            "space" => Self::Space,
            "enter" | "return" => Self::Enter,
            "tab" => Self::Tab,
            "escape" | "esc" => Self::Escape,
            "backspace" => Self::Backspace,
            "delete" | "del" => Self::Delete,
            "insert" | "ins" => Self::Insert,
            "home" => Self::Home,
            "end" => Self::End,
            "pageup" | "pgup" => Self::PageUp,
            "pagedown" | "pgdn" => Self::PageDown,
            "up" => Self::Up,
            "down" => Self::Down,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => return None,
        })
    }
}

/// A supported non-modifier key of a [`ShortcutSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutKey {
    /// A letter `A`–`Z` or digit `0`–`9`.
    Char(char),
    /// A function key `F1`–`F24`.
    Function(u8),
    /// A named key.
    Named(NamedKey),
}

impl ShortcutKey {
    /// Windows virtual-key code.
    pub const fn virtual_key(self) -> u8 {
        match self {
            Self::Char(ch) => ch as u8,
            Self::Function(number) => 0x70 + (number - 1),
            Self::Named(key) => key.virtual_key(),
        }
    }

    /// Canonical key label.
    pub fn label(self) -> String {
        match self {
            Self::Char(ch) => ch.to_string(),
            Self::Function(number) => format!("F{number}"),
            Self::Named(key) => key.label().to_string(),
        }
    }

    fn parse(token: &str) -> Result<Self, ShortcutError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(ShortcutError::InvalidSyntax(token.to_string()));
        }
        let mut chars = trimmed.chars();
        let first = chars.next().expect("non-empty");
        let rest = chars.as_str();
        if rest.is_empty() && first.is_ascii_alphanumeric() {
            return Ok(Self::Char(first.to_ascii_uppercase()));
        }
        let upper = trimmed.to_ascii_uppercase();
        if let Some(digits) = upper.strip_prefix('F') {
            if !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit()) {
                let number = digits
                    .parse::<u8>()
                    .map_err(|_| ShortcutError::UnknownKey(token.to_string()))?;
                if (1..=24).contains(&number) {
                    return Ok(Self::Function(number));
                }
                return Err(ShortcutError::UnknownKey(token.to_string()));
            }
        }
        NamedKey::parse(trimmed)
            .map(Self::Named)
            .ok_or_else(|| ShortcutError::UnknownKey(token.to_string()))
    }
}

/// A parsed, validated keyboard shortcut.
///
/// Construction is only possible through [`ShortcutSpec::parse`], which
/// rejects empty input, unknown keys, duplicate modifiers, multiple keys, and
/// shortcuts without any modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShortcutSpec {
    modifiers: Modifiers,
    key: ShortcutKey,
}

impl ShortcutSpec {
    /// Parse and validate a shortcut such as `"Ctrl+Space"`, `"Alt+Space"`,
    /// or `"Ctrl+Shift+S"`.
    ///
    /// Modifier names are case-insensitive (`Ctrl`/`Control`, `Alt`,
    /// `Shift`, `Win`/`Windows`/`Meta`/`Super`). At least one modifier and
    /// exactly one non-modifier key are required.
    pub fn parse(input: &str) -> Result<Self, ShortcutError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(ShortcutError::Empty);
        }
        let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
        if parts.iter().any(|part| part.is_empty()) {
            return Err(ShortcutError::InvalidSyntax(input.to_string()));
        }
        let mut modifiers = Modifiers::default();
        let mut key: Option<ShortcutKey> = None;
        for part in parts {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => {
                    if modifiers.ctrl {
                        return Err(ShortcutError::DuplicateModifier("Ctrl".to_string()));
                    }
                    modifiers.ctrl = true;
                }
                "alt" => {
                    if modifiers.alt {
                        return Err(ShortcutError::DuplicateModifier("Alt".to_string()));
                    }
                    modifiers.alt = true;
                }
                "shift" => {
                    if modifiers.shift {
                        return Err(ShortcutError::DuplicateModifier("Shift".to_string()));
                    }
                    modifiers.shift = true;
                }
                "win" | "windows" | "meta" | "super" => {
                    if modifiers.win {
                        return Err(ShortcutError::DuplicateModifier("Win".to_string()));
                    }
                    modifiers.win = true;
                }
                _ => {
                    if key.is_some() {
                        return Err(ShortcutError::MultipleKeys(input.to_string()));
                    }
                    key = Some(ShortcutKey::parse(part)?);
                }
            }
        }
        let key = key.ok_or_else(|| ShortcutError::MissingKey(input.to_string()))?;
        if modifiers.is_empty() {
            return Err(ShortcutError::MissingModifier(input.to_string()));
        }
        Ok(Self { modifiers, key })
    }

    /// The modifiers of this shortcut.
    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// The non-modifier key of this shortcut.
    pub fn key(&self) -> ShortcutKey {
        self.key
    }

    /// Virtual keys to press in order: modifiers first, then the key.
    pub fn virtual_keys(&self) -> Vec<u8> {
        let mut keys = Vec::with_capacity(5);
        if self.modifiers.ctrl {
            keys.push(0x11); // VK_CONTROL
        }
        if self.modifiers.alt {
            keys.push(0x12); // VK_MENU
        }
        if self.modifiers.shift {
            keys.push(0x10); // VK_SHIFT
        }
        if self.modifiers.win {
            keys.push(0x5B); // VK_LWIN
        }
        keys.push(self.key.virtual_key());
        keys
    }

    /// Canonical form, for example `"Ctrl+Shift+S"`.
    pub fn canonical_string(&self) -> String {
        format!("{}+{}", self.modifiers.label(), self.key.label())
    }
}

impl fmt::Display for ShortcutSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical_string())
    }
}

/// Error returned while parsing or sending a shortcut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutError {
    /// The shortcut text was empty.
    Empty,
    /// The shortcut text had invalid syntax (for example an empty token).
    InvalidSyntax(String),
    /// The same modifier was given more than once.
    DuplicateModifier(String),
    /// More than one non-modifier key was given.
    MultipleKeys(String),
    /// No non-modifier key was given.
    MissingKey(String),
    /// No modifier was given; unmodified shortcuts are rejected.
    MissingModifier(String),
    /// A key name was not recognized.
    UnknownKey(String),
    /// `SendInput` did not insert all keyboard events.
    SendInputFailed {
        /// Number of events `SendInput` reported as inserted.
        inserted: u32,
        /// Number of events that should have been inserted.
        expected: usize,
        /// System error detail.
        detail: String,
    },
}

impl fmt::Display for ShortcutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "shortcut is empty"),
            Self::InvalidSyntax(text) => write!(f, "invalid shortcut syntax: '{text}'"),
            Self::DuplicateModifier(modifier) => {
                write!(f, "duplicate modifier '{modifier}'")
            }
            Self::MultipleKeys(text) => {
                write!(f, "more than one non-modifier key in shortcut: '{text}'")
            }
            Self::MissingKey(text) => {
                write!(f, "shortcut has no non-modifier key: '{text}'")
            }
            Self::MissingModifier(text) => {
                write!(f, "shortcut must include at least one modifier: '{text}'")
            }
            Self::UnknownKey(key) => write!(f, "unknown key '{key}'"),
            Self::SendInputFailed {
                inserted,
                expected,
                detail,
            } => write!(
                f,
                "SendInput inserted {inserted} of {expected} keyboard events: {detail}"
            ),
        }
    }
}

impl std::error::Error for ShortcutError {}

/// Sends a parsed shortcut to the operating system.
///
/// The controller calls this only when Skydive is not running and a
/// user-configured launch shortcut exists.
pub trait ShortcutSender {
    /// Send the shortcut as a complete press-and-release sequence.
    fn send(&mut self, spec: &ShortcutSpec) -> Result<(), ShortcutError>;
}

/// Windows implementation of [`ShortcutSender`] using `SendInput`.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsShortcutSender;

#[cfg(windows)]
impl WindowsShortcutSender {
    /// Create a sender.
    pub fn new() -> Self {
        Self
    }
}

#[cfg(windows)]
impl ShortcutSender for WindowsShortcutSender {
    fn send(&mut self, spec: &ShortcutSpec) -> Result<(), ShortcutError> {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
            KEYEVENTF_KEYUP, VIRTUAL_KEY,
        };

        fn keyboard_input(virtual_key: u8, key_up: bool) -> INPUT {
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(u16::from(virtual_key)),
                        wScan: 0,
                        dwFlags: if key_up {
                            KEYEVENTF_KEYUP
                        } else {
                            KEYBD_EVENT_FLAGS(0)
                        },
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            }
        }

        let keys = spec.virtual_keys();
        let mut inputs = Vec::with_capacity(keys.len() * 2);
        for &key in &keys {
            inputs.push(keyboard_input(key, false));
        }
        for &key in keys.iter().rev() {
            inputs.push(keyboard_input(key, true));
        }
        let expected = inputs.len();
        let inserted = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
        if inserted as usize != expected {
            return Err(ShortcutError::SendInputFailed {
                inserted,
                expected,
                detail: windows::core::Error::from_win32().to_string(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_shortcuts() {
        let spec = ShortcutSpec::parse("Ctrl+Space").expect("valid");
        assert_eq!(
            spec.modifiers(),
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            }
        );
        assert_eq!(spec.key(), ShortcutKey::Named(NamedKey::Space));
        assert_eq!(spec.canonical_string(), "Ctrl+Space");
        assert_eq!(spec.to_string(), "Ctrl+Space");
        assert_eq!(spec.virtual_keys(), vec![0x11, 0x20]);

        let spec = ShortcutSpec::parse("Alt+Space").expect("valid");
        assert_eq!(spec.canonical_string(), "Alt+Space");
        assert_eq!(spec.virtual_keys(), vec![0x12, 0x20]);

        let spec = ShortcutSpec::parse("Ctrl+Shift+Space").expect("valid");
        assert_eq!(spec.canonical_string(), "Ctrl+Shift+Space");
        assert_eq!(spec.virtual_keys(), vec![0x11, 0x10, 0x20]);

        let spec = ShortcutSpec::parse("Ctrl+Shift+S").expect("valid");
        assert_eq!(spec.canonical_string(), "Ctrl+Shift+S");
        assert_eq!(spec.key(), ShortcutKey::Char('S'));
        assert_eq!(spec.virtual_keys(), vec![0x11, 0x10, 0x53]);
    }

    #[test]
    fn parsing_is_case_insensitive_and_trims_whitespace() {
        let spec = ShortcutSpec::parse("  ctrl + SHIFT + s ").expect("valid");
        assert_eq!(spec.canonical_string(), "Ctrl+Shift+S");
        let spec = ShortcutSpec::parse("control+win+F12").expect("valid");
        assert_eq!(spec.canonical_string(), "Ctrl+Win+F12");
        assert_eq!(spec.key(), ShortcutKey::Function(12));
        assert_eq!(spec.virtual_keys(), vec![0x11, 0x5B, 0x7B]);
        let spec = ShortcutSpec::parse("Ctrl+alt+delete").expect("valid");
        assert_eq!(spec.canonical_string(), "Ctrl+Alt+Delete");
        assert_eq!(spec.virtual_keys(), vec![0x11, 0x12, 0x2E]);
    }

    #[test]
    fn modifier_order_is_canonical() {
        let spec = ShortcutSpec::parse("Shift+Alt+Ctrl+1").expect("valid");
        assert_eq!(spec.canonical_string(), "Ctrl+Alt+Shift+1");
        assert_eq!(spec.virtual_keys(), vec![0x11, 0x12, 0x10, 0x31]);
    }

    #[test]
    fn rejects_empty_and_malformed_shortcuts() {
        assert_eq!(ShortcutSpec::parse(""), Err(ShortcutError::Empty));
        assert_eq!(ShortcutSpec::parse("   "), Err(ShortcutError::Empty));
        assert!(matches!(
            ShortcutSpec::parse("Ctrl+"),
            Err(ShortcutError::InvalidSyntax(_))
        ));
        assert!(matches!(
            ShortcutSpec::parse("Ctrl++Space"),
            Err(ShortcutError::InvalidSyntax(_))
        ));
    }

    #[test]
    fn rejects_missing_or_duplicate_modifiers_and_keys() {
        assert!(matches!(
            ShortcutSpec::parse("Space"),
            Err(ShortcutError::MissingModifier(_))
        ));
        assert!(matches!(
            ShortcutSpec::parse("Ctrl+Shift"),
            Err(ShortcutError::MissingKey(_))
        ));
        assert!(matches!(
            ShortcutSpec::parse("Ctrl+A+B"),
            Err(ShortcutError::MultipleKeys(_))
        ));
        assert!(matches!(
            ShortcutSpec::parse("Ctrl+Ctrl+A"),
            Err(ShortcutError::DuplicateModifier(_))
        ));
        assert!(matches!(
            ShortcutSpec::parse("Ctrl+Foo"),
            Err(ShortcutError::UnknownKey(_))
        ));
        assert!(matches!(
            ShortcutSpec::parse("Ctrl+F0"),
            Err(ShortcutError::UnknownKey(_))
        ));
        assert!(matches!(
            ShortcutSpec::parse("Ctrl+F25"),
            Err(ShortcutError::UnknownKey(_))
        ));
        assert!(matches!(
            ShortcutSpec::parse("Ctrl+AB"),
            Err(ShortcutError::UnknownKey(_))
        ));
    }

    #[test]
    fn every_documented_key_maps_to_a_virtual_key() {
        for (text, vk) in [
            ("Tab", 0x09u8),
            ("Enter", 0x0D),
            ("Escape", 0x1B),
            ("Backspace", 0x08),
            ("Space", 0x20),
            ("PageUp", 0x21),
            ("PageDown", 0x22),
            ("End", 0x23),
            ("Home", 0x24),
            ("Left", 0x25),
            ("Up", 0x26),
            ("Right", 0x27),
            ("Down", 0x28),
            ("Insert", 0x2D),
            ("Delete", 0x2E),
            ("F1", 0x70),
            ("F24", 0x87),
            ("A", 0x41),
            ("Z", 0x5A),
            ("0", 0x30),
            ("9", 0x39),
        ] {
            let spec = ShortcutSpec::parse(&format!("Ctrl+{text}")).expect("valid key");
            assert_eq!(spec.virtual_keys().last().copied(), Some(vk), "{text}");
        }
    }

    #[test]
    fn full_modifier_set_presses_five_keys() {
        let spec = ShortcutSpec::parse("Ctrl+Alt+Shift+Win+F24").expect("valid");
        assert_eq!(spec.canonical_string(), "Ctrl+Alt+Shift+Win+F24");
        assert_eq!(spec.virtual_keys(), vec![0x11, 0x12, 0x10, 0x5B, 0x87]);
    }

    #[test]
    fn error_messages_are_readable() {
        let error = ShortcutSpec::parse("Ctrl+Foo").unwrap_err();
        assert!(error.to_string().contains("unknown key"));
        let error = ShortcutSpec::parse("Space").unwrap_err();
        assert!(error.to_string().contains("modifier"));
        let error = ShortcutError::SendInputFailed {
            inserted: 1,
            expected: 4,
            detail: "mock".to_string(),
        };
        assert!(error.to_string().contains("1 of 4"));
    }
}
