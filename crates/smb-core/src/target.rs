//! Extensible action target abstraction, Skydive state model and the
//! [`ListenGuard`] safety net.
//!
//! [`ActionTarget`] is deliberately not Skydive-specific: any application that
//! has an observable listening state and can be asked to start/stop listening
//! or stop a running task can implement it. Skydive's state model is provided
//! as [`SkydiveState`] and used by the bundled bridge engine.
//!
//! [`ListenGuard`] remembers whether **this application** started a listening
//! session. On receiver/TX disconnect, sleep resume, exit or mode changes it
//! attempts a safe stop only when the target confirms listening is on and the
//! session is app-owned. When the state is unknown it performs no operation at
//! all, and when a stop cannot be confirmed it emits a warning event.

use std::fmt;

use crate::identity::TxId;

/// Observed state of Skydive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkydiveState {
    /// Skydive is not running.
    NotRunning,
    /// Skydive is running and not listening.
    IdleNotListening,
    /// Skydive is listening.
    Listening,
    /// Skydive is executing a task. Task stop is a separate operation from
    /// stopping listening; whether listening is on in this state is not
    /// observable, so the guard treats it as unknown.
    TaskRunning,
    /// The state could not be observed. Callers must do nothing.
    Unknown,
}

impl SkydiveState {
    /// True only for [`SkydiveState::Unknown`].
    pub const fn is_unknown(self) -> bool {
        matches!(self, Self::Unknown)
    }

    /// Classify the listening operation for this state.
    ///
    /// `Listening` is on, `NotRunning` and `IdleNotListening` are off, and
    /// `TaskRunning`/`Unknown` are unknown (fail closed).
    pub const fn listening_state(self) -> ListeningState {
        match self {
            Self::Listening => ListeningState::On,
            Self::NotRunning | Self::IdleNotListening => ListeningState::Off,
            Self::TaskRunning | Self::Unknown => ListeningState::Unknown,
        }
    }

    /// True only for [`SkydiveState::TaskRunning`].
    pub const fn is_task_running(self) -> bool {
        matches!(self, Self::TaskRunning)
    }
}

impl fmt::Display for SkydiveState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => f.write_str("NotRunning"),
            Self::IdleNotListening => f.write_str("IdleNotListening"),
            Self::Listening => f.write_str("Listening"),
            Self::TaskRunning => f.write_str("TaskRunning"),
            Self::Unknown => f.write_str("Unknown"),
        }
    }
}

/// Whether an action target's listening operation is on, off, or cannot be
/// determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListeningState {
    /// Listening is confirmed on.
    On,
    /// Listening is confirmed off (target stopped or idle).
    Off,
    /// Listening cannot be determined; the guard must not operate the target.
    Unknown,
}

/// Result of an action requested from a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetResult {
    /// The target confirmed that the requested operation happened, by its own
    /// observable state.
    Confirmed,
    /// The request was issued but the target did not confirm it.
    Unconfirmed(String),
    /// The target refused the request or was unavailable; nothing was done.
    Rejected(String),
}

impl TargetResult {
    /// True only for [`TargetResult::Confirmed`].
    pub fn is_confirmed(&self) -> bool {
        matches!(self, Self::Confirmed)
    }
}

/// An application whose listening operation can be observed and controlled.
///
/// The trait is intentionally free of Skydive details. `SkydiveState` is one
/// possible `State`; another integration can plug in its own state type.
pub trait ActionTarget {
    /// Observable state type of this target.
    type State: Copy + PartialEq + Eq;

    /// Human-readable target name for warnings and diagnostics.
    fn name(&self) -> &str;

    /// Observe the current state. Must return the "unknown" state whenever the
    /// state cannot be observed.
    fn state(&self) -> Self::State;

    /// Classify the listening operation for `state`.
    fn listening_state(&self, state: Self::State) -> ListeningState;

    /// Whether a background task is currently running in `state`.
    ///
    /// The default is `false`; a target that can observe a running task
    /// should override it so that a task-stop action is only attempted when a
    /// task is actually running.
    fn is_task_running(&self, _state: Self::State) -> bool {
        false
    }

    /// Request that listening starts. Must only report
    /// [`TargetResult::Confirmed`] when the target's own state confirms it.
    fn start_listening(&mut self) -> TargetResult;

    /// Request that listening stops. Must only report
    /// [`TargetResult::Confirmed`] when the target's own state confirms it.
    fn stop_listening(&mut self) -> TargetResult;

    /// Request that the currently running task is stopped. This is a separate
    /// operation from stopping listening.
    fn stop_task(&mut self) -> TargetResult;

    /// Stop in response to an explicit lower-button press. Targets may
    /// handle a transition between listening and work when smart press is
    /// enabled and the same stop control is still present.
    /// Returns the state whose operation was attempted.
    fn stop_from_single_press(
        &mut self,
        state: Self::State,
        _smart: bool,
    ) -> (Self::State, TargetResult) {
        let result = if self.is_task_running(state) {
            self.stop_task()
        } else {
            self.stop_listening()
        };
        (state, result)
    }
}

/// What caused [`ListenGuard`] to act.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuardTrigger {
    /// A receiver instance disconnected / was unplugged.
    RxDisconnected,
    /// A transmitter disconnected.
    TxDisconnected,
    /// The system resumed from sleep.
    SystemResume,
    /// The application is exiting.
    AppExit,
    /// The master switch was disabled.
    MasterDisabled,
    /// A transmitter was switched to Normal mode.
    ModeChanged,
    /// Periodic reconciliation with the target's observed state.
    StateSync,
    /// An app-owned listening session reached the PC-side time limit.
    MaxDurationReached,
    /// The identity that started the session no longer applies (for example
    /// a receiver-scope session once individual transmitters are observed),
    /// so its button could no longer stop the session.
    AttributionChanged,
}

/// How long [`ListenGuard::check_max_duration`] waits before it looks at the
/// target again after an attempt that did not end the session (stop not
/// confirmed, or state unreadable). Prevents a retry on every worker tick.
pub const MAX_DURATION_RETRY_INTERVAL_MS: u64 = 30_000;

/// Outcome of a [`ListenGuard`] safety check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardEvent {
    /// An app-owned listening session was stopped and the target confirmed it.
    StopConfirmed {
        /// What caused the stop attempt.
        trigger: GuardTrigger,
        /// Target name.
        target: String,
    },
    /// An app-owned listening session could not be confirmed stopped. This is
    /// a warning: the user must be told, and no audio device or further
    /// operation may be touched automatically.
    StopUnconfirmed {
        /// What caused the stop attempt.
        trigger: GuardTrigger,
        /// Target name.
        target: String,
        /// Detail reported by the target.
        detail: String,
    },
    /// No operation was attempted. Contains the reason (state unknown, session
    /// not started by this app, target already not listening, or session
    /// cleared by state sync).
    NoOp {
        /// What caused the check.
        trigger: GuardTrigger,
        /// Human-readable reason.
        reason: String,
    },
}

impl GuardEvent {
    /// The trigger that produced this event.
    pub const fn trigger(&self) -> GuardTrigger {
        match self {
            Self::StopConfirmed { trigger, .. }
            | Self::StopUnconfirmed { trigger, .. }
            | Self::NoOp { trigger, .. } => *trigger,
        }
    }

    /// True for [`GuardEvent::StopUnconfirmed`], the warning event.
    pub const fn is_warning(&self) -> bool {
        matches!(self, Self::StopUnconfirmed { .. })
    }
}

/// Safety net that tracks listening sessions started by this application.
///
/// The guard only ever calls [`ActionTarget::stop_listening`]; it never starts
/// listening, stops tasks, switches audio devices or calls anything when the
/// target's listening state is unknown.
#[derive(Debug, Clone, Default)]
pub struct ListenGuard {
    owned_by: Option<TxId>,
    /// Caller-clock time at which the app-owned session started, if known.
    started_at_ms: Option<u64>,
    /// Earliest caller-clock time of the next time-limit check after an
    /// attempt that did not end the session.
    limit_retry_at_ms: Option<u64>,
    /// Whether the "state unreadable past the limit" notice was already sent
    /// for the current session.
    limit_unknown_reported: bool,
}

impl ListenGuard {
    /// Create a guard that owns no session.
    pub fn new() -> Self {
        Self::default()
    }

    /// The transmitter whose action started the app-owned listening session,
    /// if any.
    pub fn owned_by(&self) -> Option<&TxId> {
        self.owned_by.as_ref()
    }

    /// Whether an app-started listening session is being tracked.
    pub fn is_owned(&self) -> bool {
        self.owned_by.is_some()
    }

    /// Record that this application confirmed starting listening. The caller
    /// must only call this after the target reported [`TargetResult::Confirmed`].
    ///
    /// No start time is recorded, so the time limit of
    /// [`ListenGuard::check_max_duration`] does not apply to this session.
    /// Prefer [`ListenGuard::note_listening_started_at`].
    pub fn note_listening_started(&mut self, tx_id: TxId) {
        self.clear();
        self.owned_by = Some(tx_id);
    }

    /// Like [`ListenGuard::note_listening_started`], and also record the
    /// start time (`now_ms` on the caller's monotonic clock) so that the
    /// PC-side time limit can end the session.
    pub fn note_listening_started_at(&mut self, tx_id: TxId, now_ms: u64) {
        self.clear();
        self.owned_by = Some(tx_id);
        self.started_at_ms = Some(now_ms);
    }

    /// Record that a stop requested by this application was confirmed.
    pub fn note_listening_stopped(&mut self) {
        self.clear();
    }

    /// Start time of the app-owned session on the caller's clock, if a
    /// session is owned and its start time was recorded.
    pub fn owned_since_ms(&self) -> Option<u64> {
        self.owned_by.as_ref().and(self.started_at_ms)
    }

    /// Milliseconds the app-owned session has been running at `now_ms`.
    pub fn owned_elapsed_ms(&self, now_ms: u64) -> Option<u64> {
        self.owned_since_ms()
            .map(|started| now_ms.saturating_sub(started))
    }

    fn clear(&mut self) {
        self.owned_by = None;
        self.started_at_ms = None;
        self.limit_retry_at_ms = None;
        self.limit_unknown_reported = false;
    }

    /// Reconcile the guard with a listening state the caller already
    /// observed, without touching the target.
    ///
    /// If the guard owns a session and listening is confirmed off (for
    /// example the user stopped it in Skydive), ownership is cleared and a
    /// [`GuardEvent::NoOp`] with [`GuardTrigger::StateSync`] is returned.
    /// This keeps a later time-limit check from stopping a session the user
    /// started by hand after ending the app-owned one.
    pub fn sync_with_listening(&mut self, listening: ListeningState) -> Option<GuardEvent> {
        self.owned_by.as_ref()?;
        if listening == ListeningState::Off {
            self.clear();
            return Some(GuardEvent::NoOp {
                trigger: GuardTrigger::StateSync,
                reason: "target is no longer listening; cleared app-owned session".to_string(),
            });
        }
        None
    }

    /// Enforce the PC-side listening time limit.
    ///
    /// Returns `None` (without observing the target) while no session is
    /// owned, no start time is known, the limit is disabled, the limit has
    /// not been reached, or a previous attempt is still backing off.
    ///
    /// Once the limit is reached the target is observed once:
    ///
    /// * listening confirmed on: `stop_listening()` is attempted and the
    ///   outcome is reported as [`GuardEvent::StopConfirmed`] or the warning
    ///   [`GuardEvent::StopUnconfirmed`]; an unconfirmed stop is retried only
    ///   after [`MAX_DURATION_RETRY_INTERVAL_MS`];
    /// * listening confirmed off: ownership is cleared (`NoOp`);
    /// * a task is running (listening unobservable): nothing is done and
    ///   nothing is reported; the check is repeated after the retry interval;
    /// * state unknown: nothing is operated; one `NoOp` is reported for the
    ///   session so the user can be told, then the check keeps backing off.
    pub fn check_max_duration<T: ActionTarget>(
        &mut self,
        now_ms: u64,
        max_duration_ms: Option<u64>,
        target: &mut T,
    ) -> Option<GuardEvent> {
        let max_duration_ms = max_duration_ms?;
        let elapsed = self.owned_elapsed_ms(now_ms)?;
        if elapsed < max_duration_ms {
            return None;
        }
        if self
            .limit_retry_at_ms
            .is_some_and(|retry_at| now_ms < retry_at)
        {
            return None;
        }
        self.limit_retry_at_ms = Some(now_ms.saturating_add(MAX_DURATION_RETRY_INTERVAL_MS));

        let state = target.state();
        if target.listening_state(state) == ListeningState::Unknown {
            if target.is_task_running(state) || self.limit_unknown_reported {
                return None;
            }
            self.limit_unknown_reported = true;
            return Some(GuardEvent::NoOp {
                trigger: GuardTrigger::MaxDurationReached,
                reason: "listening time limit reached but the target listening state is unknown; no operation attempted".to_string(),
            });
        }
        // `on_trigger` clears ownership on a confirmed stop or when listening
        // is already off; an unconfirmed stop keeps ownership and backs off.
        Some(self.on_trigger(GuardTrigger::MaxDurationReached, target))
    }

    /// Reconcile the guard with the target's observed state.
    ///
    /// If the guard owns a session and the target confirms listening is off
    /// (for example the user stopped listening manually in Skydive), ownership
    /// is cleared and a [`GuardEvent::NoOp`] with [`GuardTrigger::StateSync`]
    /// is returned so the UI can update. If the state is on or unknown nothing
    /// is changed.
    pub fn sync_with_state<T: ActionTarget>(&mut self, target: &T) -> Option<GuardEvent> {
        self.owned_by.as_ref()?;
        let state = target.state();
        self.sync_with_listening(target.listening_state(state))
    }

    /// Run a safety check caused by `trigger`.
    ///
    /// * State unknown: no operation is performed ([`GuardEvent::NoOp`]).
    /// * Listening confirmed off: ownership is cleared, nothing to stop.
    /// * Listening confirmed on, but not started by this app: untouched.
    /// * Listening confirmed on and app-owned: `stop_listening()` is called and
    ///   the outcome is reported as [`GuardEvent::StopConfirmed`] or the
    ///   warning [`GuardEvent::StopUnconfirmed`].
    pub fn on_trigger<T: ActionTarget>(
        &mut self,
        trigger: GuardTrigger,
        target: &mut T,
    ) -> GuardEvent {
        let state = target.state();
        match target.listening_state(state) {
            ListeningState::Unknown => GuardEvent::NoOp {
                trigger,
                reason: "target listening state is unknown; no operation attempted".to_string(),
            },
            ListeningState::Off => {
                self.clear();
                GuardEvent::NoOp {
                    trigger,
                    reason: "target is not listening; nothing to stop".to_string(),
                }
            }
            ListeningState::On => {
                if self.owned_by.is_none() {
                    return GuardEvent::NoOp {
                        trigger,
                        reason: "listening was not started by this app; leaving it untouched"
                            .to_string(),
                    };
                }
                match target.stop_listening() {
                    TargetResult::Confirmed => {
                        self.clear();
                        GuardEvent::StopConfirmed {
                            trigger,
                            target: target.name().to_string(),
                        }
                    }
                    TargetResult::Unconfirmed(detail) => GuardEvent::StopUnconfirmed {
                        trigger,
                        target: target.name().to_string(),
                        detail,
                    },
                    TargetResult::Rejected(detail) => GuardEvent::StopUnconfirmed {
                        trigger,
                        target: target.name().to_string(),
                        detail: format!("stop request rejected: {detail}"),
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERIAL_A: &str = "TXA00000000001";

    fn tx_a() -> TxId {
        TxId::HardwareSerial(SERIAL_A.to_string())
    }

    struct FakeTarget {
        state: SkydiveState,
        calls: Vec<&'static str>,
        stop_result: TargetResult,
    }

    impl FakeTarget {
        fn new(state: SkydiveState) -> Self {
            Self {
                state,
                calls: Vec::new(),
                stop_result: TargetResult::Confirmed,
            }
        }
    }

    impl ActionTarget for FakeTarget {
        type State = SkydiveState;

        fn name(&self) -> &str {
            "fake target"
        }

        fn state(&self) -> SkydiveState {
            self.state
        }

        fn listening_state(&self, state: SkydiveState) -> ListeningState {
            state.listening_state()
        }

        fn is_task_running(&self, state: SkydiveState) -> bool {
            state.is_task_running()
        }

        fn start_listening(&mut self) -> TargetResult {
            self.calls.push("start_listening");
            TargetResult::Confirmed
        }

        fn stop_listening(&mut self) -> TargetResult {
            self.calls.push("stop_listening");
            if self.stop_result.is_confirmed() {
                self.state = SkydiveState::IdleNotListening;
            }
            self.stop_result.clone()
        }

        fn stop_task(&mut self) -> TargetResult {
            self.calls.push("stop_task");
            TargetResult::Confirmed
        }
    }

    #[test]
    fn skydive_state_classification() {
        assert_eq!(
            SkydiveState::Listening.listening_state(),
            ListeningState::On
        );
        assert_eq!(
            SkydiveState::NotRunning.listening_state(),
            ListeningState::Off
        );
        assert_eq!(
            SkydiveState::IdleNotListening.listening_state(),
            ListeningState::Off
        );
        assert_eq!(
            SkydiveState::TaskRunning.listening_state(),
            ListeningState::Unknown
        );
        assert_eq!(
            SkydiveState::Unknown.listening_state(),
            ListeningState::Unknown
        );
        assert!(SkydiveState::Unknown.is_unknown());
        assert!(SkydiveState::TaskRunning.is_task_running());
        assert_eq!(SkydiveState::TaskRunning.to_string(), "TaskRunning");
    }

    #[test]
    fn owned_session_is_stopped_and_confirmed() {
        let mut guard = ListenGuard::new();
        let mut target = FakeTarget::new(SkydiveState::Listening);
        guard.note_listening_started(tx_a());
        assert_eq!(guard.owned_by(), Some(&tx_a()));
        let event = guard.on_trigger(GuardTrigger::RxDisconnected, &mut target);
        assert_eq!(
            event,
            GuardEvent::StopConfirmed {
                trigger: GuardTrigger::RxDisconnected,
                target: "fake target".to_string(),
            }
        );
        assert_eq!(event.trigger(), GuardTrigger::RxDisconnected);
        assert_eq!(target.calls, vec!["stop_listening"]);
        assert_eq!(target.state, SkydiveState::IdleNotListening);
        assert!(!guard.is_owned());
    }

    #[test]
    fn unconfirmed_stop_emits_warning_and_keeps_ownership() {
        let mut guard = ListenGuard::new();
        let mut target = FakeTarget::new(SkydiveState::Listening);
        target.stop_result = TargetResult::Unconfirmed("Skydive did not confirm".to_string());
        guard.note_listening_started(tx_a());
        let event = guard.on_trigger(GuardTrigger::TxDisconnected, &mut target);
        assert_eq!(
            event,
            GuardEvent::StopUnconfirmed {
                trigger: GuardTrigger::TxDisconnected,
                target: "fake target".to_string(),
                detail: "Skydive did not confirm".to_string(),
            }
        );
        assert!(event.is_warning());
        assert!(guard.is_owned());
        assert_eq!(target.state, SkydiveState::Listening);
        // A rejected stop is also a warning (stop could not be confirmed).
        target.stop_result = TargetResult::Rejected("window not found".to_string());
        let event = guard.on_trigger(GuardTrigger::AppExit, &mut target);
        match event {
            GuardEvent::StopUnconfirmed { detail, .. } => {
                assert!(detail.contains("rejected"));
                assert!(detail.contains("window not found"));
            }
            other => panic!("expected StopUnconfirmed, got {other:?}"),
        }
    }

    #[test]
    fn unknown_state_never_operates_target() {
        let mut guard = ListenGuard::new();
        guard.note_listening_started(tx_a());
        for state in [SkydiveState::Unknown, SkydiveState::TaskRunning] {
            let mut target = FakeTarget::new(state);
            let event = guard.on_trigger(GuardTrigger::RxDisconnected, &mut target);
            assert!(matches!(event, GuardEvent::NoOp { .. }));
            assert!(event.trigger() == GuardTrigger::RxDisconnected);
            assert!(
                target.calls.is_empty(),
                "no call may be made in state {state}"
            );
            assert!(guard.is_owned());
        }
    }

    #[test]
    fn non_owned_or_off_sessions_are_left_untouched() {
        // External listening session: never stopped by the guard.
        let mut guard = ListenGuard::new();
        let mut target = FakeTarget::new(SkydiveState::Listening);
        let event = guard.on_trigger(GuardTrigger::RxDisconnected, &mut target);
        assert!(matches!(event, GuardEvent::NoOp { .. }));
        assert!(target.calls.is_empty());

        // Owned, but the target is already confirmed off.
        let mut guard = ListenGuard::new();
        guard.note_listening_started(tx_a());
        let mut target = FakeTarget::new(SkydiveState::NotRunning);
        let event = guard.on_trigger(GuardTrigger::RxDisconnected, &mut target);
        assert!(matches!(event, GuardEvent::NoOp { .. }));
        assert!(target.calls.is_empty());
        assert!(!guard.is_owned());
    }

    #[test]
    fn sync_with_state_clears_ownership_when_user_stops_listening_manually() {
        let mut guard = ListenGuard::new();
        guard.note_listening_started(tx_a());
        // Still listening: nothing changes.
        let target = FakeTarget::new(SkydiveState::Listening);
        assert!(guard.sync_with_state(&target).is_none());
        assert!(guard.is_owned());
        // Unknown: nothing changes, no guessing.
        let target = FakeTarget::new(SkydiveState::Unknown);
        assert!(guard.sync_with_state(&target).is_none());
        assert!(guard.is_owned());
        // User closed listening: ownership is cleared.
        let target = FakeTarget::new(SkydiveState::IdleNotListening);
        let event = guard.sync_with_state(&target).expect("sync event");
        assert_eq!(event.trigger(), GuardTrigger::StateSync);
        assert!(matches!(event, GuardEvent::NoOp { .. }));
        assert!(!guard.is_owned());
        // Not owned: no sync events.
        let target = FakeTarget::new(SkydiveState::NotRunning);
        assert!(guard.sync_with_state(&target).is_none());
    }

    #[test]
    fn note_listening_stopped_clears_ownership() {
        let mut guard = ListenGuard::new();
        guard.note_listening_started(tx_a());
        guard.note_listening_stopped();
        assert!(!guard.is_owned());
        assert!(guard.owned_by().is_none());
    }

    const TEN_MINUTES_MS: u64 = 600_000;

    #[test]
    fn time_limit_does_nothing_before_the_deadline_or_without_a_start_time() {
        let mut guard = ListenGuard::new();
        let mut target = FakeTarget::new(SkydiveState::Listening);
        // No owned session: never observes the target.
        assert!(guard
            .check_max_duration(TEN_MINUTES_MS * 2, Some(TEN_MINUTES_MS), &mut target)
            .is_none());

        // Owned without a recorded start time: the limit cannot apply.
        guard.note_listening_started(tx_a());
        assert_eq!(guard.owned_since_ms(), None);
        assert!(guard
            .check_max_duration(TEN_MINUTES_MS * 2, Some(TEN_MINUTES_MS), &mut target)
            .is_none());

        guard.note_listening_started_at(tx_a(), 1_000);
        assert_eq!(guard.owned_since_ms(), Some(1_000));
        assert_eq!(guard.owned_elapsed_ms(4_000), Some(3_000));
        // One millisecond before the limit, and with the limit disabled.
        assert!(guard
            .check_max_duration(
                1_000 + TEN_MINUTES_MS - 1,
                Some(TEN_MINUTES_MS),
                &mut target
            )
            .is_none());
        assert!(guard
            .check_max_duration(u64::MAX, None, &mut target)
            .is_none());
        assert!(target.calls.is_empty());
        assert!(guard.is_owned());
    }

    #[test]
    fn time_limit_stops_an_owned_session_and_confirms() {
        let mut guard = ListenGuard::new();
        let mut target = FakeTarget::new(SkydiveState::Listening);
        guard.note_listening_started_at(tx_a(), 0);
        let event = guard
            .check_max_duration(TEN_MINUTES_MS, Some(TEN_MINUTES_MS), &mut target)
            .expect("limit reached");
        assert_eq!(
            event,
            GuardEvent::StopConfirmed {
                trigger: GuardTrigger::MaxDurationReached,
                target: "fake target".to_string(),
            }
        );
        assert_eq!(target.calls, vec!["stop_listening"]);
        assert!(!guard.is_owned());
        assert_eq!(guard.owned_since_ms(), None);
        // Nothing left to enforce afterwards.
        assert!(guard
            .check_max_duration(TEN_MINUTES_MS * 3, Some(TEN_MINUTES_MS), &mut target)
            .is_none());
    }

    #[test]
    fn time_limit_unconfirmed_stop_warns_once_per_backoff_interval() {
        let mut guard = ListenGuard::new();
        let mut target = FakeTarget::new(SkydiveState::Listening);
        target.stop_result = TargetResult::Unconfirmed("Skydive did not confirm".to_string());
        guard.note_listening_started_at(tx_a(), 0);

        let event = guard
            .check_max_duration(TEN_MINUTES_MS, Some(TEN_MINUTES_MS), &mut target)
            .expect("limit reached");
        assert!(event.is_warning());
        assert_eq!(event.trigger(), GuardTrigger::MaxDurationReached);
        assert!(guard.is_owned(), "an unconfirmed stop keeps ownership");

        // The next ticks must not hammer the target.
        for offset in [1, 200, MAX_DURATION_RETRY_INTERVAL_MS - 1] {
            assert!(guard
                .check_max_duration(TEN_MINUTES_MS + offset, Some(TEN_MINUTES_MS), &mut target)
                .is_none());
        }
        assert_eq!(target.calls, vec!["stop_listening"]);

        // After the backoff the stop is attempted again and can succeed.
        target.stop_result = TargetResult::Confirmed;
        let event = guard
            .check_max_duration(
                TEN_MINUTES_MS + MAX_DURATION_RETRY_INTERVAL_MS,
                Some(TEN_MINUTES_MS),
                &mut target,
            )
            .expect("retry after backoff");
        assert!(matches!(event, GuardEvent::StopConfirmed { .. }));
        assert_eq!(target.calls, vec!["stop_listening", "stop_listening"]);
        assert!(!guard.is_owned());
    }

    #[test]
    fn time_limit_waits_quietly_while_a_task_runs_and_reports_unknown_once() {
        let mut guard = ListenGuard::new();
        let mut target = FakeTarget::new(SkydiveState::TaskRunning);
        guard.note_listening_started_at(tx_a(), 0);
        // A running task hides the listening state: no operation, no notice.
        assert!(guard
            .check_max_duration(TEN_MINUTES_MS, Some(TEN_MINUTES_MS), &mut target)
            .is_none());
        assert!(target.calls.is_empty());
        assert!(guard.is_owned());

        // Unreadable state: one notice for the session, never an operation.
        target.state = SkydiveState::Unknown;
        let at = TEN_MINUTES_MS + MAX_DURATION_RETRY_INTERVAL_MS;
        let event = guard
            .check_max_duration(at, Some(TEN_MINUTES_MS), &mut target)
            .expect("unknown is reported once");
        assert!(
            matches!(&event, GuardEvent::NoOp { trigger: GuardTrigger::MaxDurationReached, reason } if reason.contains("unknown"))
        );
        assert!(guard
            .check_max_duration(
                at + MAX_DURATION_RETRY_INTERVAL_MS,
                Some(TEN_MINUTES_MS),
                &mut target
            )
            .is_none());
        assert!(target.calls.is_empty());

        // When the state becomes readable again the stop is attempted.
        target.state = SkydiveState::Listening;
        let event = guard
            .check_max_duration(
                at + MAX_DURATION_RETRY_INTERVAL_MS * 2,
                Some(TEN_MINUTES_MS),
                &mut target,
            )
            .expect("stop attempted");
        assert!(matches!(event, GuardEvent::StopConfirmed { .. }));
    }

    #[test]
    fn observed_off_state_clears_ownership_so_a_manual_session_is_not_stopped() {
        let mut guard = ListenGuard::new();
        guard.note_listening_started_at(tx_a(), 0);
        // On or unknown keeps ownership.
        assert!(guard.sync_with_listening(ListeningState::On).is_none());
        assert!(guard.sync_with_listening(ListeningState::Unknown).is_none());
        assert!(guard.is_owned());
        // The user stopped listening in Skydive.
        let event = guard
            .sync_with_listening(ListeningState::Off)
            .expect("ownership cleared");
        assert_eq!(event.trigger(), GuardTrigger::StateSync);
        assert!(!guard.is_owned());

        // The user then starts listening by hand: the limit must not touch it.
        let mut target = FakeTarget::new(SkydiveState::Listening);
        assert!(guard
            .check_max_duration(TEN_MINUTES_MS * 5, Some(TEN_MINUTES_MS), &mut target)
            .is_none());
        assert!(target.calls.is_empty());
    }
}
