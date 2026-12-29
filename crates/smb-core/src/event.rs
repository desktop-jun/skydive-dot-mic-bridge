//! Button event types shared between receiver adapters and the gesture layer.
//!
//! Adapters emit [`RawButtonEvent`] values before identity attribution. The
//! bridge resolves the transmitter identity and builds a
//! [`NormalizedButtonEvent`] carrying the attribution; the gesture recognizer
//! only ever consumes normalized events.

use crate::identity::{TxAttribution, TxSlot};

/// Which physical button produced an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ButtonKind {
    /// The lower link button on the transmitter. This is the only button that
    /// may ever trigger an AI action.
    LowerLink,
    /// The upper power / record button. Its short, double and long presses are
    /// always left to the device's native behaviour and never trigger AI
    /// actions.
    UpperPowerRec,
    /// A button report whose kind could not be identified. Never triggers AI.
    Unknown,
}

impl ButtonKind {
    /// True only for [`ButtonKind::LowerLink`].
    pub const fn can_trigger_ai(self) -> bool {
        matches!(self, Self::LowerLink)
    }
}

/// Raw action shape reported for a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum RawButtonAction {
    /// Raw press edge. A source that emits press/release edges treats `Press`
    /// as the start of a press gesture.
    Press,
    /// Raw release edge. Ignored by the gesture recognizer.
    Release,
    /// Press already classified as short by the source. Treated like `Press`
    /// by the gesture recognizer. A source must not emit both `Press` and
    /// `ShortPress` for the same physical press.
    ShortPress,
    /// Long press. Never triggers an AI action; cancels any pending gesture for
    /// the same key (the lower long press is native pairing).
    LongPress,
}

/// Where a button event was observed. Carried for diagnostics and to satisfy
/// the normalized event shape; the safety logic does not depend on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum EventEvidence {
    /// HID report (if a future verified receiver exposes button reports via HID).
    Hid,
    /// Raw Input (`WM_INPUT`) report.
    RawInput,
    /// DUML state push decoded into a button event.
    DumlPush,
    /// Test / mock source. Not produced by a real adapter.
    Mock,
}

/// A button report decoded by a receiver adapter, before transmitter identity
/// attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawButtonEvent {
    /// Receiver instance that produced the report.
    pub rx_instance_id: String,
    /// Physical transmitter slot indicated by the report, if known. `None`
    /// means the report cannot be tied to a specific transmitter (for example
    /// a receiver-level HID collection report); it carries no slot claim and
    /// must be attributed fail-closed (only when a single verified transmitter
    /// is observed or an explicit receiver-level manual binding exists).
    pub tx_slot: Option<TxSlot>,
    /// Which button the report describes.
    pub button: ButtonKind,
    /// Raw action shape.
    pub action: RawButtonAction,
    /// Monotonic timestamp in milliseconds from the same clock used for
    /// [`crate::gesture::GestureRecognizer`].
    pub timestamp_ms: u64,
    /// Evidence source.
    pub evidence: EventEvidence,
}

/// A button event with receiver instance, transmitter attribution, button,
/// action, timestamp and evidence — the normalized input of the gesture
/// recognizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedButtonEvent {
    /// Receiver instance that produced the report.
    pub rx_instance_id: String,
    /// Transmitter attribution resolved at the time of the event. Only
    /// [`TxAttribution::Verified`] can lead to an AI action.
    pub attribution: TxAttribution,
    /// Which button the report describes.
    pub button: ButtonKind,
    /// Raw action shape.
    pub action: RawButtonAction,
    /// Monotonic timestamp in milliseconds.
    pub timestamp_ms: u64,
    /// Evidence source.
    pub evidence: EventEvidence,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::TxId;

    #[test]
    fn only_lower_link_can_trigger_ai() {
        assert!(ButtonKind::LowerLink.can_trigger_ai());
        assert!(!ButtonKind::UpperPowerRec.can_trigger_ai());
        assert!(!ButtonKind::Unknown.can_trigger_ai());
    }

    #[test]
    fn normalized_event_carries_all_fields() {
        let event = NormalizedButtonEvent {
            rx_instance_id: "rx1".to_string(),
            attribution: TxAttribution::Verified {
                tx_id: TxId::HardwareSerial("TXA00000000001".to_string()),
                reason: "test".to_string(),
            },
            button: ButtonKind::LowerLink,
            action: RawButtonAction::ShortPress,
            timestamp_ms: 1234,
            evidence: EventEvidence::Mock,
        };
        assert_eq!(event.timestamp_ms, 1234);
        assert_eq!(event.evidence, EventEvidence::Mock);
        assert!(event.attribution.is_verified());
    }
}
