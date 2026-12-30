//! PC-side application configuration persisted as JSON.
//!
//! Everything here is stored only on the PC. None of these settings is ever
//! written to a DJI device. The configuration holds:
//!
//! * the master switch (always on in the app; the stored default is off),
//! * per-transmitter profiles (display name and [`TxMode`], default Normal),
//! * the double-tap window in milliseconds (clamped to `150..=800`, default
//!   350),
//! * the user-configurable Skydive launch shortcut (default
//!   [`DEFAULT_SKYDIVE_LAUNCH_SHORTCUT`]; an explicit `null` means the user
//!   cleared it and nothing is sent),
//! * the auto-start flag (default `false`),
//! * whether the user has confirmed a real-device double press of the lower
//!   link button (default `false`: double press stays unverified and only the
//!   single press fires until the user explicitly confirms it),
//! * smart single press (default `true`: a single press while a Skydive task
//!   is running stops that task),
//! * suppression of the DJI-generated `VK_VOLUME_UP` while a Skydive-mode
//!   transmitter is active (default `true`: automatic, no user setting; an
//!   explicit legacy `false` still deserialises and the app forces `true`),
//! * per-receiver button-control switches (default empty: every receiver is
//!   on from the start, with no permission step; a record is written only
//!   when the user turns a receiver off or on),
//! * the PC-side listening time limit in minutes (default 10; `None`
//!   disables the limit).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::gesture::{clamp_double_press_window, DEFAULT_DOUBLE_PRESS_WINDOW_MS};
use crate::i18n::LanguageSetting;
use crate::identity::{receiver_consent_key, TxId};
use crate::mode::TxMode;

/// Default PC-side listening time limit in minutes.
pub const DEFAULT_MAX_LISTENING_MINUTES: u32 = 10;
/// Largest accepted listening time limit in minutes (24 hours).
pub const MAX_LISTENING_MINUTES_CEILING: u32 = 24 * 60;

/// Default for [`AppConfig::max_listening_minutes`], including when the field
/// is missing from an older JSON configuration.
pub const fn default_max_listening_minutes() -> Option<u32> {
    Some(DEFAULT_MAX_LISTENING_MINUTES)
}

/// Normalize a listening time limit: `Some(0)` means "no limit" and becomes
/// `None`; values above [`MAX_LISTENING_MINUTES_CEILING`] are clamped.
pub const fn normalize_max_listening_minutes(value: Option<u32>) -> Option<u32> {
    match value {
        None | Some(0) => None,
        Some(minutes) if minutes > MAX_LISTENING_MINUTES_CEILING => {
            Some(MAX_LISTENING_MINUTES_CEILING)
        }
        Some(minutes) => Some(minutes),
    }
}

/// What is stored for one receiver: its "下ボタンで操作する" switch and an
/// optional name.
///
/// The record is about the **receiver**, not about an individual
/// transmitter: a zero-driver HID press carries no transmitter identity, so
/// every transmitter linked to the receiver can trigger the action.
///
/// There is no permission step. The lower button of a connected receiver
/// works from the start, and a receiver without a record is on. A record is
/// written only when the user turns the switch off or on (or names the
/// receiver), and the switch survives an application restart, sleep/resume
/// and re-plugging the receiver.
///
/// The type and its keys keep the names of the file format (`receiver_consents`,
/// `consented_at_unix_ms`): earlier builds asked for a button press before a
/// receiver could be used and stored the result here. Their files load as
/// they are, with the switch they hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReceiverConsent {
    /// Whether the lower button currently operates Skydive and Dot (the
    /// user-facing "下ボタンで操作する" ON/OFF switch). On unless the user
    /// turned it off.
    pub button_control: bool,
    /// No longer used. Earlier builds stored the time of the permission
    /// press here; the value is kept as it is and written back, so a file
    /// shared with such a build stays readable for it. `0` for a record this
    /// build created.
    pub consented_at_unix_ms: u64,
    /// Optional user-facing name for the receiver. Never used as an identity.
    pub display_name: Option<String>,
}

impl Default for ReceiverConsent {
    fn default() -> Self {
        Self {
            button_control: true,
            consented_at_unix_ms: 0,
            display_name: None,
        }
    }
}

/// Per-transmitter profile, keyed by [`TxId::storage_key`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TxProfile {
    /// Optional user-facing display name. Never used as an identity.
    pub display_name: Option<String>,
    /// Button interpretation mode. [`TxMode::Skydive`] (on) unless the user
    /// switched this transmitter off: like a receiver, a verified
    /// transmitter works from the start, with no step before it. A mode that
    /// is stored is kept as it is.
    pub mode: TxMode,
}

impl Default for TxProfile {
    fn default() -> Self {
        Self {
            display_name: None,
            mode: TxMode::Skydive,
        }
    }
}

/// Application configuration stored on the PC as JSON.
///
/// Deserialization uses [`Default`] for missing fields and normalizes the
/// double-tap window into the supported range. Unknown fields are ignored for
/// forward compatibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Selector and Dot settings for this application.
    pub selector: SelectorSettings,
    /// Look and place of the on-screen prompt. Kept apart from `selector`,
    /// which the settings page saves as a whole: a position saved by dragging
    /// the prompt must not be overwritten by it.
    pub overlay: OverlaySettings,
    /// Master switch. Default `false`: no AI action is allowed until the user
    /// enables it.
    pub master_enabled: bool,
    /// Per-transmitter profiles. Keys are [`TxId::storage_key`] values such as
    /// `serial:TXA00000000001` or `manual:TX-A`, so a profile follows the
    /// hardware serial across receiver swaps and slot changes.
    pub tx_profiles: BTreeMap<String, TxProfile>,
    /// Double-tap window in milliseconds. Default 350; values outside
    /// `150..=800` are clamped when loaded or set.
    pub double_tap_window_ms: u16,
    /// Keyboard shortcut that brings Skydive up, such as `Ctrl+Shift+Space`.
    /// Default [`DEFAULT_SKYDIVE_LAUNCH_SHORTCUT`], also when the field is
    /// missing from the JSON. An explicit `null` (cleared by the user) stays
    /// `None`: no key is sent.
    #[serde(default = "default_skydive_launch_shortcut")]
    pub skydive_launch_shortcut: Option<String>,
    /// Whether the tray application should start automatically at login.
    /// Default `false`.
    pub auto_start: bool,
    /// Whether the user has confirmed (on real hardware) that the lower link
    /// button's double press is usable. Default `false`: the double press
    /// stays unverified and only the single press fires until this is set.
    pub double_press_verified: bool,
    /// Smart single press: when `true`, a lower-link single press while a
    /// Skydive task is running stops that task ("Stop Skydive") instead of
    /// being ignored. All other states keep the existing toggle behaviour and
    /// `Unknown` still performs no operation. Default `true`; older
    /// configuration files without the field also deserialize to `true`.
    #[serde(default = "default_smart_single_press")]
    pub smart_single_press: bool,
    /// Automatic (no longer a user setting): while this application is running
    /// and the lower button can operate Skydive, suppress the Windows
    /// `VK_VOLUME_UP` keystroke generated by the DJI receiver's HID COL01
    /// report for a Skydive-mode transmitter. Default `true`; older
    /// configuration files without the field also deserialize to `true`.
    /// Older files that still contain `false` deserialize without error and
    /// the app forces the value back to `true` when it loads the config.
    #[serde(default = "default_suppress_dji_volume_up")]
    pub suppress_dji_volume_up: bool,
    /// Per-receiver button-control switches, keyed by
    /// [`receiver_consent_key`]. Default empty, and a receiver without an
    /// entry is on: there is no permission step. Entries persist across
    /// restarts, sleep/resume and reconnects. The key keeps the name earlier
    /// builds wrote, so their files load unchanged.
    #[serde(default)]
    pub receiver_consents: BTreeMap<String, ReceiverConsent>,
    /// PC-side listening time limit in minutes for sessions started by this
    /// application. Default `Some(10)`; `None` disables the limit. Older
    /// configuration files without the field deserialize to `Some(10)`.
    #[serde(default = "default_max_listening_minutes")]
    pub max_listening_minutes: Option<u32>,
    /// Display language. Default [`LanguageSetting::Auto`] (follow Windows),
    /// also when the field is missing from an older JSON configuration.
    pub language: LanguageSetting,
}

/// Configurable order of the two selector beats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectorOrder {
    /// Skydive first, Dot second.
    #[default]
    SkydiveFirst,
    /// Dot first, Skydive second.
    DotsFirst,
}

/// Stored Dot end action. Both legacy key values select the UIA send action.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DotsSubmitKey {
    /// Finish and send (the legacy Enter setting).
    #[default]
    Enter,
    /// Finish and send (the legacy Ctrl+Enter setting).
    CtrlEnter,
    /// Finish without sending the message.
    None,
}

/// What the lower button controls.
///
/// Stored as `target`. A value this build does not know (written by a newer
/// one) is read as [`ButtonTarget::Both`], so the file as a whole stays valid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonTarget {
    /// The two-choice picker: the first press opens it, and the second press
    /// takes whichever of Skydive and Dot is highlighted.
    #[default]
    Both,
    /// Skydive only: a press starts or stops Skydive, with no picker.
    Skydive,
    /// Dot only: a press starts or ends Dot dictation, with no picker.
    Dots,
}

impl<'de> Deserialize<'de> for ButtonTarget {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("skydive") => Self::Skydive,
            Some("dots") => Self::Dots,
            _ => Self::Both,
        })
    }
}

/// How the on-screen prompt is drawn.
///
/// Stored as `style`. A value this build does not know is read as
/// [`OverlayStyle::Icons`], the default. A style that was stored is kept as
/// it is: the default only decides what a file without one gets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayStyle {
    /// A horizontal card with the names written out.
    Labels,
    /// A compact horizontal card with symbols instead of names.
    #[default]
    Icons,
    /// A slim vertical capsule with symbols, for the left or right edge.
    IconsVertical,
}

impl OverlayStyle {
    fn from_key(key: &str) -> Option<Self> {
        match key {
            "labels" => Some(Self::Labels),
            "icons" => Some(Self::Icons),
            "icons_vertical" => Some(Self::IconsVertical),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for OverlayStyle {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().and_then(Self::from_key).unwrap_or_default())
    }
}

/// A colour, stored as `#RRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// Read `#RRGGBB` (the form an HTML colour input gives). Anything else,
    /// including the short `#RGB` form, is not a colour.
    pub fn from_hex(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#')?;
        if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
        Some(Self(channel(0)?, channel(2)?, channel(4)?))
    }

    /// `#rrggbb`, lower case, as an HTML colour input expects it.
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

impl Serialize for Rgb {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::from_hex(&text).ok_or_else(|| serde::de::Error::custom("expected #RRGGBB"))
    }
}

/// Main colour of the Skydive side of the prompt, sky blue.
pub const DEFAULT_SKYDIVE_COLOR: Rgb = Rgb(0x40, 0x9c, 0xff);
/// Main colour of the Dot side of the prompt, emerald.
pub const DEFAULT_DOTS_COLOR: Rgb = Rgb(0x3e, 0xe0, 0xa0);
/// Where a position is the centre of the screen along one axis.
pub const OVERLAY_CENTER: u16 = 5_000;
/// Where a position is the right or bottom safe margin.
pub const OVERLAY_FAR: u16 = 10_000;
/// The size the prompt has unless the user changes it, in percent.
pub const OVERLAY_SCALE_NORMAL: u16 = 100;
/// Smallest size of the prompt, in percent.
pub const OVERLAY_SCALE_MIN: u16 = 70;
/// Largest size of the prompt, in percent.
pub const OVERLAY_SCALE_MAX: u16 = 200;

/// Look and place of the on-screen prompt.
///
/// The place is stored per axis in ten-thousandths of the way the prompt can
/// travel between the safe margins of the work area: 0 is the left or top
/// margin, 5,000 the centre, 10,000 the right or bottom margin. It therefore
/// stays on screen whatever the resolution, and whatever size the prompt has.
///
/// Reading is lenient throughout: a value that is missing or cannot be
/// understood falls back to its default, and never makes the rest of the
/// settings file unreadable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OverlaySettings {
    /// How the prompt is drawn.
    pub style: OverlayStyle,
    /// Horizontal place, 0–10,000. Default 5,000 (centred).
    pub x: u16,
    /// Vertical place, 0–10,000. Default 10,000 (at the bottom margin).
    pub y: u16,
    /// Main colour of the Skydive side. Every other colour of that side is
    /// derived from it.
    pub skydive_color: Rgb,
    /// Main colour of the Dot side.
    pub dots_color: Rgb,
    /// Size of the whole prompt in percent of its normal size, 70–200.
    pub scale_pct: u16,
}

impl Default for OverlaySettings {
    fn default() -> Self {
        Self {
            style: OverlayStyle::default(),
            x: OVERLAY_CENTER,
            y: OVERLAY_FAR,
            skydive_color: DEFAULT_SKYDIVE_COLOR,
            dots_color: DEFAULT_DOTS_COLOR,
            scale_pct: OVERLAY_SCALE_NORMAL,
        }
    }
}

impl OverlaySettings {
    /// Keep the place and the size within their ranges.
    pub fn normalize(&mut self) {
        self.x = self.x.min(OVERLAY_FAR);
        self.y = self.y.min(OVERLAY_FAR);
        self.scale_pct = self.scale_pct.clamp(OVERLAY_SCALE_MIN, OVERLAY_SCALE_MAX);
    }
}

impl<'de> Deserialize<'de> for OverlaySettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let default = Self::default();
        let place = |key: &str, default: u16| {
            value
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .map_or(default, |v| v.min(u64::from(OVERLAY_FAR)) as u16)
        };
        let color = |key: &str, default: Rgb| {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .and_then(Rgb::from_hex)
                .unwrap_or(default)
        };
        Ok(Self {
            style: value
                .get("style")
                .and_then(serde_json::Value::as_str)
                .and_then(OverlayStyle::from_key)
                .unwrap_or_default(),
            x: place("x", default.x),
            y: place("y", default.y),
            skydive_color: color("skydive_color", default.skydive_color),
            dots_color: color("dots_color", default.dots_color),
            // A size out of range is brought to the nearest one that is
            // allowed; anything that is not a whole number is the normal size.
            scale_pct: value
                .get("scale_pct")
                .and_then(serde_json::Value::as_u64)
                .map_or(default.scale_pct, |v| {
                    v.clamp(u64::from(OVERLAY_SCALE_MIN), u64::from(OVERLAY_SCALE_MAX)) as u16
                }),
        })
    }
}

/// The `mode` key of the v5 "one tap" build, kept only so that build can
/// still read this file.
///
/// That build knows exactly two values, `one_tap` and `beat`, and treats the
/// whole file as damaged when it meets any other. This build has no one-tap
/// mode: whatever the key holds is accepted on load, and `beat` is always
/// written back. The choice that replaced it is [`ButtonTarget`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LegacyBeatMode;

impl Serialize for LegacyBeatMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("beat")
    }
}

impl<'de> Deserialize<'de> for LegacyBeatMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer).map(|_| Self)
    }
}

/// Local UI and Dot preferences, normalized on load.
///
/// Fields added after the first release have defaults, so an older
/// `config.json` loads unchanged and an older build ignores the new fields.
/// The one-tap settings of the v5 build (`default_rule`, `grace_ms`,
/// `last_used`) are no longer part of this structure: they are ignored on
/// load and not written back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectorSettings {
    /// What the lower button controls: the two-choice picker (default),
    /// Skydive only, or Dot only.
    pub target: ButtonTarget,
    /// Always written as `beat`; see [`LegacyBeatMode`].
    pub mode: LegacyBeatMode,
    /// How long after Dot dictation starts a press discards it instead of
    /// sending it, in milliseconds (0–5,000; 0 turns this off).
    pub undo_ms: u16,
    /// First candidate in the overlay.
    pub order: SelectorOrder,
    /// Duration of one candidate in milliseconds (500–2,000).
    pub beat_ms: u16,
    /// End and send, or end only.
    pub dots_submit_key: DotsSubmitKey,
    /// Wait when stop and send are separate actions (0–1,500 ms).
    pub dots_submit_delay_ms: u16,
    /// Maximum elapsed time for an app-owned Dot session (1–60 minutes).
    pub dots_max_minutes: u16,
}

impl Default for SelectorSettings {
    fn default() -> Self {
        Self {
            target: ButtonTarget::Both,
            mode: LegacyBeatMode,
            undo_ms: DEFAULT_UNDO_MS,
            order: SelectorOrder::SkydiveFirst,
            beat_ms: 900,
            dots_submit_key: DotsSubmitKey::Enter,
            dots_submit_delay_ms: 400,
            dots_max_minutes: 5,
        }
    }
}

/// Default Dot undo window in milliseconds.
pub const DEFAULT_UNDO_MS: u16 = 1_500;
/// Longest Dot undo window in milliseconds.
pub const MAX_UNDO_MS: u16 = 5_000;

impl SelectorSettings {
    /// Clamp elapsed-time settings into the supported ranges.
    pub fn normalize(&mut self) {
        self.undo_ms = self.undo_ms.min(MAX_UNDO_MS);
        self.beat_ms = self.beat_ms.clamp(500, 2_000);
        self.dots_submit_delay_ms = self.dots_submit_delay_ms.min(1_500);
        self.dots_max_minutes = self.dots_max_minutes.clamp(1, 60);
    }
}

/// The launch shortcut Skydive for Windows shows in its own tooltip
/// ("open Skydive: Ctrl + Shift + Space").
pub const DEFAULT_SKYDIVE_LAUNCH_SHORTCUT: &str = "Ctrl+Shift+Space";

/// Default for [`AppConfig::skydive_launch_shortcut`].
pub fn default_skydive_launch_shortcut() -> Option<String> {
    Some(DEFAULT_SKYDIVE_LAUNCH_SHORTCUT.to_string())
}

/// Default for [`AppConfig::smart_single_press`]: enabled, including when the
/// field is missing from an older JSON configuration.
pub const fn default_smart_single_press() -> bool {
    true
}

/// Default for [`AppConfig::suppress_dji_volume_up`]: enabled automatically,
/// including when the field is missing from an older JSON configuration.
pub const fn default_suppress_dji_volume_up() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            selector: SelectorSettings::default(),
            overlay: OverlaySettings::default(),
            master_enabled: false,
            tx_profiles: BTreeMap::new(),
            double_tap_window_ms: DEFAULT_DOUBLE_PRESS_WINDOW_MS,
            skydive_launch_shortcut: default_skydive_launch_shortcut(),
            auto_start: false,
            double_press_verified: false,
            smart_single_press: default_smart_single_press(),
            suppress_dji_volume_up: default_suppress_dji_volume_up(),
            receiver_consents: BTreeMap::new(),
            max_listening_minutes: default_max_listening_minutes(),
            language: LanguageSetting::Auto,
        }
    }
}

/// Error returned while loading, saving or parsing configuration.
#[derive(Debug)]
pub enum ConfigError {
    /// JSON (de)serialization failed.
    Json(serde_json::Error),
    /// File access failed.
    Io(std::io::Error),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(f, "configuration JSON error: {error}"),
            Self::Io(error) => write!(f, "configuration file error: {error}"),
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::Io(error) => Some(error),
        }
    }
}

impl From<serde_json::Error> for ConfigError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<std::io::Error> for ConfigError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl AppConfig {
    /// The double-tap window clamped into `150..=800` ms.
    pub fn effective_double_tap_window_ms(&self) -> u16 {
        clamp_double_press_window(self.double_tap_window_ms)
    }

    /// Set the double-tap window, clamped into `150..=800` ms.
    pub fn set_double_tap_window_ms(&mut self, window_ms: u16) {
        self.double_tap_window_ms = clamp_double_press_window(window_ms);
    }

    /// Clamp the stored window into the supported range and normalize the
    /// listening time limit (`Some(0)` becomes `None`).
    pub fn normalize(&mut self) {
        self.selector.normalize();
        self.overlay.normalize();
        self.double_tap_window_ms = self.effective_double_tap_window_ms();
        self.max_listening_minutes = normalize_max_listening_minutes(self.max_listening_minutes);
    }

    /// The listening time limit in milliseconds, or `None` when disabled.
    pub fn max_listening_ms(&self) -> Option<u64> {
        normalize_max_listening_minutes(self.max_listening_minutes)
            .map(|minutes| u64::from(minutes) * 60_000)
    }

    /// Set the listening time limit (normalized, see
    /// [`normalize_max_listening_minutes`]).
    pub fn set_max_listening_minutes(&mut self, minutes: Option<u32>) {
        self.max_listening_minutes = normalize_max_listening_minutes(minutes);
    }

    /// What is stored for a receiver instance, if anything (its switch and
    /// name). A receiver without a record is on.
    pub fn receiver_consent(&self, rx_instance_id: &str) -> Option<&ReceiverConsent> {
        let key = receiver_consent_key(rx_instance_id)?;
        self.receiver_consents.get(&key)
    }

    /// Whether the receiver's "下ボタンで操作する" switch is on. A receiver
    /// without a record is on: only the user turning the switch off makes
    /// this `false`.
    pub fn receiver_button_control(&self, rx_instance_id: &str) -> bool {
        self.receiver_consent(rx_instance_id)
            .is_none_or(|record| record.button_control)
    }

    /// Switch a receiver's button control on or off, creating its record
    /// when there is none yet. Returns `false` (and stores nothing) when the
    /// instance id is empty.
    pub fn set_receiver_button_control(&mut self, rx_instance_id: &str, enabled: bool) -> bool {
        let Some(key) = receiver_consent_key(rx_instance_id) else {
            return false;
        };
        self.receiver_consents
            .entry(key)
            .or_default()
            .button_control = enabled;
        true
    }

    /// Get the profile for a transmitter, if one exists.
    pub fn tx_profile(&self, tx_id: &TxId) -> Option<&TxProfile> {
        self.tx_profiles.get(&tx_id.storage_key())
    }

    /// Get a mutable profile for a transmitter, creating a default profile
    /// (switched on) when none exists.
    pub fn tx_profile_mut(&mut self, tx_id: &TxId) -> &mut TxProfile {
        self.tx_profiles.entry(tx_id.storage_key()).or_default()
    }

    /// Remove the profile for a transmitter. Returns whether one existed.
    pub fn remove_tx_profile(&mut self, tx_id: &TxId) -> bool {
        self.tx_profiles.remove(&tx_id.storage_key()).is_some()
    }

    /// Mode configured for a transmitter. A transmitter nothing is stored
    /// for is [`TxMode::Skydive`] (on): only the user switching it off makes
    /// it [`TxMode::Normal`]. Whether a press is attributed to a transmitter
    /// at all is decided elsewhere and stays fail-closed.
    pub fn tx_mode(&self, tx_id: &TxId) -> TxMode {
        self.tx_profile(tx_id)
            .map_or(TxMode::Skydive, |profile| profile.mode)
    }

    /// Set the mode for a transmitter, creating its profile when necessary.
    pub fn set_tx_mode(&mut self, tx_id: &TxId, mode: TxMode) {
        self.tx_profile_mut(tx_id).mode = mode;
    }

    /// The mode that actually applies to an identity.
    ///
    /// For [`TxId::ReceiverScope`] the receiver's switch is the only truth:
    /// [`TxMode::Skydive`] while it is on (and it is on when the receiver
    /// has no record), otherwise [`TxMode::Normal`]. Per-TX profiles are
    /// never consulted for it, so there is no second place that could
    /// disagree. Every other identity uses its per-TX profile
    /// ([`AppConfig::tx_mode`]).
    pub fn effective_mode(&self, tx_id: &TxId) -> TxMode {
        match tx_id {
            TxId::ReceiverScope(key) => {
                if self
                    .receiver_consents
                    .get(key)
                    .is_none_or(|record| record.button_control)
                {
                    TxMode::Skydive
                } else {
                    TxMode::Normal
                }
            }
            other => self.tx_mode(other),
        }
    }

    /// The user-facing display name stored for an identity, if any (the
    /// receiver consent's name for [`TxId::ReceiverScope`], otherwise the
    /// per-TX profile's name). Blank names count as unset.
    pub fn display_name_for(&self, tx_id: &TxId) -> Option<&str> {
        let name = match tx_id {
            TxId::ReceiverScope(key) => self
                .receiver_consents
                .get(key)
                .and_then(|consent| consent.display_name.as_deref()),
            other => self
                .tx_profile(other)
                .and_then(|profile| profile.display_name.as_deref()),
        };
        name.map(str::trim).filter(|name| !name.is_empty())
    }

    /// Parse configuration from JSON text. Missing fields take their defaults
    /// and the double-tap window is clamped.
    pub fn from_json_str(json: &str) -> Result<Self, ConfigError> {
        let mut config: Self = serde_json::from_str(json)?;
        config.normalize();
        Ok(config)
    }

    /// Serialize configuration as pretty-printed JSON with the double-tap
    /// window normalized.
    pub fn to_json_string(&self) -> Result<String, ConfigError> {
        let mut normalized = self.clone();
        normalized.normalize();
        Ok(serde_json::to_string_pretty(&normalized)?)
    }

    /// Load configuration from a JSON file.
    pub fn load_from_path(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)?;
        Self::from_json_str(&text)
    }

    /// Save configuration to a JSON file.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ConfigError> {
        let json = self.to_json_string()?;
        std::fs::write(path, json)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dots_accepts_old_settings_and_preserves_the_send_preference() {
        let saved = AppConfig::from_json_str(
            r#"{"selector": {"dots_activate_window": false, "dots_window_title": "Codex", "dots_shortcut": "Win+H", "dots_submit_key": "ctrl_enter", "beat_ms": 700}}"#,
        )
        .unwrap();
        assert_eq!(saved.selector.beat_ms, 700);
        assert_eq!(saved.selector.dots_submit_key, DotsSubmitKey::CtrlEnter);
        let json = saved.to_json_string().unwrap();
        assert!(
            !json.contains("dots_activate_window")
                && !json.contains("dots_window_title")
                && !json.contains("dots_shortcut")
        );
    }

    fn serial_a() -> TxId {
        TxId::HardwareSerial("TXA00000000001".to_string())
    }

    fn serial_b() -> TxId {
        TxId::HardwareSerial("TXB00000000002".to_string())
    }

    #[test]
    fn defaults_are_safe() {
        let config = AppConfig::default();
        assert!(!config.master_enabled);
        assert!(!config.auto_start);
        assert_eq!(config.double_tap_window_ms, 350);
        assert_eq!(
            config.skydive_launch_shortcut.as_deref(),
            Some("Ctrl+Shift+Space")
        );
        assert!(config.tx_profiles.is_empty());
        // A transmitter is on from the start; what stays off by default is
        // the master switch above, and attribution decides the rest.
        assert_eq!(config.tx_mode(&serial_a()), TxMode::Skydive);
        assert_eq!(TxProfile::default().mode, TxMode::Skydive);
        assert_eq!(config.effective_double_tap_window_ms(), 350);
        assert!(!config.double_press_verified);
        assert!(config.smart_single_press);
        assert!(
            config.suppress_dji_volume_up,
            "volume-up suppression is automatic and on by default"
        );
    }

    #[test]
    fn older_config_without_new_fields_uses_safe_defaults() {
        // Phase C-3 までの設定 JSON（smart_single_press / suppress_dji_volume_up なし）。
        let legacy = r#"{
            "master_enabled": true,
            "tx_profiles": {},
            "double_tap_window_ms": 350,
            "skydive_launch_shortcut": null,
            "auto_start": false,
            "double_press_verified": false
        }"#;
        let config = AppConfig::from_json_str(legacy).expect("legacy JSON is valid");
        assert!(
            config.smart_single_press,
            "missing smart_single_press defaults to true"
        );
        assert!(
            config.suppress_dji_volume_up,
            "missing suppress_dji_volume_up defaults to true (automatic suppression)"
        );

        // 明示的な値は後方互換のためそのまま読み込む（false でもエラーにしない）。
        // アプリ側は読み込み後に true へ強制する。
        let explicit = AppConfig::from_json_str(
            r#"{"smart_single_press": false, "suppress_dji_volume_up": false}"#,
        )
        .unwrap();
        assert!(!explicit.smart_single_press);
        assert!(
            !explicit.suppress_dji_volume_up,
            "an old config.json with false still deserializes"
        );
        let enabled = AppConfig::from_json_str(
            r#"{"smart_single_press": false, "suppress_dji_volume_up": true}"#,
        )
        .unwrap();
        assert!(enabled.suppress_dji_volume_up);

        // 保存しても両フィールドが JSON に残り、往復で失われない。
        let json = enabled.to_json_string().unwrap();
        assert!(json.contains("\"smart_single_press\": false"));
        assert!(json.contains("\"suppress_dji_volume_up\": true"));
        assert_eq!(AppConfig::from_json_str(&json).unwrap(), enabled);
    }

    #[test]
    fn version_1_0_config_loads_with_picker_defaults_and_stays_readable_by_it() {
        // The shape written by v1.0.0 (before the button target and the language setting).
        let v1 = r#"{
            "selector": {
                "order": "dots_first",
                "beat_ms": 1200,
                "dots_submit_key": "none",
                "dots_submit_delay_ms": 250,
                "dots_max_minutes": 7
            },
            "master_enabled": true,
            "tx_profiles": {},
            "double_tap_window_ms": 350,
            "skydive_launch_shortcut": "Ctrl+Shift+Space",
            "auto_start": false,
            "double_press_verified": false,
            "smart_single_press": true,
            "suppress_dji_volume_up": true,
            "receiver_consents": {
                "rx-1": {
                    "button_control": true,
                    "consented_at_unix_ms": 1,
                    "display_name": null
                }
            },
            "max_listening_minutes": 10
        }"#;
        let config = AppConfig::from_json_str(v1).expect("a v1.0.0 config is valid");
        // What the user had chosen is kept.
        assert_eq!(config.selector.order, SelectorOrder::DotsFirst);
        assert_eq!(config.selector.beat_ms, 1200);
        assert_eq!(config.selector.dots_submit_key, DotsSubmitKey::None);
        assert_eq!(config.selector.dots_submit_delay_ms, 250);
        assert_eq!(config.selector.dots_max_minutes, 7);
        assert!(config.receiver_consent("rx-1").is_some());
        // Everything new takes its default: the two-choice picker, automatic language.
        assert_eq!(config.selector.target, ButtonTarget::Both);
        assert_eq!(config.selector.undo_ms, DEFAULT_UNDO_MS);
        assert_eq!(config.language, LanguageSetting::Auto);

        // v1.0.0 may still read the file this version writes: the keys it
        // knows keep their names and their set of values, and it ignores the
        // rest (its structs do not reject unknown fields).
        let mut saved = config.clone();
        saved.selector.target = ButtonTarget::Dots;
        saved.language = LanguageSetting::En;
        let json = saved.to_json_string().unwrap();
        for known in [
            "\"order\": \"dots_first\"",
            "\"beat_ms\": 1200",
            "\"dots_submit_key\": \"none\"",
            "\"dots_submit_delay_ms\": 250",
            "\"dots_max_minutes\": 7",
        ] {
            assert!(json.contains(known), "{known} missing in {json}");
        }
        for added in ["\"target\": \"dots\"", "\"language\": \"en\""] {
            assert!(json.contains(added), "{added} missing in {json}");
        }
        assert_eq!(AppConfig::from_json_str(&json).unwrap(), saved);
    }

    #[test]
    fn a_one_tap_config_falls_back_to_the_picker_and_keeps_everything_else() {
        // What the v5 "one tap" build wrote.
        let v5 = r#"{
            "selector": {
                "mode": "one_tap",
                "default_rule": "auto",
                "grace_ms": 1400,
                "undo_ms": 2500,
                "last_used": "dots",
                "order": "dots_first",
                "beat_ms": 1100,
                "dots_submit_key": "none",
                "dots_submit_delay_ms": 300,
                "dots_max_minutes": 9
            },
            "language": "en",
            "smart_single_press": false,
            "receiver_consents": {
                "rx-1": {
                    "button_control": true,
                    "consented_at_unix_ms": 1,
                    "display_name": null
                }
            }
        }"#;
        let config = AppConfig::from_json_str(v5).expect("a one-tap config is valid");
        assert_eq!(config.selector.target, ButtonTarget::Both);
        assert_eq!(config.selector.undo_ms, 2500);
        assert_eq!(config.selector.order, SelectorOrder::DotsFirst);
        assert_eq!(config.selector.beat_ms, 1100);
        assert_eq!(config.selector.dots_submit_key, DotsSubmitKey::None);
        assert_eq!(config.selector.dots_submit_delay_ms, 300);
        assert_eq!(config.selector.dots_max_minutes, 9);
        assert_eq!(config.language, LanguageSetting::En);
        assert!(!config.smart_single_press);
        assert!(config.receiver_consent("rx-1").is_some());

        // Any other value of the old key, or of the new one, is not an error
        // either (a later build may add more).
        for selector in [
            r#"{"mode": "beat"}"#,
            r#"{"mode": "something_else", "target": "something_new"}"#,
            r#"{"mode": 3, "target": null}"#,
        ] {
            let json = format!(r#"{{"selector": {selector}}}"#);
            let config = AppConfig::from_json_str(&json).expect(&json);
            assert_eq!(config.selector.target, ButtonTarget::Both, "{json}");
        }
        for (text, target) in [
            ("both", ButtonTarget::Both),
            ("skydive", ButtonTarget::Skydive),
            ("dots", ButtonTarget::Dots),
        ] {
            let json = format!(r#"{{"selector": {{"mode": "one_tap", "target": "{text}"}}}}"#);
            assert_eq!(
                AppConfig::from_json_str(&json).unwrap().selector.target,
                target
            );
        }
    }

    /// Reads an existing settings file (`SMB_REAL_CONFIG=<path>`) strictly
    /// and in memory only: nothing is written and no identifier is printed.
    #[test]
    #[ignore = "reads the file named by SMB_REAL_CONFIG"]
    fn an_existing_settings_file_loads_strictly_and_keeps_its_consents() {
        let Ok(path) = std::env::var("SMB_REAL_CONFIG") else {
            return;
        };
        let text = std::fs::read_to_string(path).expect("readable");
        let raw: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        let config: AppConfig = serde_json::from_str(&text).expect("loads without a fallback");
        let consents = raw["receiver_consents"]
            .as_object()
            .map_or(0, |map| map.len());
        assert_eq!(config.receiver_consents.len(), consents);
        let saved: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(saved["receiver_consents"], raw["receiver_consents"]);
        assert_eq!(saved["tx_profiles"], raw["tx_profiles"]);
        assert_eq!(saved["selector"]["mode"], "beat");
        println!(
            "loaded: consents={consents} target={:?} old mode key present={} old one-tap keys={}",
            config.selector.target,
            raw["selector"].get("mode").is_some(),
            ["default_rule", "grace_ms", "last_used"]
                .iter()
                .filter(|key| raw["selector"].get(**key).is_some())
                .count(),
        );
    }

    #[test]
    fn a_file_without_the_prompt_settings_gets_the_default_look_and_place() {
        // What the v6 build wrote: no `overlay` section.
        let v6 = r#"{
            "selector": {"target": "dots", "mode": "beat", "undo_ms": 1500},
            "receiver_consents": {
                "rx-1": {"button_control": true, "consented_at_unix_ms": 1, "display_name": null}
            }
        }"#;
        let config = AppConfig::from_json_str(v6).expect("a v6 file is valid");
        assert_eq!(config.overlay, OverlaySettings::default());
        assert_eq!(
            config.overlay,
            OverlaySettings {
                style: OverlayStyle::Icons,
                x: 5_000,
                y: 10_000,
                skydive_color: Rgb(0x40, 0x9c, 0xff),
                dots_color: Rgb(0x3e, 0xe0, 0xa0),
                scale_pct: 100,
            }
        );
        assert_eq!(config.selector.target, ButtonTarget::Dots);
        assert!(config.receiver_consent("rx-1").is_some());
        assert_eq!(OverlayStyle::default(), OverlayStyle::Icons);
        // The default only fills in what is missing: a style that was
        // stored is kept, whichever it is, and written back unchanged.
        for (key, style) in [
            ("labels", OverlayStyle::Labels),
            ("icons", OverlayStyle::Icons),
            ("icons_vertical", OverlayStyle::IconsVertical),
        ] {
            let json = format!(r#"{{"overlay": {{"style": "{key}"}}}}"#);
            let config = AppConfig::from_json_str(&json).unwrap();
            assert_eq!(config.overlay.style, style, "{key}");
            let written: serde_json::Value =
                serde_json::from_str(&config.to_json_string().unwrap()).unwrap();
            assert_eq!(written["overlay"]["style"], key);
        }
    }

    #[test]
    fn prompt_settings_that_cannot_be_understood_never_cost_the_rest_of_the_file() {
        for overlay in [
            r#"5"#,
            r#"null"#,
            r#""bottom""#,
            r#"[1, 2]"#,
            r#"{}"#,
            r#"{"style": 7, "x": -3, "y": "low", "skydive_color": "blue", "dots_color": "\#12", "scale_pct": "big"}"#,
            r#"{"style": "hologram", "x": 1.5, "y": null, "skydive_color": 255, "dots_color": "\#gggggg", "scale_pct": 1.5}"#,
            r#"{"style": ["icons"], "x": {}, "y": [], "skydive_color": "409cff", "dots_color": "\#409cff00", "scale_pct": -150}"#,
        ] {
            let overlay = overlay.replace("\\#", "#");
            let json = format!(
                r#"{{"overlay": {overlay}, "selector": {{"target": "skydive"}}, "language": "en",
                    "receiver_consents": {{"rx-1": {{"button_control": true,
                    "consented_at_unix_ms": 1, "display_name": null}}}}}}"#
            );
            let config =
                AppConfig::from_json_str(&json).unwrap_or_else(|e| panic!("{overlay}: {e}"));
            assert_eq!(config.overlay, OverlaySettings::default(), "{overlay}");
            assert_eq!(config.selector.target, ButtonTarget::Skydive, "{overlay}");
            assert_eq!(config.language, LanguageSetting::En, "{overlay}");
            assert!(config.receiver_consent("rx-1").is_some(), "{overlay}");
        }
        // What can be understood is kept, field by field.
        let config = AppConfig::from_json_str(
            r##"{"overlay": {"style": "icons", "x": 50000, "y": 0, "skydive_color": "#FF8800",
                "dots_color": "nope", "later_addition": true}}"##,
        )
        .unwrap();
        assert_eq!(
            config.overlay,
            OverlaySettings {
                style: OverlayStyle::Icons,
                x: 10_000,
                y: 0,
                skydive_color: Rgb(0xff, 0x88, 0x00),
                dots_color: DEFAULT_DOTS_COLOR,
                scale_pct: 100,
            }
        );
        // The size: what the wheel can reach is kept, anything else is
        // brought into the range, and a file from before it has the normal size.
        for (stored, expected) in [
            ("70", 70),
            ("135", 135),
            ("200", 200),
            ("5", 70),
            ("0", 70),
            ("999", 200),
            ("70000", 200),
            ("\"150\"", 100),
            ("null", 100),
            ("true", 100),
        ] {
            let json = format!(r#"{{"overlay": {{"style": "icons", "scale_pct": {stored}}}}}"#);
            let config =
                AppConfig::from_json_str(&json).unwrap_or_else(|e| panic!("{stored}: {e}"));
            assert_eq!(config.overlay.scale_pct, expected, "{stored}");
            assert_eq!(config.overlay.style, OverlayStyle::Icons, "{stored}");
        }
        let mut wild = OverlaySettings {
            scale_pct: 5_000,
            ..OverlaySettings::default()
        };
        wild.normalize();
        assert_eq!(wild.scale_pct, OVERLAY_SCALE_MAX);
        wild.scale_pct = 1;
        wild.normalize();
        assert_eq!(wild.scale_pct, OVERLAY_SCALE_MIN);
    }

    #[test]
    fn prompt_settings_survive_a_roundtrip_in_a_plain_shape() {
        let config = AppConfig {
            overlay: OverlaySettings {
                style: OverlayStyle::IconsVertical,
                x: 0,
                y: 5_000,
                skydive_color: Rgb(0xff, 0x88, 0x00),
                dots_color: Rgb(0x12, 0x34, 0x56),
                scale_pct: 145,
            },
            ..AppConfig::default()
        };
        let json = config.to_json_string().unwrap();
        let raw: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            raw["overlay"],
            serde_json::json!({
                "style": "icons_vertical",
                "x": 0,
                "y": 5000,
                "skydive_color": "#ff8800",
                "dots_color": "#123456",
                "scale_pct": 145
            })
        );
        assert_eq!(AppConfig::from_json_str(&json).unwrap(), config);
        for (style, key) in [
            (OverlayStyle::Labels, "labels"),
            (OverlayStyle::Icons, "icons"),
            (OverlayStyle::IconsVertical, "icons_vertical"),
        ] {
            assert_eq!(serde_json::to_value(style).unwrap(), key);
            assert_eq!(
                serde_json::from_value::<OverlayStyle>(serde_json::json!(key)).unwrap(),
                style
            );
        }
        // Colours: only the full form an HTML colour input produces.
        assert_eq!(Rgb::from_hex("#409CFF"), Some(DEFAULT_SKYDIVE_COLOR));
        assert_eq!(DEFAULT_SKYDIVE_COLOR.to_hex(), "#409cff");
        for text in [
            "",
            "#",
            "#fff",
            "409cff",
            "#409cfg",
            "#409cff0",
            " #409cff",
            "#＃09cff",
        ] {
            assert_eq!(Rgb::from_hex(text), None, "{text}");
        }
        assert!(serde_json::from_value::<Rgb>(serde_json::json!("red")).is_err());
    }

    #[test]
    fn the_saved_file_stays_readable_by_the_one_tap_build() {
        // That build accepts only `one_tap` and `beat` under `mode` and
        // rejects the whole file otherwise, so `beat` is what is written
        // whatever the lower button is set to control. In that build `beat`
        // is the two-choice picker, the closest thing it has.
        for target in [
            ButtonTarget::Both,
            ButtonTarget::Skydive,
            ButtonTarget::Dots,
        ] {
            let mut config = AppConfig::default();
            config.selector.target = target;
            let json = config.to_json_string().unwrap();
            assert!(json.contains("\"mode\": \"beat\""), "{json}");
            assert_eq!(json.matches("\"mode\"").count(), 1, "{json}");
            // The one-tap settings are not written any more; that build
            // fills in its own defaults for them.
            for gone in ["default_rule", "grace_ms", "last_used", "one_tap"] {
                assert!(!json.contains(gone), "{gone} in {json}");
            }
            assert_eq!(AppConfig::from_json_str(&json).unwrap(), config);
        }
    }

    #[test]
    fn the_cancel_time_is_kept_within_its_range() {
        let mut settings = SelectorSettings {
            undo_ms: 60_000,
            ..SelectorSettings::default()
        };
        settings.normalize();
        assert_eq!(settings.undo_ms, MAX_UNDO_MS);
        settings.undo_ms = 0;
        settings.normalize();
        assert_eq!(settings.undo_ms, 0, "0 turns the cancel window off");
    }

    #[test]
    fn missing_fields_use_defaults_on_deserialize() {
        let config = AppConfig::from_json_str("{}").expect("empty object is valid");
        assert_eq!(config, AppConfig::default());
        let config = AppConfig::from_json_str(r#"{"master_enabled": true}"#).unwrap();
        assert!(config.master_enabled);
        assert!(!config.auto_start);
        assert_eq!(config.double_tap_window_ms, 350);
        assert_eq!(
            config.skydive_launch_shortcut.as_deref(),
            Some(DEFAULT_SKYDIVE_LAUNCH_SHORTCUT)
        );
    }

    #[test]
    fn a_cleared_launch_shortcut_stays_cleared() {
        let cleared = AppConfig::from_json_str(r#"{"skydive_launch_shortcut": null}"#).unwrap();
        assert_eq!(cleared.skydive_launch_shortcut, None);
        let json = cleared.to_json_string().unwrap();
        assert!(json.contains("\"skydive_launch_shortcut\": null"));
        assert_eq!(AppConfig::from_json_str(&json).unwrap(), cleared);
    }

    #[test]
    fn json_roundtrip_preserves_all_fields() {
        let mut config = AppConfig {
            master_enabled: true,
            auto_start: true,
            smart_single_press: false,
            suppress_dji_volume_up: true,
            ..AppConfig::default()
        };
        config.set_double_tap_window_ms(500);
        config.skydive_launch_shortcut = Some("C:\\Users\\me\\Desktop\\Skydive.lnk".to_string());
        config.tx_profile_mut(&serial_a()).display_name = Some("Left mic".to_string());
        config.set_tx_mode(&serial_a(), TxMode::Skydive);
        let manual = TxId::ManualBinding("TX-B".to_string());
        config.set_tx_mode(&manual, TxMode::Normal);

        let json = config.to_json_string().expect("serialize");
        assert!(json.contains("\"mode\": \"Skydive\""));
        assert!(json.contains("\"mode\": \"Normal\""));
        let parsed = AppConfig::from_json_str(&json).expect("deserialize");
        assert_eq!(parsed, config);
        assert_eq!(parsed.tx_mode(&serial_a()), TxMode::Skydive);
        assert_eq!(parsed.tx_mode(&manual), TxMode::Normal);
        assert_eq!(parsed.tx_mode(&serial_b()), TxMode::Skydive);
        assert_eq!(
            parsed
                .tx_profile(&serial_a())
                .unwrap()
                .display_name
                .as_deref(),
            Some("Left mic")
        );
    }

    #[test]
    fn double_tap_window_is_clamped_on_load_and_set() {
        let mut config = AppConfig::default();
        config.set_double_tap_window_ms(10);
        assert_eq!(config.double_tap_window_ms, 150);
        config.set_double_tap_window_ms(5000);
        assert_eq!(config.double_tap_window_ms, 800);
        config.set_double_tap_window_ms(600);
        assert_eq!(config.double_tap_window_ms, 600);

        let low = AppConfig::from_json_str(r#"{"double_tap_window_ms": 20}"#).unwrap();
        assert_eq!(low.double_tap_window_ms, 150);
        let high = AppConfig::from_json_str(r#"{"double_tap_window_ms": 2000}"#).unwrap();
        assert_eq!(high.double_tap_window_ms, 800);

        // Manually constructed out-of-range value is clamped on serialize.
        let raw = AppConfig {
            double_tap_window_ms: 50,
            ..AppConfig::default()
        };
        let json = raw.to_json_string().unwrap();
        assert!(json.contains("\"double_tap_window_ms\": 150"));
        assert_eq!(raw.effective_double_tap_window_ms(), 150);
    }

    #[test]
    fn tx_profiles_are_keyed_by_stable_tx_id_not_by_slot_or_rx() {
        let mut config = AppConfig::default();
        config.set_tx_mode(&serial_a(), TxMode::Normal);
        // The same hardware serial keeps its profile regardless of which
        // receiver or slot currently reports it: lookup only uses the TxId.
        assert_eq!(config.tx_mode(&serial_a()), TxMode::Normal);
        assert_eq!(config.tx_mode(&serial_b()), TxMode::Skydive);
        assert_eq!(
            config.tx_profiles.keys().cloned().collect::<Vec<_>>(),
            vec!["serial:TXA00000000001".to_string()]
        );
        // Forgetting a transmitter forgets that it was switched off.
        assert!(config.remove_tx_profile(&serial_a()));
        assert_eq!(config.tx_mode(&serial_a()), TxMode::Skydive);
        assert!(!config.remove_tx_profile(&serial_a()));
    }

    #[test]
    fn a_stored_transmitter_mode_is_kept_and_a_missing_one_is_on() {
        // Written by an earlier build: one profile switched off, one switched
        // on, one that only has a name, and one with fields this build does
        // not know.
        let json = r#"{
            "tx_profiles": {
                "serial:TXA00000000001": { "display_name": "A", "mode": "Normal" },
                "serial:TXB00000000002": { "display_name": null, "mode": "Skydive" },
                "serial:TXC00000000003": { "display_name": "C" },
                "serial:TXD00000000004": { "mode": "Skydive", "consented": false }
            }
        }"#;
        let config = AppConfig::from_json_str(json).expect("older profiles load");
        let id = |serial: &str| TxId::HardwareSerial(serial.to_string());
        assert_eq!(config.tx_mode(&id("TXA00000000001")), TxMode::Normal);
        assert_eq!(config.tx_mode(&id("TXB00000000002")), TxMode::Skydive);
        assert_eq!(config.tx_mode(&id("TXC00000000003")), TxMode::Skydive);
        assert_eq!(config.tx_mode(&id("TXD00000000004")), TxMode::Skydive);
        assert_eq!(config.tx_mode(&id("TXE00000000005")), TxMode::Skydive);
        assert_eq!(config.display_name_for(&id("TXA00000000001")), Some("A"));

        // Naming a transmitter does not switch it off.
        let mut config = AppConfig::default();
        config.tx_profile_mut(&serial_a()).display_name = Some("机".to_string());
        assert_eq!(config.tx_mode(&serial_a()), TxMode::Skydive);
    }

    #[test]
    fn older_config_has_every_receiver_on_and_a_ten_minute_listening_limit() {
        let legacy = r#"{"master_enabled": true, "tx_profiles": {}}"#;
        let config = AppConfig::from_json_str(legacy).expect("legacy JSON is valid");
        assert!(config.receiver_consents.is_empty());
        assert!(config.receiver_button_control("rx-1"));
        assert_eq!(config.max_listening_minutes, Some(10));
        assert_eq!(config.max_listening_ms(), Some(600_000));
        assert_eq!(AppConfig::default().max_listening_minutes, Some(10));
    }

    #[test]
    fn listening_limit_is_normalized_and_null_disables_it() {
        let disabled = AppConfig::from_json_str(r#"{"max_listening_minutes": null}"#).unwrap();
        assert_eq!(disabled.max_listening_minutes, None);
        assert_eq!(disabled.max_listening_ms(), None);
        // A saved `null` must stay disabled after a round trip.
        let json = disabled.to_json_string().unwrap();
        assert_eq!(
            AppConfig::from_json_str(&json)
                .unwrap()
                .max_listening_minutes,
            None
        );

        let zero = AppConfig::from_json_str(r#"{"max_listening_minutes": 0}"#).unwrap();
        assert_eq!(zero.max_listening_minutes, None, "0 means no limit");
        let huge = AppConfig::from_json_str(r#"{"max_listening_minutes": 999999}"#).unwrap();
        assert_eq!(
            huge.max_listening_minutes,
            Some(MAX_LISTENING_MINUTES_CEILING)
        );

        let mut config = AppConfig::default();
        config.set_max_listening_minutes(Some(3));
        assert_eq!(config.max_listening_ms(), Some(180_000));
        config.set_max_listening_minutes(Some(0));
        assert_eq!(config.max_listening_minutes, None);
    }

    #[test]
    fn a_receiver_is_on_from_the_start_and_only_the_switch_turns_it_off() {
        let rx = r"\\?\HID#VID_2CA3&PID_4015&MI_03&Col01#8&1&0&0000#{guid}";
        let mut config = AppConfig::default();
        // No permission step: a receiver nothing is stored for is on.
        assert!(config.receiver_consents.is_empty());
        assert!(config.receiver_button_control(rx));
        assert!(config.receiver_button_control("another-receiver"));

        // Off is what gets stored, and only for that receiver.
        assert!(config.set_receiver_button_control(rx, false));
        assert!(!config.receiver_button_control(rx));
        // The key ignores the case differences Windows produces.
        assert!(!config.receiver_button_control(&rx.to_ascii_lowercase()));
        assert!(config.receiver_button_control("another-receiver"));
        assert_eq!(config.receiver_consents.len(), 1);

        let json = config.to_json_string().unwrap();
        let parsed = AppConfig::from_json_str(&json).unwrap();
        assert_eq!(parsed, config);
        assert!(!parsed.receiver_button_control(rx));

        // Back on keeps the record; nothing else is needed.
        assert!(config.set_receiver_button_control(rx, true));
        assert!(config.receiver_button_control(rx));
        assert!(config.receiver_consent(rx).is_some());
        // A receiver that can't be named stores nothing.
        assert!(!config.set_receiver_button_control("   ", false));
        assert_eq!(config.receiver_consents.len(), 1);
    }

    #[test]
    fn files_from_builds_with_the_permission_step_keep_their_switch() {
        // What an earlier build wrote after the permission press: the time of
        // the press, and the switch. The time is no longer used but stays in
        // the file; the switch is respected, on or off.
        let stored = r#"{"receiver_consents": {
            "rx-on": {"button_control": true, "consented_at_unix_ms": 1798000000000, "display_name": null},
            "rx-off": {"button_control": false, "consented_at_unix_ms": 1798000000001, "display_name": "desk"}
        }}"#;
        let config = AppConfig::from_json_str(stored).unwrap();
        assert!(config.receiver_button_control("rx-on"));
        assert!(!config.receiver_button_control("rx-off"));
        // A receiver that build never saw is on as well.
        assert!(config.receiver_button_control("rx-new"));
        let written: serde_json::Value =
            serde_json::from_str(&config.to_json_string().unwrap()).unwrap();
        let expected: serde_json::Value = serde_json::from_str(stored).unwrap();
        assert_eq!(written["receiver_consents"], expected["receiver_consents"]);

        // A record this build creates is on unless it was turned off, also
        // when only part of it is in the file.
        let partial = AppConfig::from_json_str(
            r#"{"receiver_consents": {"rx-named": {"display_name": "x"}}}"#,
        )
        .unwrap();
        assert!(partial.receiver_button_control("rx-named"));
        assert_eq!(ReceiverConsent::default().consented_at_unix_ms, 0);
        assert!(ReceiverConsent::default().button_control);
    }

    #[test]
    fn receiver_scope_mode_follows_only_the_receiver_switch() {
        let rx = "rx-standard";
        let scope = TxId::receiver_scope(rx).unwrap();
        let mut config = AppConfig::default();
        // On from the start, with nothing stored.
        assert_eq!(config.effective_mode(&scope), TxMode::Skydive);

        config.set_receiver_button_control(rx, false);
        assert_eq!(config.effective_mode(&scope), TxMode::Normal);
        // A per-TX profile for the scope can never switch it back on.
        config.set_tx_mode(&scope, TxMode::Skydive);
        assert_eq!(config.effective_mode(&scope), TxMode::Normal);
        config.set_receiver_button_control(rx, true);
        assert_eq!(config.effective_mode(&scope), TxMode::Skydive);

        // Other identities keep using their per-TX profile, which is on
        // until that transmitter is switched off; the receiver's switch does
        // not reach them.
        assert_eq!(config.effective_mode(&serial_a()), TxMode::Skydive);
        config.set_tx_mode(&serial_a(), TxMode::Normal);
        assert_eq!(config.effective_mode(&serial_a()), TxMode::Normal);
        config.set_tx_mode(&serial_a(), TxMode::Skydive);
        assert_eq!(config.effective_mode(&serial_a()), TxMode::Skydive);

        assert_eq!(config.display_name_for(&scope), None);
        config.receiver_consents.get_mut(rx).unwrap().display_name =
            Some(" 机のマイク ".to_string());
        assert_eq!(config.display_name_for(&scope), Some("机のマイク"));
        config.tx_profile_mut(&serial_a()).display_name = Some("  ".to_string());
        assert_eq!(config.display_name_for(&serial_a()), None);
        assert_eq!(TxId::from_storage_key(&scope.storage_key()), Some(scope));
    }

    #[test]
    fn invalid_json_returns_error() {
        let error = AppConfig::from_json_str("{not json").expect_err("invalid JSON");
        assert!(matches!(error, ConfigError::Json(_)));
        assert!(error.to_string().contains("configuration JSON error"));
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn save_and_load_file_roundtrip() {
        let path =
            std::env::temp_dir().join(format!("smb-core-config-test-{}.json", std::process::id()));
        let mut config = AppConfig {
            master_enabled: true,
            ..AppConfig::default()
        };
        config.set_tx_mode(&serial_a(), TxMode::Skydive);
        let saved = config.save_to_path(&path);
        let loaded = AppConfig::load_from_path(&path);
        let missing = AppConfig::load_from_path(&path.with_extension("missing.json"));
        let _ = std::fs::remove_file(&path);
        saved.expect("save");
        assert_eq!(loaded.expect("load"), config);
        assert!(matches!(missing, Err(ConfigError::Io(_))));
    }
}
