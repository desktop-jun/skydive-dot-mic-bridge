//! Three-valued capability tracking.
//!
//! The bridge must never treat an unverified receiver/transmitter behaviour as
//! if it were known. Every capability is therefore either explicitly verified
//! on real hardware, explicitly unsupported, or unverified (the default).

use std::fmt;

/// Support state of a single capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SupportState {
    /// Confirmed to work on the target hardware and firmware.
    Verified,
    /// Confirmed not to be available on the target hardware and firmware.
    Unsupported,
    /// Not (yet) confirmed either way. Fail closed: behaves like unsupported
    /// for AI-triggering decisions.
    #[default]
    Unverified,
}

impl SupportState {
    /// True only for [`SupportState::Verified`].
    pub const fn is_verified(self) -> bool {
        matches!(self, Self::Verified)
    }
}

impl fmt::Display for SupportState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Verified => f.write_str("verified"),
            Self::Unsupported => f.write_str("unsupported"),
            Self::Unverified => f.write_str("unverified"),
        }
    }
}

/// Capabilities the bridge needs to know about before it may act on a TX.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// The receiver reports a stable, unique transmitter identifier (hardware
    /// serial over DUML).
    TxUniqueId,
    /// Button or state events can be attributed to one specific transmitter
    /// when two transmitters are connected.
    PerTxAttribution,
    /// The lower link button short press can be observed reliably.
    LowerShortPress,
    /// The lower link button double press can be distinguished from a single
    /// press within the double-press window.
    LowerDoublePress,
    /// The lower link button long press can be observed reliably (it is native
    /// pairing and never triggers an AI action).
    LowerLongPress,
    /// Battery gauge / charging state is reported per transmitter.
    BatteryTelemetry,
    /// The receiver reports its audio routing mode (mono mix, stereo tracking,
    /// safety track). This is telemetry only and is never conflated with the
    /// per-TX button mode.
    AudioModeTelemetry,
}

impl Capability {
    /// All capabilities in declaration order.
    pub const ALL: [Self; 7] = [
        Self::TxUniqueId,
        Self::PerTxAttribution,
        Self::LowerShortPress,
        Self::LowerDoublePress,
        Self::LowerLongPress,
        Self::BatteryTelemetry,
        Self::AudioModeTelemetry,
    ];

    /// Short stable label used in diagnostics and UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::TxUniqueId => "tx_unique_id",
            Self::PerTxAttribution => "per_tx_attribution",
            Self::LowerShortPress => "lower_short_press",
            Self::LowerDoublePress => "lower_double_press",
            Self::LowerLongPress => "lower_long_press",
            Self::BatteryTelemetry => "battery_telemetry",
            Self::AudioModeTelemetry => "audio_mode_telemetry",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The full set of capability states for one receiver / firmware combination.
///
/// The default matrix is all [`SupportState::Unverified`] (fail closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CapabilityMatrix {
    /// Stable unique TX identifier (hardware serial).
    pub tx_unique_id: SupportState,
    /// Per-TX attribution of events when multiple TX are connected.
    pub per_tx_attribution: SupportState,
    /// Reliable lower link button short press.
    pub lower_short_press: SupportState,
    /// Reliable lower link button double press.
    pub lower_double_press: SupportState,
    /// Reliable lower link button long press.
    pub lower_long_press: SupportState,
    /// Per-TX battery telemetry.
    pub battery_telemetry: SupportState,
    /// Audio routing telemetry.
    pub audio_mode_telemetry: SupportState,
}

impl CapabilityMatrix {
    /// A matrix with every capability unverified.
    pub const fn new() -> Self {
        Self {
            tx_unique_id: SupportState::Unverified,
            per_tx_attribution: SupportState::Unverified,
            lower_short_press: SupportState::Unverified,
            lower_double_press: SupportState::Unverified,
            lower_long_press: SupportState::Unverified,
            battery_telemetry: SupportState::Unverified,
            audio_mode_telemetry: SupportState::Unverified,
        }
    }

    /// Alias for [`Self::new`]: every capability unverified.
    pub const fn all_unverified() -> Self {
        Self::new()
    }

    /// A matrix with every capability explicitly unsupported.
    pub const fn all_unsupported() -> Self {
        Self {
            tx_unique_id: SupportState::Unsupported,
            per_tx_attribution: SupportState::Unsupported,
            lower_short_press: SupportState::Unsupported,
            lower_double_press: SupportState::Unsupported,
            lower_long_press: SupportState::Unsupported,
            battery_telemetry: SupportState::Unsupported,
            audio_mode_telemetry: SupportState::Unsupported,
        }
    }

    /// A matrix with every capability verified. Intended for tests and for
    /// mock fixtures that model fully validated hardware.
    pub const fn all_verified() -> Self {
        Self {
            tx_unique_id: SupportState::Verified,
            per_tx_attribution: SupportState::Verified,
            lower_short_press: SupportState::Verified,
            lower_double_press: SupportState::Verified,
            lower_long_press: SupportState::Verified,
            battery_telemetry: SupportState::Verified,
            audio_mode_telemetry: SupportState::Verified,
        }
    }

    /// Read the state of one capability.
    pub const fn get(&self, capability: Capability) -> SupportState {
        match capability {
            Capability::TxUniqueId => self.tx_unique_id,
            Capability::PerTxAttribution => self.per_tx_attribution,
            Capability::LowerShortPress => self.lower_short_press,
            Capability::LowerDoublePress => self.lower_double_press,
            Capability::LowerLongPress => self.lower_long_press,
            Capability::BatteryTelemetry => self.battery_telemetry,
            Capability::AudioModeTelemetry => self.audio_mode_telemetry,
        }
    }

    /// Update the state of one capability.
    pub fn set(&mut self, capability: Capability, state: SupportState) {
        match capability {
            Capability::TxUniqueId => self.tx_unique_id = state,
            Capability::PerTxAttribution => self.per_tx_attribution = state,
            Capability::LowerShortPress => self.lower_short_press = state,
            Capability::LowerDoublePress => self.lower_double_press = state,
            Capability::LowerLongPress => self.lower_long_press = state,
            Capability::BatteryTelemetry => self.battery_telemetry = state,
            Capability::AudioModeTelemetry => self.audio_mode_telemetry = state,
        }
    }

    /// Builder-style variant of [`Self::set`].
    pub const fn with(mut self, capability: Capability, state: SupportState) -> Self {
        match capability {
            Capability::TxUniqueId => self.tx_unique_id = state,
            Capability::PerTxAttribution => self.per_tx_attribution = state,
            Capability::LowerShortPress => self.lower_short_press = state,
            Capability::LowerDoublePress => self.lower_double_press = state,
            Capability::LowerLongPress => self.lower_long_press = state,
            Capability::BatteryTelemetry => self.battery_telemetry = state,
            Capability::AudioModeTelemetry => self.audio_mode_telemetry = state,
        }
        self
    }

    /// True only when the capability is explicitly verified.
    pub const fn is_verified(&self, capability: Capability) -> bool {
        self.get(capability).is_verified()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_matrix_is_fail_closed() {
        let matrix = CapabilityMatrix::default();
        assert_eq!(matrix, CapabilityMatrix::new());
        for capability in Capability::ALL {
            assert_eq!(matrix.get(capability), SupportState::Unverified);
            assert!(!matrix.is_verified(capability));
        }
        assert_eq!(SupportState::default(), SupportState::Unverified);
    }

    #[test]
    fn set_and_get_every_capability() {
        let mut matrix = CapabilityMatrix::all_unverified();
        for capability in Capability::ALL {
            matrix.set(capability, SupportState::Verified);
            assert!(matrix.is_verified(capability));
            matrix.set(capability, SupportState::Unsupported);
            assert_eq!(matrix.get(capability), SupportState::Unsupported);
            assert!(!matrix.is_verified(capability));
        }
    }

    #[test]
    fn with_builder_covers_every_capability() {
        let matrix = CapabilityMatrix::all_unsupported()
            .with(Capability::LowerShortPress, SupportState::Verified)
            .with(Capability::LowerDoublePress, SupportState::Unsupported);
        assert!(matrix.is_verified(Capability::LowerShortPress));
        assert_eq!(
            matrix.get(Capability::LowerDoublePress),
            SupportState::Unsupported
        );
        assert_eq!(matrix.tx_unique_id, SupportState::Unsupported);
        assert_eq!(Capability::ALL.len(), 7);
    }

    #[test]
    fn verified_matrix_has_every_capability_verified() {
        let matrix = CapabilityMatrix::all_verified();
        for capability in Capability::ALL {
            assert!(matrix.is_verified(capability));
        }
        assert!(SupportState::Verified.is_verified());
        assert!(!SupportState::Unsupported.is_verified());
        assert!(!SupportState::Unverified.is_verified());
    }
}
