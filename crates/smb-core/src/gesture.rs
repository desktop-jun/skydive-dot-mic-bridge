//! Lower-link-button gesture recognition.
//!
//! Safety rules implemented here:
//!
//! * [`ButtonKind::UpperPowerRec`], [`ButtonKind::Unknown`] and
//!   [`RawButtonAction::LongPress`] can **never** emit an AI action.
//! * Only events with a verified transmitter attribution can emit an action.
//!   (The mode gate — master switch, Skydive mode and verified capabilities —
//!   must be applied by the caller before feeding an event; see
//!   [`crate::mode::ModeGate`].)
//! * When double press is supported, the first press never pre-fires a single
//!   press. The single press fires only when the window elapses; a second press
//!   inside the window fires [`AiAction::StopSkydiveTask`] only.
//! * When double press is not verified, only the short press is emitted
//!   (unverified gestures are suppressed).
//! * Pending gestures are cancelled immediately on receiver unplug, transmitter
//!   disconnect, sleep resume and mode changes.

use std::collections::BTreeMap;

use crate::event::{ButtonKind, NormalizedButtonEvent, RawButtonAction};
use crate::identity::{TxAttribution, TxId};

/// Default double-press window in milliseconds.
pub const DEFAULT_DOUBLE_PRESS_WINDOW_MS: u16 = 350;
/// Minimum configurable double-press window in milliseconds.
pub const MIN_DOUBLE_PRESS_WINDOW_MS: u16 = 150;
/// Maximum configurable double-press window in milliseconds.
pub const MAX_DOUBLE_PRESS_WINDOW_MS: u16 = 800;

/// Clamp a configured double-press window into the supported range
/// `150..=800` ms.
pub const fn clamp_double_press_window(window_ms: u16) -> u16 {
    if window_ms < MIN_DOUBLE_PRESS_WINDOW_MS {
        MIN_DOUBLE_PRESS_WINDOW_MS
    } else if window_ms > MAX_DOUBLE_PRESS_WINDOW_MS {
        MAX_DOUBLE_PRESS_WINDOW_MS
    } else {
        window_ms
    }
}

/// AI operations the bridge may request on Skydive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AiAction {
    /// Toggle Skydive listening (single verified lower-button press).
    ToggleSkydiveListening,
    /// Stop the currently running Skydive task (verified lower-button double
    /// press when double press is supported).
    StopSkydiveTask,
}

/// Which gesture produced an AI action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GestureSource {
    /// A single press whose double-press window elapsed.
    SinglePress,
    /// The second press inside the double-press window.
    DoublePress,
}

/// An AI action emitted by the gesture recognizer, bound to the verified
/// transmitter and receiver instance that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GestureOutput {
    /// The action to execute.
    pub action: AiAction,
    /// Verified transmitter that produced the gesture.
    pub tx_id: TxId,
    /// Receiver instance that reported the gesture.
    pub rx_instance_id: String,
    /// Gesture time in milliseconds (press time for double presses, window
    /// deadline for single presses).
    pub at_ms: u64,
    /// Which gesture produced this output.
    pub source: GestureSource,
}

/// Reason why pending gestures were cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CancelReason {
    /// The receiver instance was unplugged.
    RxUnplugged,
    /// The transmitter disconnected.
    TxDisconnected,
    /// The system resumed from sleep.
    SleepResume,
    /// The transmitter's mode changed.
    ModeChanged,
    /// The master switch was disabled.
    MasterDisabled,
    /// An event arrived whose transmitter attribution was not verified.
    AttributionLost,
    /// Double press became unsupported or unverified.
    DoublePressUnsupported,
    /// A required button capability became unverified or unsupported.
    CapabilityUnverified,
    /// The gesture configuration (for example the double-tap window) changed.
    ConfigurationChanged,
    /// The application is exiting.
    AppExit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingSingle {
    tx_id: TxId,
    rx_instance_id: String,
    deadline_ms: u64,
}

/// Double-press-capable gesture recognizer for the lower link button.
///
/// Time is supplied by the caller: every [`NormalizedButtonEvent`] carries its
/// own `timestamp_ms`, and [`GestureRecognizer::tick`] advances the clock so
/// that pending single presses can expire. All times are a monotonic
/// millisecond clock from the same source.
///
/// Default configuration: 350 ms window, double press **not** supported until
/// the caller confirms the capability.
#[derive(Debug, Clone)]
pub struct GestureRecognizer {
    window_ms: u16,
    double_press_supported: bool,
    pending: BTreeMap<(String, TxId), PendingSingle>,
    suppressed_until: BTreeMap<(String, TxId), u64>,
    last_cancel_reason: Option<CancelReason>,
}

impl Default for GestureRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl GestureRecognizer {
    /// Create a recognizer with the default 350 ms window and double press
    /// disabled (unverified gestures are suppressed, short press only).
    pub fn new() -> Self {
        Self::with_window_ms(DEFAULT_DOUBLE_PRESS_WINDOW_MS)
    }

    /// Create a recognizer with a clamped window (`150..=800` ms) and double
    /// press disabled until [`Self::set_double_press_supported`] is called.
    pub fn with_window_ms(window_ms: u16) -> Self {
        Self {
            window_ms: clamp_double_press_window(window_ms),
            double_press_supported: false,
            pending: BTreeMap::new(),
            suppressed_until: BTreeMap::new(),
            last_cancel_reason: None,
        }
    }

    /// Configured double-press window in milliseconds (`150..=800`).
    pub fn window_ms(&self) -> u16 {
        self.window_ms
    }

    /// Whether double press is currently enabled.
    pub fn double_press_supported(&self) -> bool {
        self.double_press_supported
    }

    /// Enable or disable double-press recognition.
    ///
    /// Disabling double press cancels every pending single-press gesture
    /// (returned count) so that a gesture recognised under a capability that
    /// is no longer verified cannot fire later. Re-enabling never restores
    /// cancelled gestures.
    pub fn set_double_press_supported(&mut self, supported: bool) -> usize {
        if self.double_press_supported == supported {
            return 0;
        }
        self.double_press_supported = supported;
        if supported {
            0
        } else {
            let cancelled = self.pending.len();
            self.pending.clear();
            self.suppressed_until.clear();
            if cancelled > 0 {
                self.last_cancel_reason = Some(CancelReason::DoublePressUnsupported);
            }
            cancelled
        }
    }

    /// Number of pending single-press gestures waiting for the window.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Reason recorded by the most recent non-empty cancellation.
    pub fn last_cancel_reason(&self) -> Option<CancelReason> {
        self.last_cancel_reason
    }

    /// Advance time to `now_ms` and return AI outputs for every pending single
    /// press whose window has elapsed (`deadline <= now_ms`).
    pub fn tick(&mut self, now_ms: u64) -> Vec<GestureOutput> {
        self.expire(now_ms, true)
    }

    /// Feed one normalized button event and return any AI outputs it fires.
    ///
    /// The caller must already have verified that the event is allowed by the
    /// mode gate (master switch enabled, transmitter in Skydive mode, required
    /// capabilities verified). Events with an unverified attribution never
    /// fire and cancel pending gestures for the same receiver instance.
    pub fn handle_event(&mut self, event: &NormalizedButtonEvent) -> Vec<GestureOutput> {
        let now = event.timestamp_ms;
        // A pending single press whose deadline is strictly before this event
        // fires first; an event exactly at the deadline is still inside the
        // window (see `tick` for closing the window by time).
        let mut out = self.expire(now, false);

        if event.button != ButtonKind::LowerLink {
            // Upper power/record and unknown buttons never trigger AI actions.
            return out;
        }

        let TxAttribution::Verified { tx_id, .. } = &event.attribution else {
            // Fail closed: an event we cannot attribute never fires, and it
            // cancels any pending gesture on the receiver instance.
            let cancelled = self.remove_rx(&event.rx_instance_id);
            if cancelled > 0 {
                self.last_cancel_reason = Some(CancelReason::AttributionLost);
            }
            return out;
        };
        let tx_id = tx_id.clone();
        let key = (event.rx_instance_id.clone(), tx_id.clone());

        match event.action {
            RawButtonAction::Release => return out,
            RawButtonAction::LongPress => {
                // Lower long press is native pairing. Never an AI action; it
                // also cancels a pending single press for the same key.
                self.pending.remove(&key);
                self.suppressed_until.remove(&key);
                return out;
            }
            RawButtonAction::Press | RawButtonAction::ShortPress => {}
        }

        if !self.double_press_supported {
            // Double press is not verified: short press only, fire immediately.
            out.push(GestureOutput {
                action: AiAction::ToggleSkydiveListening,
                tx_id,
                rx_instance_id: event.rx_instance_id.clone(),
                at_ms: now,
                source: GestureSource::SinglePress,
            });
            return out;
        }

        if self.pending.remove(&key).is_some() {
            // Second press inside the window: stop the running Skydive task
            // only. The single press is never emitted for this pair.
            out.push(GestureOutput {
                action: AiAction::StopSkydiveTask,
                tx_id,
                rx_instance_id: event.rx_instance_id.clone(),
                at_ms: now,
                source: GestureSource::DoublePress,
            });
            // Swallow trailing presses (e.g. a bounce or a third press) for
            // one window so they cannot start an unintended single press.
            self.suppressed_until
                .insert(key, now.saturating_add(u64::from(self.window_ms)));
            return out;
        }

        if let Some(until) = self.suppressed_until.get(&key) {
            if now < *until {
                return out;
            }
        }
        self.suppressed_until.remove(&key);

        // First press: wait for the window; never pre-fire the single press.
        self.pending.insert(
            key,
            PendingSingle {
                tx_id,
                rx_instance_id: event.rx_instance_id.clone(),
                deadline_ms: now.saturating_add(u64::from(self.window_ms)),
            },
        );
        out
    }

    /// Advance time to just before an event at `now_ms` without feeding the
    /// event itself. Pending single presses whose window deadline is strictly
    /// earlier than `now_ms` fire; a deadline exactly at `now_ms` is still
    /// inside the window. This is used for events that the mode gate refused
    /// and that therefore must neither arm a pending gesture nor cancel one
    /// (for example a lower-link press for a transmitter in Normal mode).
    pub fn expire_before(&mut self, now_ms: u64) -> Vec<GestureOutput> {
        self.expire(now_ms, false)
    }

    /// Cancel every pending gesture and suppression timer.
    pub fn cancel_all(&mut self, reason: CancelReason) -> usize {
        let cancelled = self.pending.len();
        self.pending.clear();
        self.suppressed_until.clear();
        if cancelled > 0 {
            self.last_cancel_reason = Some(reason);
        }
        cancelled
    }

    /// Cancel pending gestures for a receiver instance that was unplugged.
    pub fn on_rx_unplugged(&mut self, rx_instance_id: &str) -> usize {
        let cancelled = self.remove_rx(rx_instance_id);
        if cancelled > 0 {
            self.last_cancel_reason = Some(CancelReason::RxUnplugged);
        }
        cancelled
    }

    /// Cancel pending gestures for a transmitter that disconnected.
    pub fn on_tx_disconnected(&mut self, tx_id: &TxId) -> usize {
        let cancelled = self.remove_tx(tx_id);
        if cancelled > 0 {
            self.last_cancel_reason = Some(CancelReason::TxDisconnected);
        }
        cancelled
    }

    /// Cancel pending gestures because the system resumed from sleep.
    pub fn on_sleep_resume(&mut self) -> usize {
        self.cancel_all(CancelReason::SleepResume)
    }

    /// Cancel pending gestures for a transmitter whose mode changed.
    pub fn on_mode_changed(&mut self, tx_id: &TxId) -> usize {
        let cancelled = self.remove_tx(tx_id);
        if cancelled > 0 {
            self.last_cancel_reason = Some(CancelReason::ModeChanged);
        }
        cancelled
    }

    fn remove_rx(&mut self, rx_instance_id: &str) -> usize {
        let before = self.pending.len();
        self.pending.retain(|(rx, _), _| rx != rx_instance_id);
        self.suppressed_until
            .retain(|(rx, _), _| rx != rx_instance_id);
        before - self.pending.len()
    }

    fn remove_tx(&mut self, tx_id: &TxId) -> usize {
        let before = self.pending.len();
        self.pending.retain(|(_, tx), _| tx != tx_id);
        self.suppressed_until.retain(|(_, tx), _| tx != tx_id);
        before - self.pending.len()
    }

    fn expire(&mut self, now_ms: u64, inclusive: bool) -> Vec<GestureOutput> {
        let mut due: Vec<(u64, (String, TxId))> = self
            .pending
            .iter()
            .filter(|(_, pending)| {
                if inclusive {
                    pending.deadline_ms <= now_ms
                } else {
                    pending.deadline_ms < now_ms
                }
            })
            .map(|(key, pending)| (pending.deadline_ms, key.clone()))
            .collect();
        due.sort();
        let mut out = Vec::with_capacity(due.len());
        for (deadline_ms, key) in due {
            if let Some(pending) = self.pending.remove(&key) {
                out.push(GestureOutput {
                    action: AiAction::ToggleSkydiveListening,
                    tx_id: pending.tx_id,
                    rx_instance_id: pending.rx_instance_id,
                    at_ms: deadline_ms,
                    source: GestureSource::SinglePress,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::EventEvidence;

    const SERIAL_A: &str = "TXA00000000001";
    const SERIAL_B: &str = "TXB00000000002";

    fn tx_a() -> TxId {
        TxId::HardwareSerial(SERIAL_A.to_string())
    }

    fn tx_b() -> TxId {
        TxId::HardwareSerial(SERIAL_B.to_string())
    }

    fn event(
        rx: &str,
        tx: &TxId,
        button: ButtonKind,
        action: RawButtonAction,
        timestamp_ms: u64,
    ) -> NormalizedButtonEvent {
        NormalizedButtonEvent {
            rx_instance_id: rx.to_string(),
            attribution: TxAttribution::Verified {
                tx_id: tx.clone(),
                reason: "test".to_string(),
            },
            button,
            action,
            timestamp_ms,
            evidence: EventEvidence::Mock,
        }
    }

    fn lower(tx: &TxId, action: RawButtonAction, timestamp_ms: u64) -> NormalizedButtonEvent {
        event("rx1", tx, ButtonKind::LowerLink, action, timestamp_ms)
    }

    #[test]
    fn default_window_is_350ms_and_clamped() {
        let recognizer = GestureRecognizer::new();
        assert_eq!(recognizer.window_ms(), 350);
        assert_eq!(DEFAULT_DOUBLE_PRESS_WINDOW_MS, 350);
        assert!(!recognizer.double_press_supported());
        assert_eq!(GestureRecognizer::with_window_ms(10).window_ms(), 150);
        assert_eq!(GestureRecognizer::with_window_ms(150).window_ms(), 150);
        assert_eq!(GestureRecognizer::with_window_ms(800).window_ms(), 800);
        assert_eq!(GestureRecognizer::with_window_ms(5000).window_ms(), 800);
        assert_eq!(clamp_double_press_window(351), 351);
    }

    #[test]
    fn double_unsupported_fires_single_press_immediately() {
        let mut recognizer = GestureRecognizer::new();
        let out = recognizer.handle_event(&lower(&tx_a(), RawButtonAction::ShortPress, 1000));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::ToggleSkydiveListening);
        assert_eq!(out[0].source, GestureSource::SinglePress);
        assert_eq!(out[0].tx_id, tx_a());
        assert_eq!(out[0].at_ms, 1000);
        assert_eq!(recognizer.pending_count(), 0);
        // Press edge is treated the same way.
        let out = recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1100));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::ToggleSkydiveListening);
    }

    #[test]
    fn double_supported_waits_for_window_then_fires_single() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        // First press: no pre-fire.
        assert!(recognizer
            .handle_event(&lower(&tx_a(), RawButtonAction::ShortPress, 1000))
            .is_empty());
        assert_eq!(recognizer.pending_count(), 1);
        // Before the deadline: still nothing.
        assert!(recognizer.tick(1349).is_empty());
        assert_eq!(recognizer.pending_count(), 1);
        // At the deadline the pending single fires.
        let out = recognizer.tick(1350);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::ToggleSkydiveListening);
        assert_eq!(out[0].at_ms, 1350);
        assert_eq!(out[0].source, GestureSource::SinglePress);
        assert_eq!(recognizer.pending_count(), 0);
        // Expiry does not repeat.
        assert!(recognizer.tick(5000).is_empty());
    }

    #[test]
    fn second_press_inside_window_fires_only_stop_task() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        assert!(recognizer
            .handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000))
            .is_empty());
        let out = recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1200));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::StopSkydiveTask);
        assert_eq!(out[0].source, GestureSource::DoublePress);
        assert_eq!(out[0].at_ms, 1200);
        assert_eq!(recognizer.pending_count(), 0);
        // The single press is never emitted later.
        assert!(recognizer.tick(2000).is_empty());
    }

    #[test]
    fn second_press_exactly_at_deadline_counts_as_double_until_tick_closes_window() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        assert!(recognizer
            .handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000))
            .is_empty());
        // Without an interim tick, an event at exactly t=1350 is still inside
        // the inclusive window.
        let out = recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1350));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::StopSkydiveTask);
    }

    #[test]
    fn press_after_window_fires_single_and_starts_new_pending() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        assert!(recognizer
            .handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000))
            .is_empty());
        // Deadline is 1350; event at 1400 closes the first gesture first.
        let out = recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1400));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::ToggleSkydiveListening);
        assert_eq!(out[0].at_ms, 1350);
        assert_eq!(recognizer.pending_count(), 1);
        assert!(recognizer.tick(1749).is_empty());
        let out = recognizer.tick(1750);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::ToggleSkydiveListening);
    }

    #[test]
    fn trailing_press_after_double_is_suppressed_for_one_window() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000));
        let out = recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1100));
        assert_eq!(out[0].action, AiAction::StopSkydiveTask);
        // Trailing press at 1200 (suppression until 1450) is swallowed.
        assert!(recognizer
            .handle_event(&lower(&tx_a(), RawButtonAction::Press, 1200))
            .is_empty());
        assert_eq!(recognizer.pending_count(), 0);
        assert!(recognizer.tick(2000).is_empty());
        // After the suppression expires a new press starts a normal gesture.
        assert!(recognizer
            .handle_event(&lower(&tx_a(), RawButtonAction::Press, 1500))
            .is_empty());
        assert_eq!(recognizer.pending_count(), 1);
        assert_eq!(
            recognizer.tick(1850)[0].action,
            AiAction::ToggleSkydiveListening
        );
    }

    #[test]
    fn upper_unknown_and_long_press_never_fire() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        let actions = [
            RawButtonAction::Press,
            RawButtonAction::Release,
            RawButtonAction::ShortPress,
            RawButtonAction::LongPress,
        ];
        let mut t = 1000;
        for button in [ButtonKind::UpperPowerRec, ButtonKind::Unknown] {
            for action in actions {
                let out = recognizer.handle_event(&event("rx1", &tx_a(), button, action, t));
                assert!(out.is_empty(), "{button:?}/{action:?} must never fire");
                assert!(recognizer.tick(t + 1000).is_empty());
                t += 2000;
            }
        }
        for action in [RawButtonAction::LongPress, RawButtonAction::Release] {
            let out = recognizer.handle_event(&lower(&tx_a(), action, t));
            assert!(out.is_empty(), "lower {action:?} must never fire");
            assert!(recognizer.tick(t + 1000).is_empty());
            t += 2000;
        }
        assert_eq!(recognizer.pending_count(), 0);
    }

    #[test]
    fn upper_press_inside_window_does_not_count_as_double() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000));
        let out = recognizer.handle_event(&event(
            "rx1",
            &tx_a(),
            ButtonKind::UpperPowerRec,
            RawButtonAction::Press,
            1100,
        ));
        assert!(out.is_empty());
        assert_eq!(recognizer.pending_count(), 1);
        let out = recognizer.tick(1350);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::ToggleSkydiveListening);
    }

    #[test]
    fn lower_long_press_cancels_pending_single() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000));
        assert!(recognizer
            .handle_event(&lower(&tx_a(), RawButtonAction::LongPress, 1100))
            .is_empty());
        assert_eq!(recognizer.pending_count(), 0);
        assert!(recognizer.tick(5000).is_empty());
    }

    #[test]
    fn unverified_attribution_never_fires_and_cancels_pending() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000));
        for attribution in [
            TxAttribution::Ambiguous {
                reason: "missing serial".to_string(),
            },
            TxAttribution::Unknown {
                reason: "no observation".to_string(),
            },
        ] {
            let mut ambiguous = lower(&tx_a(), RawButtonAction::Press, 1100);
            ambiguous.attribution = attribution;
            assert!(recognizer.handle_event(&ambiguous).is_empty());
            assert_eq!(recognizer.pending_count(), 0);
            assert_eq!(
                recognizer.last_cancel_reason(),
                Some(CancelReason::AttributionLost)
            );
            assert!(recognizer.tick(5000).is_empty());
            // Re-arm for the next iteration.
            recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 6000));
        }
    }

    #[test]
    fn disabling_double_press_cancels_pending() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000));
        assert_eq!(recognizer.set_double_press_supported(false), 1);
        assert_eq!(recognizer.pending_count(), 0);
        assert_eq!(
            recognizer.last_cancel_reason(),
            Some(CancelReason::DoublePressUnsupported)
        );
        assert!(recognizer.tick(5000).is_empty());
        // Short press only afterwards.
        let out = recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 6000));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::ToggleSkydiveListening);
    }

    #[test]
    fn pending_is_cancelled_on_rx_unplug_tx_disconnect_sleep_and_mode_change() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);

        // RX unplug.
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000));
        assert_eq!(recognizer.on_rx_unplugged("rx1"), 1);
        assert_eq!(recognizer.pending_count(), 0);
        assert_eq!(
            recognizer.last_cancel_reason(),
            Some(CancelReason::RxUnplugged)
        );
        assert!(recognizer.tick(5000).is_empty());

        // TX disconnect.
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 6000));
        assert_eq!(recognizer.on_tx_disconnected(&tx_a()), 1);
        assert_eq!(recognizer.pending_count(), 0);
        assert_eq!(
            recognizer.last_cancel_reason(),
            Some(CancelReason::TxDisconnected)
        );
        assert!(recognizer.tick(10000).is_empty());

        // Sleep resume.
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 11000));
        assert_eq!(recognizer.on_sleep_resume(), 1);
        assert_eq!(
            recognizer.last_cancel_reason(),
            Some(CancelReason::SleepResume)
        );
        assert!(recognizer.tick(15000).is_empty());

        // Mode switch.
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 16000));
        assert_eq!(recognizer.on_mode_changed(&tx_a()), 1);
        assert_eq!(recognizer.pending_count(), 0);
        assert_eq!(
            recognizer.last_cancel_reason(),
            Some(CancelReason::ModeChanged)
        );
        assert!(recognizer.tick(20000).is_empty());

        // cancel_all reports and clears everything.
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 21000));
        assert_eq!(recognizer.cancel_all(CancelReason::MasterDisabled), 1);
        assert!(recognizer.tick(25000).is_empty());
    }

    #[test]
    fn cancellation_is_scoped_to_the_matching_rx_or_tx() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000));
        recognizer.handle_event(&event(
            "rx2",
            &tx_b(),
            ButtonKind::LowerLink,
            RawButtonAction::Press,
            1000,
        ));
        assert_eq!(recognizer.pending_count(), 2);
        // Unplugging rx1 leaves rx2's pending gesture intact.
        assert_eq!(recognizer.on_rx_unplugged("rx1"), 1);
        assert_eq!(recognizer.pending_count(), 1);
        assert!(recognizer.tick(1349).is_empty());
        let out = recognizer.tick(1350);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].tx_id, tx_b());
        assert_eq!(out[0].rx_instance_id, "rx2");
    }

    #[test]
    fn gestures_for_different_keys_are_independent() {
        let mut recognizer = GestureRecognizer::new();
        recognizer.set_double_press_supported(true);
        recognizer.handle_event(&lower(&tx_a(), RawButtonAction::Press, 1000));
        recognizer.handle_event(&lower(&tx_b(), RawButtonAction::Press, 1050));
        // Completing B's double press does not disturb A's pending single.
        let out = recognizer.handle_event(&lower(&tx_b(), RawButtonAction::Press, 1100));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].action, AiAction::StopSkydiveTask);
        assert_eq!(out[0].tx_id, tx_b());
        assert_eq!(recognizer.pending_count(), 1);
        let out = recognizer.tick(1350);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].tx_id, tx_a());
        assert_eq!(out[0].action, AiAction::ToggleSkydiveListening);
    }
}
