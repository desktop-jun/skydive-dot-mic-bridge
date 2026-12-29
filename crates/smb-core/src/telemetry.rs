//! Read-only transmitter telemetry (battery, charging, mute, recording).
//!
//! Telemetry is deliberately kept apart from
//! [`crate::identity::TxObservation`]: it never takes part in identity
//! resolution or button attribution, so a wrong or missing telemetry value
//! can never change which transmitter an action is attributed to.

use crate::identity::TxSlot;

/// Smallest raw battery gauge value a receiver reports.
pub const BATTERY_GAUGE_RAW_MIN: u8 = 1;
/// Largest raw battery gauge value a receiver reports.
pub const BATTERY_GAUGE_RAW_MAX: u8 = 7;

/// Telemetry of one transmitter slot, as decoded from a passive status push.
///
/// Every field is a value the receiver reported. Nothing is derived, and
/// fields whose meaning was only inferred from a reference decoder are marked
/// as unverified in their documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TxTelemetry {
    /// Slot the telemetry belongs to.
    pub slot: TxSlot,
    /// Raw 3-bit battery gauge (`1..=7`) exactly as reported, or `None` when
    /// the receiver reported zero.
    ///
    /// The scale is **inverted and unverified on hardware**: per the protocol
    /// notes a larger value appears to mean a more depleted battery. It is
    /// not a percentage and must not be shown as "n of 7 remaining".
    pub battery_gauge_raw: Option<u8>,
    /// Charging flag reported by the receiver.
    pub charging: bool,
    /// Mute flag as interpreted by the reference decoder. Unverified: the bit
    /// is not in the protocol table.
    pub muted: bool,
    /// Internal-recording flag as interpreted by the reference decoder.
    /// Unverified: the bit is not in the protocol table.
    pub recording: bool,
    /// Noise cancelling enabled for this transmitter.
    pub noise_cancelling: bool,
    /// Transmitter gain in dB.
    pub gain_db: i8,
}

impl TxTelemetry {
    /// Whether a battery gauge value was reported at all.
    pub const fn has_battery(&self) -> bool {
        self.battery_gauge_raw.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_reports_whether_a_battery_value_exists() {
        let mut telemetry = TxTelemetry {
            slot: TxSlot::Tx1,
            battery_gauge_raw: Some(3),
            charging: true,
            muted: false,
            recording: false,
            noise_cancelling: true,
            gain_db: -6,
        };
        assert!(telemetry.has_battery());
        telemetry.battery_gauge_raw = None;
        assert!(!telemetry.has_battery());
        assert_eq!((BATTERY_GAUGE_RAW_MIN, BATTERY_GAUGE_RAW_MAX), (1, 7));
    }
}
