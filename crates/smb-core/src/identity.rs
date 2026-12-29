//! Transmitter identity attribution with fail-closed guarantees.
//!
//! A transmitter (TX) is identified by its 14-byte ASCII hardware serial, which
//! the receiver reports over the read-only DUML link. That identifier is stable
//! across receiver swaps (for example standard RX to mobile RX) and across
//! TX slot changes, so a user's per-TX settings follow the physical TX.
//!
//! Slot numbers, connection order, USB VID/PID and display names are **never**
//! used as identity. When the serial is unavailable, or when the same serial is
//! reported by more than one receiver connection, or when a manual registration
//! has gone stale because the topology changed, the resolver returns
//! [`TxAttribution::Ambiguous`] and callers must treat the TX as being in
//! Normal mode (no AI actions).
//!
//! Manual registration is available for hardware whose serial cannot be read.
//! It is always an explicit user action and is invalidated by any topology or
//! receiver change until the user confirms it again.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Physical transmitter slot reported by a receiver (`TX1` / `TX2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TxSlot {
    /// First transmitter slot / unit byte `0x01`.
    Tx1,
    /// Second transmitter slot / unit byte `0x02`.
    Tx2,
}

impl TxSlot {
    /// Map a DUML physical unit byte (`0x01` = TX1, `0x02` = TX2) to a slot.
    pub const fn from_unit_byte(unit: u8) -> Option<Self> {
        match unit {
            0x01 => Some(Self::Tx1),
            0x02 => Some(Self::Tx2),
            _ => None,
        }
    }

    /// DUML unit byte for this slot.
    pub const fn unit_byte(self) -> u8 {
        match self {
            Self::Tx1 => 0x01,
            Self::Tx2 => 0x02,
        }
    }
}

impl fmt::Display for TxSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tx1 => f.write_str("TX1"),
            Self::Tx2 => f.write_str("TX2"),
        }
    }
}

/// Stable identity of one physical transmitter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TxId {
    /// A transmitter whose 14-byte ASCII hardware serial was read from the
    /// device. This is the preferred identity and is inherited across receiver
    /// swaps and slot changes.
    HardwareSerial(String),
    /// A user-assigned identity for a transmitter whose hardware serial is
    /// unavailable. Only valid while the explicit registration remains fresh.
    ManualBinding(String),
    /// Every transmitter linked to one consented receiver, without claiming
    /// which physical transmitter it is. The value is the receiver consent
    /// key (see [`receiver_consent_key`]).
    ///
    /// This is the honest scope of a zero-driver HID press: the report says
    /// "the lower button of a transmitter on this receiver was pressed" and
    /// nothing more. Whether the scope may act is decided by the persistent
    /// receiver consent in [`crate::config::AppConfig`], never by a per-TX
    /// profile.
    ReceiverScope(String),
}

/// Maximum length of the hardware serial reported over DUML (14 ASCII bytes).
pub const MAX_SERIAL_LEN: usize = 14;

/// Validate and normalize a serial observed in device data.
///
/// Leading/trailing NUL padding and ASCII whitespace are trimmed. The result
/// must be 1 to 14 printable, non-space ASCII characters. Returns `None` for
/// empty, over-long, non-ASCII or placeholder-style binary garbage so that it
/// can never be mistaken for a stable identifier.
pub fn sanitize_serial(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if trimmed.is_empty() || trimmed.len() > MAX_SERIAL_LEN {
        return None;
    }
    if !trimmed.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return None;
    }
    Some(trimmed.to_string())
}

impl TxId {
    /// Build a [`TxId::HardwareSerial`] from raw serial bytes. Returns `None`
    /// unless the bytes decode to a valid serial (see [`sanitize_serial`]).
    pub fn from_serial_bytes(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        sanitize_serial(text).map(Self::HardwareSerial)
    }

    /// Build a [`TxId::HardwareSerial`] from a serial string (validated and
    /// normalized like [`TxId::from_serial_bytes`]).
    pub fn hardware_serial(serial: &str) -> Option<Self> {
        sanitize_serial(serial).map(Self::HardwareSerial)
    }

    /// Build a [`TxId::ManualBinding`] from a non-empty user label.
    pub fn manual_binding(label: &str) -> Option<Self> {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(Self::ManualBinding(trimmed.to_string()))
        }
    }

    /// Stable string key used for per-TX profiles in [`crate::config::AppConfig`].
    pub fn storage_key(&self) -> String {
        match self {
            Self::HardwareSerial(value) => format!("serial:{value}"),
            Self::ManualBinding(value) => format!("manual:{value}"),
            Self::ReceiverScope(value) => format!("receiver:{value}"),
        }
    }

    /// Build a [`TxId::ReceiverScope`] for a receiver instance id.
    pub fn receiver_scope(rx_instance_id: &str) -> Option<Self> {
        receiver_consent_key(rx_instance_id).map(Self::ReceiverScope)
    }

    /// True for [`TxId::ReceiverScope`].
    pub const fn is_receiver_scope(&self) -> bool {
        matches!(self, Self::ReceiverScope(_))
    }

    /// Parse a key produced by [`TxId::storage_key`].
    pub fn from_storage_key(key: &str) -> Option<Self> {
        if let Some(serial) = key.strip_prefix("serial:") {
            return Self::hardware_serial(serial);
        }
        if let Some(label) = key.strip_prefix("manual:") {
            return Self::manual_binding(label);
        }
        if let Some(receiver) = key.strip_prefix("receiver:") {
            return Self::receiver_scope(receiver);
        }
        None
    }
}

/// Key under which a receiver's persistent button-control consent is stored.
///
/// This is the single place that decides what "the same receiver" means. It
/// is the receiver instance id the adapter reports (on Windows the HID device
/// interface path), trimmed and lower-cased so that the case differences
/// Windows produces for the same path do not create a second key.
///
/// The key survives application restarts, sleep and re-plugging into the same
/// USB port. Whether it survives a move to another USB port depends on the
/// receiver exposing a USB serial number, which has not been measured; if the
/// key changes, the consent is simply not found and one new button press
/// grants it again (fail-closed, never a silent carry-over to another device).
///
/// Returns `None` for an empty id.
pub fn receiver_consent_key(rx_instance_id: &str) -> Option<String> {
    let trimmed = rx_instance_id.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}

impl fmt::Display for TxId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.storage_key())
    }
}

/// One connected transmitter as reported by a receiver adapter, before
/// identity attribution.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TxObservation {
    /// Stable identifier of the receiver instance within the current connection
    /// (for example the USB instance path). Not a transmitter identifier.
    pub rx_instance_id: String,
    /// Receiver hardware serial if the receiver reported one, used only to keep
    /// manual bindings anchored to the same receiver.
    pub rx_serial: Option<String>,
    /// Physical slot the transmitter currently occupies.
    pub slot: TxSlot,
    /// Transmitter hardware serial if it was read, otherwise `None`.
    pub tx_serial: Option<String>,
}

/// Result of attributing a transmitter or a button report to a physical TX.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxAttribution {
    /// The transmitter is positively identified. Only this variant may ever
    /// pass an AI mode gate.
    Verified {
        /// Stable transmitter identity.
        tx_id: TxId,
        /// Human-readable reason for the decision (never contains the serial
        /// value itself, so it is safe for diagnostic logs).
        reason: String,
    },
    /// Identity data exists but is not conclusive (missing serial, duplicate
    /// serial across receiver connections, stale manual binding, ...). Callers
    /// must treat the TX as Normal mode and must not guess.
    Ambiguous {
        /// Human-readable reason.
        reason: String,
    },
    /// No identity data at all is available for the event source. Callers must
    /// not act.
    Unknown {
        /// Human-readable reason.
        reason: String,
    },
}

impl TxAttribution {
    /// True only for [`TxAttribution::Verified`].
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified { .. })
    }

    /// The verified transmitter identity, if any.
    pub fn tx_id(&self) -> Option<&TxId> {
        match self {
            Self::Verified { tx_id, .. } => Some(tx_id),
            Self::Ambiguous { .. } | Self::Unknown { .. } => None,
        }
    }

    /// Human-readable reason for this attribution.
    pub fn reason(&self) -> &str {
        match self {
            Self::Verified { reason, .. }
            | Self::Ambiguous { reason }
            | Self::Unknown { reason } => reason,
        }
    }
}

/// Errors from explicit transmitter registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityError {
    /// A manual registration needs a non-empty label.
    EmptyManualLabel,
    /// The observation to register is not part of the current receiver
    /// topology.
    TargetNotInObservations,
    /// Manual registration is only for transmitters whose hardware serial is
    /// unavailable; the hardware serial is authoritative when present.
    HardwareSerialAvailable,
    /// The same receiver/slot is reported more than once in the current
    /// topology, so no unambiguous target exists to register.
    DuplicateObservation,
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyManualLabel => f.write_str("manual registration requires a non-empty label"),
            Self::TargetNotInObservations => {
                f.write_str("the transmitter to register is not in the current observations")
            }
            Self::HardwareSerialAvailable => f.write_str(
                "hardware serial is available; it is authoritative and manual registration is refused",
            ),
            Self::DuplicateObservation => f.write_str(
                "the receiver/slot is reported more than once; cannot register an ambiguous target",
            ),
        }
    }
}

impl std::error::Error for IdentityError {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ManualBinding {
    tx_id: TxId,
    rx_serial: Option<String>,
    topology: BTreeSet<(String, TxSlot)>,
}

/// Resolves transmitter observations to stable identities without guessing.
///
/// The resolver is pure and OS-independent. Feed it the complete set of
/// currently connected transmitters across all receivers with
/// [`TxIdentityResolver::resolve_all`]; partial views can make a duplicated
/// serial look unique, so the caller must pass every active observation.
#[derive(Debug, Clone, Default)]
pub struct TxIdentityResolver {
    manual_bindings: BTreeMap<(String, TxSlot), ManualBinding>,
}

impl TxIdentityResolver {
    /// Create an empty resolver without manual bindings.
    pub fn new() -> Self {
        Self::default()
    }

    fn topology_of(all: &[TxObservation]) -> BTreeSet<(String, TxSlot)> {
        all.iter()
            .map(|obs| (obs.rx_instance_id.clone(), obs.slot))
            .collect()
    }

    /// Resolve the attribution of `target` in the context of every currently
    /// connected TX observation.
    ///
    /// Decision order:
    /// 1. Duplicate `(rx_instance_id, slot)` observations are ambiguous.
    /// 2. A valid hardware serial is verified unless more than one observation
    ///    reports the same serial (duplicate events could not be told apart).
    /// 3. Without a serial, only an explicit manual binding for the same
    ///    receiver/slot, with the same receiver serial and the exact same
    ///    topology as when it was registered, verifies.
    /// 4. Everything else is ambiguous.
    pub fn resolve(&self, target: &TxObservation, all: &[TxObservation]) -> TxAttribution {
        let same_slot = all
            .iter()
            .filter(|obs| obs.rx_instance_id == target.rx_instance_id && obs.slot == target.slot)
            .count();
        if same_slot > 1 {
            return TxAttribution::Ambiguous {
                reason: "the receiver/slot is reported more than once; transmitter identity is ambiguous".to_string(),
            };
        }

        let target_serial = target.tx_serial.as_deref().and_then(sanitize_serial);
        if let Some(serial) = target_serial {
            let reporting = all
                .iter()
                .filter(|obs| {
                    obs.tx_serial
                        .as_deref()
                        .and_then(sanitize_serial)
                        .as_deref()
                        == Some(serial.as_str())
                })
                .count();
            if reporting > 1 {
                return TxAttribution::Ambiguous {
                    reason: "the same transmitter serial is reported by multiple receiver connections; duplicate events cannot be attributed".to_string(),
                };
            }
            return TxAttribution::Verified {
                tx_id: TxId::HardwareSerial(serial),
                reason: "hardware serial observed on this transmitter".to_string(),
            };
        }

        let key = (target.rx_instance_id.clone(), target.slot);
        let Some(binding) = self.manual_bindings.get(&key) else {
            return TxAttribution::Ambiguous {
                reason: "transmitter serial is unavailable and no explicit manual registration exists for this receiver slot".to_string(),
            };
        };
        let target_rx_serial = target.rx_serial.as_deref().and_then(sanitize_serial);
        if binding.rx_serial != target_rx_serial {
            return TxAttribution::Ambiguous {
                reason: "manual registration no longer matches: receiver identity changed; re-confirm manually".to_string(),
            };
        }
        if binding.topology != Self::topology_of(all) {
            return TxAttribution::Ambiguous {
                reason: "manual registration is stale after a receiver/transmitter topology change; re-confirm manually".to_string(),
            };
        }
        TxAttribution::Verified {
            tx_id: binding.tx_id.clone(),
            reason: "explicit manual registration (serial unavailable)".to_string(),
        }
    }

    /// Resolve every observation in `observations`, returning attributions in
    /// the same order.
    pub fn resolve_all(&self, observations: &[TxObservation]) -> Vec<TxAttribution> {
        observations
            .iter()
            .map(|obs| self.resolve(obs, observations))
            .collect()
    }

    /// Explicitly register a transmitter whose hardware serial is unavailable.
    ///
    /// `target` must be one of `all`, which must contain every currently
    /// connected TX. The registration is anchored to the receiver serial and
    /// to the exact topology present now; any later receiver change, TX
    /// reconnect or slot change makes it stale (resolved as
    /// [`TxAttribution::Ambiguous`]) until the user calls this method again.
    ///
    /// Registration is refused when a valid hardware serial is available for
    /// `target`, because the serial is authoritative.
    pub fn register_manual_binding(
        &mut self,
        target: &TxObservation,
        all: &[TxObservation],
        label: &str,
    ) -> Result<TxId, IdentityError> {
        let tx_id = TxId::manual_binding(label).ok_or(IdentityError::EmptyManualLabel)?;
        let present = all.iter().any(|obs| obs == target);
        if !present {
            return Err(IdentityError::TargetNotInObservations);
        }
        let same_slot = all
            .iter()
            .filter(|obs| obs.rx_instance_id == target.rx_instance_id && obs.slot == target.slot)
            .count();
        if same_slot > 1 {
            return Err(IdentityError::DuplicateObservation);
        }
        if target
            .tx_serial
            .as_deref()
            .and_then(sanitize_serial)
            .is_some()
        {
            return Err(IdentityError::HardwareSerialAvailable);
        }
        let binding = ManualBinding {
            tx_id: tx_id.clone(),
            rx_serial: target.rx_serial.as_deref().and_then(sanitize_serial),
            topology: Self::topology_of(all),
        };
        self.manual_bindings
            .insert((target.rx_instance_id.clone(), target.slot), binding);
        Ok(tx_id)
    }

    /// Remove the manual registration for one receiver/slot. Returns whether a
    /// registration existed.
    pub fn revoke_manual_binding(&mut self, rx_instance_id: &str, slot: TxSlot) -> bool {
        self.manual_bindings
            .remove(&(rx_instance_id.to_string(), slot))
            .is_some()
    }

    /// Remove every manual registration (for example after sleep resume, when
    /// receiver identity cannot be guaranteed).
    pub fn revoke_all_manual_bindings(&mut self) {
        self.manual_bindings.clear();
    }

    /// Forget manual registrations anchored to a receiver instance that has
    /// been disconnected.
    pub fn on_rx_disconnected(&mut self, rx_instance_id: &str) {
        self.manual_bindings
            .retain(|(rx, _), _| rx != rx_instance_id);
    }

    /// Whether a manual registration currently exists for the receiver/slot.
    pub fn has_manual_binding(&self, rx_instance_id: &str, slot: TxSlot) -> bool {
        self.manual_bindings
            .contains_key(&(rx_instance_id.to_string(), slot))
    }

    /// Number of manual registrations currently stored.
    pub fn manual_binding_count(&self) -> usize {
        self.manual_bindings.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(rx: &str, slot: TxSlot, serial: Option<&str>) -> TxObservation {
        TxObservation {
            rx_instance_id: rx.to_string(),
            rx_serial: None,
            slot,
            tx_serial: serial.map(str::to_string),
        }
    }

    const SERIAL_A: &str = "TXA00000000001";
    const SERIAL_B: &str = "TXB00000000002";

    #[test]
    fn serial_sanitization_rejects_garbage() {
        assert_eq!(
            sanitize_serial("  TXA00000000001\0\0"),
            Some(SERIAL_A.to_string())
        );
        assert_eq!(sanitize_serial(""), None);
        assert_eq!(sanitize_serial("   "), None);
        assert_eq!(sanitize_serial("\0\0"), None);
        assert_eq!(sanitize_serial("0123456789ABCDE"), None); // 15 chars
        assert_eq!(sanitize_serial("TXA 0000"), None); // inner space
        assert_eq!(sanitize_serial("TX\x01A"), None); // non-printable
        assert_eq!(
            TxId::from_serial_bytes(b"TXA00000000001\0"),
            Some(TxId::HardwareSerial(SERIAL_A.to_string()))
        );
        assert_eq!(TxId::from_serial_bytes(&[0xff, 0xfe]), None);
    }

    #[test]
    fn tx_id_storage_keys_roundtrip() {
        let serial = TxId::HardwareSerial(SERIAL_A.to_string());
        assert_eq!(serial.storage_key(), "serial:TXA00000000001");
        assert_eq!(
            TxId::from_storage_key("serial:TXA00000000001"),
            Some(serial.clone())
        );
        let manual = TxId::ManualBinding("TX-A".to_string());
        assert_eq!(manual.storage_key(), "manual:TX-A");
        assert_eq!(TxId::from_storage_key("manual:TX-A"), Some(manual));
        assert_eq!(TxId::from_storage_key("other:x"), None);
        assert_eq!(TxId::manual_binding("   "), None);
        assert_eq!(
            TxId::manual_binding("  TX-A "),
            Some(TxId::ManualBinding("TX-A".into()))
        );
    }

    #[test]
    fn valid_unique_serial_is_verified() {
        let resolver = TxIdentityResolver::new();
        let a = obs("rx1", TxSlot::Tx1, Some(SERIAL_A));
        let b = obs("rx1", TxSlot::Tx2, Some(SERIAL_B));
        let all = [a.clone(), b.clone()];
        let attr = resolver.resolve(&a, &all);
        assert_eq!(
            attr,
            TxAttribution::Verified {
                tx_id: TxId::HardwareSerial(SERIAL_A.to_string()),
                reason: attr.reason().to_string(),
            }
        );
        assert_eq!(
            resolver.resolve(&b, &all).tx_id(),
            Some(&TxId::HardwareSerial(SERIAL_B.to_string()))
        );
        assert!(!attr.reason().contains(SERIAL_A));
        assert!(resolver
            .resolve_all(&all)
            .iter()
            .all(TxAttribution::is_verified));
    }

    #[test]
    fn missing_serial_without_registration_is_ambiguous() {
        let resolver = TxIdentityResolver::new();
        let a = obs("rx1", TxSlot::Tx1, None);
        let attr = resolver.resolve(&a, std::slice::from_ref(&a));
        assert!(matches!(attr, TxAttribution::Ambiguous { .. }));
        assert!(attr.tx_id().is_none());
        // Garbage serial is treated as missing, never guessed from the slot.
        let junk = obs("rx1", TxSlot::Tx1, Some("\0\0\0"));
        assert!(matches!(
            resolver.resolve(&junk, std::slice::from_ref(&junk)),
            TxAttribution::Ambiguous { .. }
        ));
    }

    #[test]
    fn duplicate_serial_across_receivers_is_ambiguous() {
        let resolver = TxIdentityResolver::new();
        let a1 = obs("rx1", TxSlot::Tx1, Some(SERIAL_A));
        let a2 = obs("rx2", TxSlot::Tx1, Some(SERIAL_A));
        let all = [a1.clone(), a2.clone()];
        assert!(matches!(
            resolver.resolve(&a1, &all),
            TxAttribution::Ambiguous { .. }
        ));
        assert!(matches!(
            resolver.resolve(&a2, &all),
            TxAttribution::Ambiguous { .. }
        ));
        // A different TX on rx2 is still verified; only the duplicated serial is ambiguous.
        let b2 = obs("rx2", TxSlot::Tx2, Some(SERIAL_B));
        let all = [a1.clone(), a2.clone(), b2.clone()];
        assert!(matches!(
            resolver.resolve(&a1, &all),
            TxAttribution::Ambiguous { .. }
        ));
        assert_eq!(
            resolver.resolve(&b2, &all).tx_id(),
            Some(&TxId::HardwareSerial(SERIAL_B.to_string()))
        );
    }

    #[test]
    fn serial_attribution_follows_tx_after_slot_swap() {
        let resolver = TxIdentityResolver::new();
        let before = [
            obs("rx1", TxSlot::Tx1, Some(SERIAL_A)),
            obs("rx1", TxSlot::Tx2, Some(SERIAL_B)),
        ];
        assert_eq!(
            resolver.resolve(&before[0], &before).tx_id(),
            Some(&TxId::HardwareSerial(SERIAL_A.to_string()))
        );
        // A and B swap slots: identity follows the serial, not the slot.
        let after = [
            obs("rx1", TxSlot::Tx1, Some(SERIAL_B)),
            obs("rx1", TxSlot::Tx2, Some(SERIAL_A)),
        ];
        assert_eq!(
            resolver.resolve(&after[0], &after).tx_id(),
            Some(&TxId::HardwareSerial(SERIAL_B.to_string()))
        );
        assert_eq!(
            resolver.resolve(&after[1], &after).tx_id(),
            Some(&TxId::HardwareSerial(SERIAL_A.to_string()))
        );
    }

    #[test]
    fn duplicate_receiver_slot_observation_is_ambiguous() {
        let resolver = TxIdentityResolver::new();
        let a = obs("rx1", TxSlot::Tx1, Some(SERIAL_A));
        let all = [a.clone(), a.clone()];
        assert!(matches!(
            resolver.resolve(&a, &all),
            TxAttribution::Ambiguous { .. }
        ));
    }

    #[test]
    fn manual_registration_verifies_and_is_explicit() {
        let mut resolver = TxIdentityResolver::new();
        let a = obs("rx1", TxSlot::Tx1, None);
        let all = [a.clone()];
        let tx_id = resolver
            .register_manual_binding(&a, &all, "  TX-A ")
            .expect("registration succeeds");
        assert_eq!(tx_id, TxId::ManualBinding("TX-A".to_string()));
        let attr = resolver.resolve(&a, &all);
        assert_eq!(attr.tx_id(), Some(&tx_id));
        assert!(attr.is_verified());
        assert!(resolver.has_manual_binding("rx1", TxSlot::Tx1));
        assert_eq!(resolver.manual_binding_count(), 1);
        assert!(resolver.revoke_manual_binding("rx1", TxSlot::Tx1));
        assert!(matches!(
            resolver.resolve(&a, &all),
            TxAttribution::Ambiguous { .. }
        ));
    }

    #[test]
    fn manual_registration_rejects_bad_inputs() {
        let mut resolver = TxIdentityResolver::new();
        let a = obs("rx1", TxSlot::Tx1, None);
        let b = obs("rx1", TxSlot::Tx2, None);
        let all = [a.clone(), b.clone()];
        assert_eq!(
            resolver.register_manual_binding(&a, &all, "   "),
            Err(IdentityError::EmptyManualLabel)
        );
        assert_eq!(
            resolver.register_manual_binding(&obs("rx9", TxSlot::Tx1, None), &all, "X"),
            Err(IdentityError::TargetNotInObservations)
        );
        let with_serial = obs("rx1", TxSlot::Tx1, Some(SERIAL_A));
        assert_eq!(
            resolver.register_manual_binding(&with_serial, std::slice::from_ref(&with_serial), "X"),
            Err(IdentityError::HardwareSerialAvailable)
        );
        assert_eq!(resolver.manual_binding_count(), 0);
    }

    #[test]
    fn manual_registration_is_stale_after_topology_change() {
        let mut resolver = TxIdentityResolver::new();
        let a = obs("rx1", TxSlot::Tx1, None);
        let all = [a.clone()];
        let tx_id = resolver.register_manual_binding(&a, &all, "TX-A").unwrap();
        // A second transmitter appears: identity is no longer guaranteed.
        let b = obs("rx1", TxSlot::Tx2, None);
        let changed = [a.clone(), b];
        assert!(matches!(
            resolver.resolve(&a, &changed),
            TxAttribution::Ambiguous { .. }
        ));
        // Slot swap with the same count also changes the topology set.
        let moved = [obs("rx1", TxSlot::Tx2, None)];
        assert!(matches!(
            resolver.resolve(&moved[0], &moved),
            TxAttribution::Ambiguous { .. }
        ));
        // Re-confirming against the current topology makes it valid again.
        resolver
            .register_manual_binding(&a, &changed, "TX-A")
            .unwrap();
        let attr = resolver.resolve(&a, &changed);
        assert_eq!(attr.tx_id(), Some(&tx_id));
    }

    #[test]
    fn manual_registration_is_stale_after_rx_change_or_disconnect() {
        let mut resolver = TxIdentityResolver::new();
        let a = obs("rx1", TxSlot::Tx1, None);
        let all = [a.clone()];
        resolver.register_manual_binding(&a, &all, "TX-A").unwrap();
        // Same slot on a different receiver instance is not covered by the binding.
        let other_rx = obs("rx2", TxSlot::Tx1, None);
        assert!(matches!(
            resolver.resolve(&other_rx, std::slice::from_ref(&other_rx)),
            TxAttribution::Ambiguous { .. }
        ));
        resolver.on_rx_disconnected("rx1");
        assert!(!resolver.has_manual_binding("rx1", TxSlot::Tx1));
        assert_eq!(resolver.manual_binding_count(), 0);

        resolver.register_manual_binding(&a, &all, "TX-A").unwrap();
        resolver.revoke_all_manual_bindings();
        assert!(matches!(
            resolver.resolve(&a, &all),
            TxAttribution::Ambiguous { .. }
        ));
    }

    #[test]
    fn manual_binding_checks_receiver_serial() {
        let mut resolver = TxIdentityResolver::new();
        let mut a = obs("rx1", TxSlot::Tx1, None);
        a.rx_serial = Some("RX000000000001".to_string());
        let all = [a.clone()];
        resolver.register_manual_binding(&a, &all, "TX-A").unwrap();
        assert!(resolver.resolve(&a, &all).is_verified());
        let mut different_rx = a.clone();
        different_rx.rx_serial = Some("RX000000000002".to_string());
        assert!(matches!(
            resolver.resolve(&different_rx, std::slice::from_ref(&different_rx)),
            TxAttribution::Ambiguous { .. }
        ));
    }

    #[test]
    fn hardware_serial_takes_precedence_over_stale_manual_binding() {
        let mut resolver = TxIdentityResolver::new();
        let a = obs("rx1", TxSlot::Tx1, None);
        resolver
            .register_manual_binding(&a, std::slice::from_ref(&a), "TX-A")
            .unwrap();
        let with_serial = obs("rx1", TxSlot::Tx1, Some(SERIAL_A));
        let attr = resolver.resolve(&with_serial, std::slice::from_ref(&with_serial));
        assert_eq!(
            attr.tx_id(),
            Some(&TxId::HardwareSerial(SERIAL_A.to_string()))
        );
    }
}
