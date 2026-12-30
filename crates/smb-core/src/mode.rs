//! Per-transmitter button mode, audio routing telemetry and the AI mode gate.
//!
//! Two concepts are kept strictly separate here:
//!
//! * [`TxMode`] is a **PC-side button interpretation setting** for one
//!   physical transmitter. It never changes anything on the DJI device.
//! * [`AudioRoutingStatus`] is **telemetry** describing how the receiver is
//!   currently routing audio (mono mix, stereo tracking, safety track). It is
//!   never used as a proxy for button mode, and the mode gate does not read it.
//!
//! All AI actions pass through [`ModeGate`], which only allows a transmitter
//! in verified Skydive mode with all required capabilities verified while the
//! master switch is enabled.

use std::fmt;

use crate::capabilities::{Capability, CapabilityMatrix};
use crate::identity::{TxAttribution, TxId};

/// Per-transmitter button interpretation mode (stored on the PC only).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum TxMode {
    /// Off. The transmitter generates no AI operation events; its audio,
    /// native button effects and USB behaviour are left completely alone.
    /// This is what a press that can't be attributed is treated as; a
    /// transmitter that is attributed is on unless the user switched it off
    /// (see `AppConfig::tx_mode`).
    #[default]
    Normal,
    /// Verified lower-link-button gestures from this transmitter may operate
    /// Skydive (subject to [`ModeGate`]).
    Skydive,
}

impl fmt::Display for TxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Normal => f.write_str("Normal"),
            Self::Skydive => f.write_str("Skydive"),
        }
    }
}

/// Audio routing status reported by the receiver (telemetry only).
///
/// This is deliberately independent from [`TxMode`]: a transmitter in Skydive
/// mode may still be mono-mixed by the receiver and a transmitter in Normal
/// mode may still be on an independent stereo channel. The application must
/// show the real status and must never claim audio separation it cannot
/// confirm. The default is [`AudioRoutingStatus::Unverified`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum AudioRoutingStatus {
    /// The receiver mono-mixes the transmitter audio. Both transmitters share
    /// the same audio stream.
    MonoMixed,
    /// Stereo tracking mode is reported: channels are sent independently.
    StereoIndependent,
    /// Safety track mode is reported: the backup track is mixed in.
    SafetyTrackMixed,
    /// The routing has not been observed (fail closed; do not claim anything).
    #[default]
    Unverified,
}

impl AudioRoutingStatus {
    /// Short Japanese-friendly label used by the tray UI and diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::MonoMixed => "mixed",
            Self::StereoIndependent => "independent channels available",
            Self::SafetyTrackMixed => "safety track mixed",
            Self::Unverified => "separation unverified",
        }
    }

    /// True only when a separation is both reported and verified.
    pub const fn claims_separation(self) -> bool {
        matches!(self, Self::StereoIndependent)
    }
}

impl fmt::Display for AudioRoutingStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Why the mode gate refused an AI action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateDenial {
    /// The user's master switch is off.
    MasterDisabled,
    /// The transmitter could not be positively attributed (ambiguous or
    /// unknown); it must be treated as Normal mode.
    AttributionNotVerified,
    /// The transmitter is configured for Normal mode.
    ModeIsNormal,
    /// A capability required for this action is not verified.
    CapabilityNotVerified(Capability),
}

impl fmt::Display for GateDenial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MasterDisabled => f.write_str("master switch is disabled"),
            Self::AttributionNotVerified => f.write_str("transmitter attribution is not verified"),
            Self::ModeIsNormal => f.write_str("transmitter is in Normal mode"),
            Self::CapabilityNotVerified(capability) => {
                write!(f, "capability {capability} is not verified")
            }
        }
    }
}

/// Result of evaluating the AI mode gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    /// The action may be performed for this verified transmitter.
    Allowed {
        /// The verified transmitter identity.
        tx_id: TxId,
    },
    /// The action is refused; the denial explains which condition failed.
    Denied(GateDenial),
}

impl GateDecision {
    /// True only for [`GateDecision::Allowed`].
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed { .. })
    }
}

/// Master switch plus the fail-closed mode gate for AI operations.
///
/// [`ModeGate::evaluate`] allows an action only when all of the following
/// hold, checked in this order:
/// 1. the master switch is enabled,
/// 2. the attribution is [`TxAttribution::Verified`],
/// 3. the transmitter's mode is [`TxMode::Skydive`],
/// 4. every required capability is [`crate::capabilities::SupportState::Verified`].
///
/// Audio routing status is intentionally not an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModeGate {
    master_enabled: bool,
}

impl ModeGate {
    /// Create a gate with the given master switch state. The default is off.
    pub const fn new(master_enabled: bool) -> Self {
        Self { master_enabled }
    }

    /// Update the master switch.
    pub const fn set_master_enabled(&mut self, enabled: bool) {
        self.master_enabled = enabled;
    }

    /// Whether the master switch is currently enabled.
    pub const fn is_master_enabled(&self) -> bool {
        self.master_enabled
    }

    /// Evaluate whether an AI action may run for this attribution.
    pub fn evaluate(
        &self,
        attribution: &TxAttribution,
        mode: TxMode,
        capabilities: &CapabilityMatrix,
        required: &[Capability],
    ) -> GateDecision {
        if !self.master_enabled {
            return GateDecision::Denied(GateDenial::MasterDisabled);
        }
        let TxAttribution::Verified { tx_id, .. } = attribution else {
            return GateDecision::Denied(GateDenial::AttributionNotVerified);
        };
        if mode != TxMode::Skydive {
            return GateDecision::Denied(GateDenial::ModeIsNormal);
        }
        for &capability in required {
            if !capabilities.is_verified(capability) {
                return GateDecision::Denied(GateDenial::CapabilityNotVerified(capability));
            }
        }
        GateDecision::Allowed {
            tx_id: tx_id.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verified() -> TxAttribution {
        TxAttribution::Verified {
            tx_id: TxId::HardwareSerial("TXA00000000001".to_string()),
            reason: "test".to_string(),
        }
    }

    #[test]
    fn defaults_are_fail_closed() {
        assert_eq!(TxMode::default(), TxMode::Normal);
        assert_eq!(
            AudioRoutingStatus::default(),
            AudioRoutingStatus::Unverified
        );
        assert!(!ModeGate::default().is_master_enabled());
        assert!(!AudioRoutingStatus::Unverified.claims_separation());
        assert!(!AudioRoutingStatus::MonoMixed.claims_separation());
        assert!(!AudioRoutingStatus::SafetyTrackMixed.claims_separation());
        assert!(AudioRoutingStatus::StereoIndependent.claims_separation());
    }

    #[test]
    fn gate_allows_only_verified_skydive_with_capabilities_and_master_on() {
        let gate = ModeGate::new(true);
        let caps = CapabilityMatrix::all_verified();
        let required = [Capability::PerTxAttribution, Capability::LowerShortPress];
        assert_eq!(
            gate.evaluate(&verified(), TxMode::Skydive, &caps, &required),
            GateDecision::Allowed {
                tx_id: TxId::HardwareSerial("TXA00000000001".to_string())
            }
        );
    }

    #[test]
    fn gate_denies_master_off() {
        let gate = ModeGate::new(false);
        let decision = gate.evaluate(
            &verified(),
            TxMode::Skydive,
            &CapabilityMatrix::all_verified(),
            &[Capability::LowerShortPress],
        );
        assert_eq!(decision, GateDecision::Denied(GateDenial::MasterDisabled));
    }

    #[test]
    fn gate_denies_unverified_attribution() {
        let gate = ModeGate::new(true);
        let caps = CapabilityMatrix::all_verified();
        for attribution in [
            TxAttribution::Ambiguous {
                reason: "missing serial".to_string(),
            },
            TxAttribution::Unknown {
                reason: "no data".to_string(),
            },
        ] {
            assert_eq!(
                gate.evaluate(
                    &attribution,
                    TxMode::Skydive,
                    &caps,
                    &[Capability::LowerShortPress]
                ),
                GateDecision::Denied(GateDenial::AttributionNotVerified)
            );
        }
    }

    #[test]
    fn gate_denies_normal_mode() {
        let gate = ModeGate::new(true);
        let decision = gate.evaluate(
            &verified(),
            TxMode::Normal,
            &CapabilityMatrix::all_verified(),
            &[Capability::LowerShortPress],
        );
        assert_eq!(decision, GateDecision::Denied(GateDenial::ModeIsNormal));
    }

    #[test]
    fn gate_denies_unverified_and_unsupported_capabilities() {
        let gate = ModeGate::new(true);
        for state in [
            crate::capabilities::SupportState::Unverified,
            crate::capabilities::SupportState::Unsupported,
        ] {
            let caps = CapabilityMatrix::all_verified().with(Capability::LowerShortPress, state);
            let decision = gate.evaluate(
                &verified(),
                TxMode::Skydive,
                &caps,
                &[Capability::PerTxAttribution, Capability::LowerShortPress],
            );
            assert_eq!(
                decision,
                GateDecision::Denied(GateDenial::CapabilityNotVerified(
                    Capability::LowerShortPress
                ))
            );
        }
    }

    #[test]
    fn gate_does_not_depend_on_audio_routing_status() {
        // AudioRoutingStatus is not an input to the gate at all: for every
        // routing status the decision is identical.
        let gate = ModeGate::new(true);
        let caps = CapabilityMatrix::all_verified();
        let decision = gate.evaluate(
            &verified(),
            TxMode::Skydive,
            &caps,
            &[Capability::LowerShortPress],
        );
        for audio in [
            AudioRoutingStatus::MonoMixed,
            AudioRoutingStatus::StereoIndependent,
            AudioRoutingStatus::SafetyTrackMixed,
            AudioRoutingStatus::Unverified,
        ] {
            let _ = audio; // compile-time proof: evaluate() takes no audio status.
            assert!(decision.is_allowed());
        }
    }

    #[test]
    fn gate_display_messages_are_stable() {
        assert_eq!(
            GateDenial::MasterDisabled.to_string(),
            "master switch is disabled"
        );
        assert_eq!(
            GateDenial::AttributionNotVerified.to_string(),
            "transmitter attribution is not verified"
        );
        assert_eq!(
            GateDenial::ModeIsNormal.to_string(),
            "transmitter is in Normal mode"
        );
        assert_eq!(
            GateDenial::CapabilityNotVerified(Capability::LowerDoublePress).to_string(),
            "capability lower_double_press is not verified"
        );
        assert_eq!(TxMode::Normal.to_string(), "Normal");
        assert_eq!(AudioRoutingStatus::MonoMixed.to_string(), "mixed");
    }
}
