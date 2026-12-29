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
//! * per-receiver button-control consents (default empty: no receiver may
//!   drive Skydive until the user grants it with a real button press),
//! * the PC-side listening time limit in minutes (default 10; `None`
//!   disables the limit).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::gesture::{clamp_double_press_window, DEFAULT_DOUBLE_PRESS_WINDOW_MS};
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

/// Persistent, user-granted permission for one receiver's lower button to
/// operate Skydive.
///
/// The consent is about the **receiver**, not about an individual
/// transmitter: a zero-driver HID press carries no transmitter identity, so
/// every transmitter linked to the consented receiver can trigger the action.
/// The consent is only ever created by a real button press observed while the
/// user asked for it (press-to-consent), and it is removed or switched off
/// only by an explicit user action. It is not cleared by an application
/// restart, sleep/resume or re-plugging the receiver.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReceiverConsent {
    /// Whether the lower button currently operates Skydive (the user-facing
    /// "下ボタンで Skydive を操作" ON/OFF switch). Switching it off keeps the
    /// consent record so switching it back on needs no new press.
    pub button_control: bool,
    /// Wall-clock time of the consenting press, in milliseconds since the
    /// Unix epoch. `0` when unknown.
    pub consented_at_unix_ms: u64,
    /// Optional user-facing name for the receiver. Never used as an identity.
    pub display_name: Option<String>,
}

/// Per-transmitter profile, keyed by [`TxId::storage_key`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TxProfile {
    /// Optional user-facing display name. Never used as an identity.
    pub display_name: Option<String>,
    /// Button interpretation mode. Default [`TxMode::Normal`].
    pub mode: TxMode,
}

/// Application configuration stored on the PC as JSON.
///
/// Deserialization uses [`Default`] for missing fields and normalizes the
/// double-tap window into the supported range. Unknown fields are ignored for
/// forward compatibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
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
    /// Per-receiver button-control consents, keyed by
    /// [`receiver_consent_key`]. Default empty: no receiver may operate
    /// Skydive until the user grants it with a real button press. Entries
    /// persist across restarts, sleep/resume and reconnects.
    #[serde(default)]
    pub receiver_consents: BTreeMap<String, ReceiverConsent>,
    /// PC-side listening time limit in minutes for sessions started by this
    /// application. Default `Some(10)`; `None` disables the limit. Older
    /// configuration files without the field deserialize to `Some(10)`.
    #[serde(default = "default_max_listening_minutes")]
    pub max_listening_minutes: Option<u32>,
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

    /// The consent record for a receiver instance, if one exists.
    pub fn receiver_consent(&self, rx_instance_id: &str) -> Option<&ReceiverConsent> {
        let key = receiver_consent_key(rx_instance_id)?;
        self.receiver_consents.get(&key)
    }

    /// True only when the receiver has a consent record **and** its button
    /// control switch is on.
    pub fn receiver_button_control(&self, rx_instance_id: &str) -> bool {
        self.receiver_consent(rx_instance_id)
            .is_some_and(|consent| consent.button_control)
    }

    /// Record a consent for a receiver and switch its button control on.
    /// An existing display name is kept. Returns `false` (and stores nothing)
    /// when the instance id is empty.
    pub fn grant_receiver_consent(
        &mut self,
        rx_instance_id: &str,
        consented_at_unix_ms: u64,
    ) -> bool {
        let Some(key) = receiver_consent_key(rx_instance_id) else {
            return false;
        };
        let consent = self.receiver_consents.entry(key).or_default();
        consent.button_control = true;
        consent.consented_at_unix_ms = consented_at_unix_ms;
        true
    }

    /// Switch a consented receiver's button control on or off. Returns
    /// `false` when the receiver has no consent record: the switch can never
    /// create a consent on its own.
    pub fn set_receiver_button_control(&mut self, rx_instance_id: &str, enabled: bool) -> bool {
        let Some(key) = receiver_consent_key(rx_instance_id) else {
            return false;
        };
        match self.receiver_consents.get_mut(&key) {
            Some(consent) => {
                consent.button_control = enabled;
                true
            }
            None => false,
        }
    }

    /// Remove a receiver's consent record. Returns whether one existed.
    pub fn revoke_receiver_consent(&mut self, rx_instance_id: &str) -> bool {
        receiver_consent_key(rx_instance_id)
            .is_some_and(|key| self.receiver_consents.remove(&key).is_some())
    }

    /// Get the profile for a transmitter, if one exists.
    pub fn tx_profile(&self, tx_id: &TxId) -> Option<&TxProfile> {
        self.tx_profiles.get(&tx_id.storage_key())
    }

    /// Get a mutable profile for a transmitter, creating a default profile
    /// (Normal mode) when none exists.
    pub fn tx_profile_mut(&mut self, tx_id: &TxId) -> &mut TxProfile {
        self.tx_profiles.entry(tx_id.storage_key()).or_default()
    }

    /// Remove the profile for a transmitter. Returns whether one existed.
    pub fn remove_tx_profile(&mut self, tx_id: &TxId) -> bool {
        self.tx_profiles.remove(&tx_id.storage_key()).is_some()
    }

    /// Mode configured for a transmitter. Unknown transmitters default to
    /// [`TxMode::Normal`].
    pub fn tx_mode(&self, tx_id: &TxId) -> TxMode {
        self.tx_profile(tx_id)
            .map(|profile| profile.mode)
            .unwrap_or_default()
    }

    /// Set the mode for a transmitter, creating its profile when necessary.
    pub fn set_tx_mode(&mut self, tx_id: &TxId, mode: TxMode) {
        self.tx_profile_mut(tx_id).mode = mode;
    }

    /// The mode that actually applies to an identity.
    ///
    /// For [`TxId::ReceiverScope`] the receiver consent is the only truth:
    /// [`TxMode::Skydive`] while its button control is on, otherwise
    /// [`TxMode::Normal`]. Per-TX profiles are never consulted for it, so
    /// there is no second place that could disagree. Every other identity
    /// uses its per-TX profile ([`AppConfig::tx_mode`]).
    pub fn effective_mode(&self, tx_id: &TxId) -> TxMode {
        match tx_id {
            TxId::ReceiverScope(key) => {
                if self
                    .receiver_consents
                    .get(key)
                    .is_some_and(|consent| consent.button_control)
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
        assert_eq!(config.tx_mode(&serial_a()), TxMode::Normal);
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
        config.set_tx_mode(&manual, TxMode::Skydive);

        let json = config.to_json_string().expect("serialize");
        assert!(json.contains("\"mode\": \"Skydive\""));
        let parsed = AppConfig::from_json_str(&json).expect("deserialize");
        assert_eq!(parsed, config);
        assert_eq!(parsed.tx_mode(&serial_a()), TxMode::Skydive);
        assert_eq!(parsed.tx_mode(&manual), TxMode::Skydive);
        assert_eq!(parsed.tx_mode(&serial_b()), TxMode::Normal);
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
        config.set_tx_mode(&serial_a(), TxMode::Skydive);
        // The same hardware serial keeps its profile regardless of which
        // receiver or slot currently reports it: lookup only uses the TxId.
        assert_eq!(config.tx_mode(&serial_a()), TxMode::Skydive);
        assert_eq!(config.tx_mode(&serial_b()), TxMode::Normal);
        assert_eq!(
            config.tx_profiles.keys().cloned().collect::<Vec<_>>(),
            vec!["serial:TXA00000000001".to_string()]
        );
        assert!(config.remove_tx_profile(&serial_a()));
        assert_eq!(config.tx_mode(&serial_a()), TxMode::Normal);
        assert!(!config.remove_tx_profile(&serial_a()));
    }

    #[test]
    fn older_config_has_no_receiver_consent_and_a_ten_minute_listening_limit() {
        let legacy = r#"{"master_enabled": true, "tx_profiles": {}}"#;
        let config = AppConfig::from_json_str(legacy).expect("legacy JSON is valid");
        assert!(config.receiver_consents.is_empty());
        assert!(!config.receiver_button_control("rx-1"));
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
    fn receiver_consent_is_created_only_by_grant_and_survives_a_roundtrip() {
        let rx = r"\\?\HID#VID_2CA3&PID_4015&MI_03&Col01#8&1&0&0000#{guid}";
        let mut config = AppConfig::default();
        // The switch alone can never create a consent.
        assert!(!config.set_receiver_button_control(rx, true));
        assert!(config.receiver_consents.is_empty());

        assert!(config.grant_receiver_consent(rx, 1_798_000_000_000));
        assert!(config.receiver_button_control(rx));
        // The key ignores the case differences Windows produces.
        assert!(config.receiver_button_control(&rx.to_ascii_lowercase()));
        assert!(!config.receiver_button_control("another-receiver"));

        let json = config.to_json_string().unwrap();
        let parsed = AppConfig::from_json_str(&json).unwrap();
        assert_eq!(parsed, config);
        assert!(parsed.receiver_button_control(rx));
        assert_eq!(
            parsed.receiver_consent(rx).unwrap().consented_at_unix_ms,
            1_798_000_000_000
        );

        // OFF keeps the record; ON needs no new grant; revoke removes it.
        assert!(config.set_receiver_button_control(rx, false));
        assert!(!config.receiver_button_control(rx));
        assert!(config.receiver_consent(rx).is_some());
        assert!(config.set_receiver_button_control(rx, true));
        assert!(config.receiver_button_control(rx));
        assert!(config.revoke_receiver_consent(rx));
        assert!(!config.revoke_receiver_consent(rx));
        assert!(!config.grant_receiver_consent("   ", 1));
    }

    #[test]
    fn receiver_scope_mode_follows_only_the_consent_switch() {
        let rx = "rx-standard";
        let scope = TxId::receiver_scope(rx).unwrap();
        let mut config = AppConfig::default();
        assert_eq!(config.effective_mode(&scope), TxMode::Normal);

        // A per-TX profile for the scope can never switch it on.
        config.set_tx_mode(&scope, TxMode::Skydive);
        assert_eq!(config.effective_mode(&scope), TxMode::Normal);

        config.grant_receiver_consent(rx, 1);
        assert_eq!(config.effective_mode(&scope), TxMode::Skydive);
        config.set_receiver_button_control(rx, false);
        assert_eq!(config.effective_mode(&scope), TxMode::Normal);

        // Other identities keep using their per-TX profile.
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
