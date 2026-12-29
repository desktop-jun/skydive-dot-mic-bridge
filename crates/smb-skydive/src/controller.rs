//! State-confirmed Skydive controller.
//!
//! [`SkydiveController`] implements [`smb_core::target::ActionTarget`] and
//! only performs an operation after confirming the current [`SkydiveState`]
//! from the observed UI:
//!
//! * Start listening is only attempted from `IdleNotListening` (or, when
//!   Skydive is `NotRunning`, after sending a *user-configured* launch
//!   shortcut if one exists).
//! * Stop listening is only attempted from `Listening`.
//! * Task stop is only attempted from `TaskRunning` and is a separate
//!   operation from stopping listening.
//! * Any `Unknown` state results in no operation at all.
//!
//! Every operation is confirmed by re-reading the UI afterwards; if the
//! expected state is not observed the result is
//! [`TargetResult::Unconfirmed`], never `Confirmed`.
//!
//! The UI does not change in the same instant an element is invoked or a
//! window is launched, so the confirming read is repeated for a bounded time
//! ([`SettlePolicy`]: every 100 ms for up to 2.5 s after a stop, every 200 ms
//! for up to 6 s after a start or the launch shortcut). Waiting only ever
//! re-reads the state; an operation is never issued a second time.
//!
//! In [`ExecutionMode::DryRun`] the controller only reads state and logs the
//! intents it would perform; it never invokes UI Automation and never sends a
//! shortcut.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use smb_core::target::{ActionTarget, ListeningState, SkydiveState, TargetResult};

use crate::shortcut::{ShortcutError, ShortcutSender, ShortcutSpec};
use crate::uia::{
    evaluate_snapshot, SkydiveElement, SkydiveUiBackend, StateReport, StopVia, TitleKind, UiError,
};

/// How the controller executes operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
    /// Read state and log intents only; never invokes UI Automation and never
    /// sends a shortcut.
    DryRun,
    /// Perform confirmed operations against Skydive.
    Live,
}

/// How long and how often the controller re-reads the UI while it waits for
/// an operation to take effect.
///
/// The policy only bounds *observation*. The operation itself (an Invoke or
/// the launch shortcut) is issued exactly once.
///
/// `total` is a bound in real time, measured from the first confirming read:
/// a read that itself takes long uses up the wait, so a slow UI can never
/// stretch the wait to "number of retries times the duration of a read".
#[derive(Debug, Clone, Copy)]
pub struct SettlePolicy {
    step: Duration,
    total: Duration,
    sleep: fn(Duration),
    now: fn() -> Instant,
}

impl SettlePolicy {
    /// Default pause between two confirming reads, in milliseconds.
    pub const DEFAULT_STEP_MS: u64 = 100;
    /// Default upper bound of the whole wait, in milliseconds.
    pub const DEFAULT_TOTAL_MS: u64 = 2_500;

    /// The production policy: re-read every 100 ms for at most 2.5 s.
    pub fn production() -> Self {
        Self::new(
            Duration::from_millis(Self::DEFAULT_STEP_MS),
            Duration::from_millis(Self::DEFAULT_TOTAL_MS),
        )
    }

    /// Default pause between two confirming reads after starting to listen,
    /// in milliseconds.
    pub const LISTENING_START_STEP_MS: u64 = 200;
    /// Default upper bound of the wait for listening to start, in
    /// milliseconds.
    pub const LISTENING_START_TOTAL_MS: u64 = 6_000;

    /// The policy for confirming that listening started (and that Skydive
    /// came up after the launch shortcut): re-read every 200 ms for at most
    /// 6 s.
    ///
    /// Skydive shows "Starting voice…" while it connects and only then
    /// "Listening". On a real machine that took 2.5 s to 4 s, so the 2.5 s of
    /// [`SettlePolicy::production`] reported most starts as unconfirmed just
    /// before they succeeded. Stopping is confirmed at once and keeps the
    /// shorter bound.
    pub fn listening_start() -> Self {
        Self::new(
            Duration::from_millis(Self::LISTENING_START_STEP_MS),
            Duration::from_millis(Self::LISTENING_START_TOTAL_MS),
        )
    }

    /// A policy that reads the state exactly once and never waits. Intended
    /// for tests and for callers that must not block.
    pub fn immediate() -> Self {
        Self::new(Duration::ZERO, Duration::ZERO)
    }

    /// A policy with the given pause and upper bound, sleeping on the
    /// calling thread. A zero `step` or `total` disables waiting.
    pub fn new(step: Duration, total: Duration) -> Self {
        Self {
            step,
            total,
            sleep: std::thread::sleep,
            now: Instant::now,
        }
    }

    /// Replace the function used to pause between reads (tests inject a
    /// function that returns at once, so no real time passes).
    pub fn with_sleeper(mut self, sleep: fn(Duration)) -> Self {
        self.sleep = sleep;
        self
    }

    /// Replace the clock the wait is measured with (tests inject a clock
    /// they advance themselves, together with [`SettlePolicy::with_sleeper`]).
    pub fn with_clock(mut self, now: fn() -> Instant) -> Self {
        self.now = now;
        self
    }

    /// Pause between two confirming reads.
    pub fn step(&self) -> Duration {
        self.step
    }

    /// Upper bound of the whole wait.
    pub fn total(&self) -> Duration {
        self.total
    }

    /// How many extra reads follow the first one at most (fewer when the
    /// reads themselves take time: the wait ends after `total` in any case).
    pub fn max_retries(&self) -> u32 {
        if self.step.is_zero() || self.total.is_zero() {
            return 0;
        }
        let retries = self.total.as_nanos() / self.step.as_nanos();
        u32::try_from(retries).unwrap_or(u32::MAX)
    }
}

impl Default for SettlePolicy {
    fn default() -> Self {
        Self::production()
    }
}

/// One logged controller intent/operation, recorded for diagnostics and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentRecord {
    /// Logical action name: `start_listening`, `stop_listening`, or
    /// `stop_task`.
    pub action: &'static str,
    /// State observed before the action.
    pub state_before: SkydiveState,
    /// Whether dry-run mode suppressed real operations.
    pub dry_run: bool,
    /// Canonical launch shortcut sent, if any.
    pub shortcut: Option<String>,
    /// Result returned to the caller.
    pub result: TargetResult,
}

/// Controller that drives Skydive through a [`SkydiveUiBackend`] and an
/// optional user-configured launch shortcut.
///
/// Generic over the UI backend and shortcut sender so both can be replaced
/// with mocks in tests.
pub struct SkydiveController<U: SkydiveUiBackend, S: ShortcutSender> {
    uia: U,
    sender: S,
    launch_shortcut: Option<ShortcutSpec>,
    mode: ExecutionMode,
    settle: SettlePolicy,
    start_settle: SettlePolicy,
    launch_settle: SettlePolicy,
    log: Vec<IntentRecord>,
    last_observation: RefCell<Option<StateReport>>,
    /// The actual `Listening` report observed when the most recent
    /// launch-shortcut `start_listening` confirmed.
    confirmed_launch_listening: Option<StateReport>,
}

impl<U: SkydiveUiBackend, S: ShortcutSender> SkydiveController<U, S> {
    /// Create a controller with the given backend, shortcut sender, and mode.
    ///
    /// No launch shortcut is configured by default; see
    /// [`SkydiveController::with_launch_shortcut`] and
    /// [`SkydiveController::from_config_shortcut`].
    ///
    /// A stop is confirmed with [`SettlePolicy::production`]; a start and the
    /// launch shortcut with [`SettlePolicy::listening_start`]. See
    /// [`SkydiveController::with_settle_policy`].
    pub fn new(uia: U, sender: S, mode: ExecutionMode) -> Self {
        Self {
            uia,
            sender,
            launch_shortcut: None,
            mode,
            settle: SettlePolicy::production(),
            start_settle: SettlePolicy::listening_start(),
            launch_settle: SettlePolicy::listening_start(),
            log: Vec::new(),
            last_observation: RefCell::new(None),
            confirmed_launch_listening: None,
        }
    }

    /// Use `policy` for every confirming wait (after an Invoke and after the
    /// launch shortcut).
    pub fn with_settle_policy(mut self, policy: SettlePolicy) -> Self {
        self.settle = policy;
        self.start_settle = policy;
        self.launch_settle = policy;
        self
    }

    /// Use a separate policy for the wait after invoking `Mic` (Skydive
    /// needs a few seconds to connect before it shows "Listening").
    pub fn with_start_settle_policy(mut self, policy: SettlePolicy) -> Self {
        self.start_settle = policy;
        self
    }

    /// Use a separate policy for the wait after the launch shortcut (a
    /// window that has to appear may need longer than a button state).
    pub fn with_launch_settle_policy(mut self, policy: SettlePolicy) -> Self {
        self.launch_settle = policy;
        self
    }

    /// The policy used after an Invoke that stops something.
    pub fn settle_policy(&self) -> SettlePolicy {
        self.settle
    }

    /// The policy used after the Invoke that starts listening.
    pub fn start_settle_policy(&self) -> SettlePolicy {
        self.start_settle
    }

    /// The policy used after the launch shortcut.
    pub fn launch_settle_policy(&self) -> SettlePolicy {
        self.launch_settle
    }

    /// Configure the user's launch shortcut (or `None` for no shortcut).
    pub fn with_launch_shortcut(mut self, launch_shortcut: Option<ShortcutSpec>) -> Self {
        self.launch_shortcut = launch_shortcut;
        self
    }

    /// Replace the configured launch shortcut.
    pub fn set_launch_shortcut(&mut self, launch_shortcut: Option<ShortcutSpec>) {
        self.launch_shortcut = launch_shortcut;
    }

    /// Build a controller from the raw user setting
    /// (`AppConfig::skydive_launch_shortcut`).
    ///
    /// `None` or blank means "no shortcut configured". Any non-blank value is
    /// parsed and validated; an invalid value is an error instead of being
    /// silently replaced by a default.
    pub fn from_config_shortcut(
        uia: U,
        sender: S,
        mode: ExecutionMode,
        shortcut: Option<&str>,
    ) -> Result<Self, ShortcutError> {
        let parsed = match shortcut {
            Some(text) if !text.trim().is_empty() => Some(ShortcutSpec::parse(text)?),
            _ => None,
        };
        Ok(Self::new(uia, sender, mode).with_launch_shortcut(parsed))
    }

    /// The execution mode.
    pub fn execution_mode(&self) -> ExecutionMode {
        self.mode
    }

    /// Switch between Dry-Run and Live operation at runtime.
    ///
    /// Dry-Run only reads state and records intent; switching back to Live
    /// does not replay anything that was recorded while in Dry-Run.
    pub fn set_execution_mode(&mut self, mode: ExecutionMode) {
        self.mode = mode;
    }

    /// The configured launch shortcut, if any.
    pub fn launch_shortcut(&self) -> Option<ShortcutSpec> {
        self.launch_shortcut
    }

    /// The intent/operation log, in call order.
    pub fn intent_log(&self) -> &[IntentRecord] {
        &self.log
    }

    /// Clear the intent/operation log.
    pub fn clear_intent_log(&mut self) {
        self.log.clear();
    }

    /// Access the UI backend.
    pub fn ui(&self) -> &U {
        &self.uia
    }

    /// Access the UI backend mutably (for example to connect or disconnect
    /// [`crate::helper_backend::HelperBackedSkydiveUi`]).
    pub fn ui_mut(&mut self) -> &mut U {
        &mut self.uia
    }

    /// Access the shortcut sender.
    pub fn sender(&self) -> &S {
        &self.sender
    }

    /// Read the current UI and classify it, including evidence and reason.
    pub fn observe(&self) -> StateReport {
        match self.uia.snapshot() {
            Ok(snapshot) => evaluate_snapshot(&snapshot),
            Err(error) => StateReport::unreadable(format!("UI snapshot failed: {error}")),
        }
    }

    /// Last observation used to decide an action, without another UI read.
    pub fn last_observation(&self) -> Option<StateReport> {
        self.last_observation.borrow().clone()
    }

    /// Take the `Listening` report observed when the most recent
    /// launch-shortcut `start_listening` confirmed, if any.
    pub fn take_confirmed_launch_listening(&mut self) -> Option<StateReport> {
        self.confirmed_launch_listening.take()
    }

    /// Read the UI until `settled` accepts the observed state or the policy's
    /// time is used up, and return the last report. Read-only: nothing is
    /// invoked while waiting, and an unreadable (`Unknown`) state in between
    /// is simply read again.
    ///
    /// Two bounds apply, whichever comes first: `policy.total` of real time
    /// since the wait began, and `policy.max_retries()` extra reads. Reads
    /// are started one `policy.step` apart; the time a read took is taken
    /// off the pause that follows it.
    fn observe_until(
        &self,
        policy: SettlePolicy,
        settled: impl Fn(SkydiveState) -> bool,
    ) -> StateReport {
        self.observe_until_report(policy, |report| settled(report.state))
    }

    fn observe_until_report(
        &self,
        policy: SettlePolicy,
        settled: impl Fn(&StateReport) -> bool,
    ) -> StateReport {
        let started = (policy.now)();
        let mut read_started = started;
        let mut report = self.observe();
        for _ in 0..policy.max_retries() {
            if settled(&report) {
                break;
            }
            let now = (policy.now)();
            let remaining = policy
                .total
                .saturating_sub(now.saturating_duration_since(started));
            if remaining.is_zero() {
                break;
            }
            let pause = policy
                .step
                .saturating_sub(now.saturating_duration_since(read_started))
                .min(remaining);
            if !pause.is_zero() {
                (policy.sleep)(pause);
            }
            read_started = (policy.now)();
            report = self.observe();
        }
        report
    }

    fn stop_same_composer(&mut self, expected: SkydiveState) -> (SkydiveState, TargetResult) {
        let report = self.observe();
        let state = report.state;
        let same_composer = report.detail.stop_via == Some(StopVia::ComposerStop);
        let attempted = if same_composer { state } else { expected };
        let action = if attempted.is_task_running() {
            "stop_task"
        } else {
            "stop_listening"
        };
        if !same_composer {
            let rejected = TargetResult::Rejected(format!(
                "the composer Stop is no longer the active target ({})",
                report.reason
            ));
            return (expected, self.record(action, state, false, None, rejected));
        }
        if self.mode == ExecutionMode::DryRun {
            let rejected = TargetResult::Rejected("dry-run: would invoke the composer Stop".into());
            return (state, self.record(action, state, true, None, rejected));
        }

        // One composer-scoped request covers a capture change between the
        // observation and the backend's final read. It cannot target a pill.
        let result = match self.uia.stop_composer() {
            Ok(()) => {
                let stopped = |after: &StateReport| {
                    after.state.listening_state() == ListeningState::Off
                        || (state == SkydiveState::TaskRunning
                            && after.state == SkydiveState::Listening
                            && after.detail.stop_via == Some(StopVia::PillStop)
                            && after.detail.task_title == Some(TitleKind::Listening))
                };
                let after = self.observe_until_report(self.settle, stopped);
                if stopped(&after) {
                    TargetResult::Confirmed
                } else {
                    TargetResult::Unconfirmed(format!(
                        "invoked the composer Stop but the observed state is {} ({})",
                        after.state, after.reason
                    ))
                }
            }
            Err(UiError::Automation(detail)) => TargetResult::Unconfirmed(detail),
            Err(error) => {
                TargetResult::Rejected(format!("could not invoke the composer Stop: {error}"))
            }
        };
        (state, self.record(action, state, false, None, result))
    }

    fn record(
        &mut self,
        action: &'static str,
        state_before: SkydiveState,
        dry_run: bool,
        shortcut: Option<String>,
        result: TargetResult,
    ) -> TargetResult {
        self.confirmed_launch_listening = None;
        self.log.push(IntentRecord {
            action,
            state_before,
            dry_run,
            shortcut,
            result: result.clone(),
        });
        result
    }

    fn invoke_start(
        &mut self,
        state_before: SkydiveState,
        shortcut: Option<String>,
    ) -> TargetResult {
        let element = SkydiveElement::Mic;
        if self.mode == ExecutionMode::DryRun {
            let result = TargetResult::Rejected(format!(
                "dry-run: would invoke '{}' in state {state_before}",
                element.name()
            ));
            return self.record("start_listening", state_before, true, shortcut, result);
        }
        let mut confirmed_launch = None;
        let result = match self.uia.start_listening() {
            Ok(()) => {
                let after =
                    self.observe_until(self.start_settle, |state| state == SkydiveState::Listening);
                if after.state == SkydiveState::Listening {
                    if shortcut.is_some() {
                        confirmed_launch = Some(after);
                    }
                    TargetResult::Confirmed
                } else {
                    TargetResult::Unconfirmed(format!(
                        "invoked '{}' but the observed state is {} ({})",
                        element.name(),
                        after.state,
                        after.reason
                    ))
                }
            }
            Err(error) => {
                TargetResult::Rejected(format!("could not invoke '{}': {error}", element.name()))
            }
        };
        let result = self.record("start_listening", state_before, false, shortcut, result);
        self.confirmed_launch_listening = confirmed_launch;
        result
    }

    fn launch_and_start(&mut self) -> TargetResult {
        let state_before = SkydiveState::NotRunning;
        let Some(spec) = self.launch_shortcut else {
            let result = TargetResult::Rejected(
                "Skydive is not running and no launch shortcut is configured; set the launch shortcut in the settings (no default shortcut is assumed)".to_string(),
            );
            return self.record("start_listening", state_before, false, None, result);
        };
        let shortcut = Some(spec.canonical_string());
        if self.mode == ExecutionMode::DryRun {
            let result = TargetResult::Rejected(format!(
                "dry-run: would send the configured launch shortcut {spec} and then invoke '{}'",
                SkydiveElement::Mic.name()
            ));
            return self.record("start_listening", state_before, true, shortcut, result);
        }
        if let Err(error) = self.sender.send(&spec) {
            let result = TargetResult::Rejected(format!(
                "failed to send the configured launch shortcut {spec}: {error}"
            ));
            return self.record("start_listening", state_before, false, shortcut, result);
        }
        // The window needs a moment to appear. Wait (read-only) until the
        // state is one a decision can be made from. A stop-only TaskRunning
        // frame (Stop/Close visible before WASAPI capture opens, with no
        // explicit task title or work label) can appear transiently while the
        // launch shortcut is opening voice listening, so keep waiting for it
        // to settle instead of aborting early.
        let after = self.observe_until_report(self.launch_settle, |report| {
            matches!(
                report.state,
                SkydiveState::IdleNotListening | SkydiveState::Listening
            ) || (report.state == SkydiveState::TaskRunning && !report.is_stop_only_task())
        });
        if after.state == SkydiveState::IdleNotListening {
            return self.invoke_start(after.state, shortcut);
        }
        if after.state == SkydiveState::Listening {
            // The shortcut itself opened Skydive already listening: the goal
            // is reached and observed, so nothing more is invoked.
            let result = self.record(
                "start_listening",
                state_before,
                false,
                shortcut,
                TargetResult::Confirmed,
            );
            self.confirmed_launch_listening = Some(after);
            return result;
        }
        let result = TargetResult::Unconfirmed(format!(
            "launch shortcut {spec} sent, but Skydive is now {} ({}); retry when the window is idle",
            after.state, after.reason
        ));
        self.record("start_listening", state_before, false, shortcut, result)
    }
}

impl<U: SkydiveUiBackend, S: ShortcutSender> ActionTarget for SkydiveController<U, S> {
    type State = SkydiveState;

    fn name(&self) -> &str {
        "Skydive"
    }

    fn state(&self) -> Self::State {
        let report = self.observe();
        let state = report.state;
        self.last_observation.replace(Some(report));
        state
    }

    fn listening_state(&self, state: Self::State) -> ListeningState {
        state.listening_state()
    }

    fn is_task_running(&self, state: Self::State) -> bool {
        state.is_task_running()
    }

    fn stop_from_single_press(
        &mut self,
        state: Self::State,
        smart: bool,
    ) -> (Self::State, TargetResult) {
        if smart
            && self.last_observation().is_some_and(|report| {
                report.state == state && report.detail.stop_via == Some(StopVia::ComposerStop)
            })
        {
            return self.stop_same_composer(state);
        }
        let result = if state.is_task_running() {
            self.stop_task()
        } else {
            self.stop_listening()
        };
        (state, result)
    }

    fn start_listening(&mut self) -> TargetResult {
        let report = self.observe();
        let state_before = report.state;
        match state_before {
            SkydiveState::IdleNotListening => self.invoke_start(state_before, None),
            SkydiveState::NotRunning => self.launch_and_start(),
            SkydiveState::Listening => {
                let result = TargetResult::Rejected(format!(
                    "Skydive is already listening; refusing to toggle ({})",
                    report.reason
                ));
                self.record("start_listening", state_before, false, None, result)
            }
            SkydiveState::TaskRunning => {
                let result = TargetResult::Rejected(format!(
                    "a Skydive task is running; listening start refused ({})",
                    report.reason
                ));
                self.record("start_listening", state_before, false, None, result)
            }
            SkydiveState::Unknown => {
                let result = TargetResult::Rejected(format!(
                    "Skydive state is unknown; no operation performed ({})",
                    report.reason
                ));
                self.record("start_listening", state_before, false, None, result)
            }
        }
    }

    fn stop_listening(&mut self) -> TargetResult {
        let report = self.observe();
        let state_before = report.state;
        match state_before {
            SkydiveState::Listening => {
                let element = SkydiveElement::Stop;
                if self.mode == ExecutionMode::DryRun {
                    let result = TargetResult::Rejected(format!(
                        "dry-run: would invoke '{}' in state {state_before}",
                        element.name()
                    ));
                    return self.record("stop_listening", state_before, true, None, result);
                }
                let result = match self.uia.stop_listening() {
                    Ok(()) => {
                        let after = self.observe_until(self.settle, |state| {
                            state.listening_state() == ListeningState::Off
                        });
                        if after.state.listening_state() == ListeningState::Off {
                            TargetResult::Confirmed
                        } else {
                            TargetResult::Unconfirmed(format!(
                                "invoked '{}' but the observed state is {} ({})",
                                element.name(),
                                after.state,
                                after.reason
                            ))
                        }
                    }
                    Err(error) => TargetResult::Rejected(format!(
                        "could not invoke '{}': {error}",
                        element.name()
                    )),
                };
                self.record("stop_listening", state_before, false, None, result)
            }
            SkydiveState::IdleNotListening | SkydiveState::NotRunning => {
                let result = TargetResult::Rejected(format!(
                    "Skydive is not listening ({state_before}); stop refused"
                ));
                self.record("stop_listening", state_before, false, None, result)
            }
            SkydiveState::TaskRunning => {
                let result = TargetResult::Rejected(format!(
                    "a Skydive task is running and the listening state is unverified; stop refused ({})",
                    report.reason
                ));
                self.record("stop_listening", state_before, false, None, result)
            }
            SkydiveState::Unknown => {
                let result = TargetResult::Rejected(format!(
                    "Skydive state is unknown; no operation performed ({})",
                    report.reason
                ));
                self.record("stop_listening", state_before, false, None, result)
            }
        }
    }

    fn stop_task(&mut self) -> TargetResult {
        let report = self.observe();
        let state_before = report.state;
        if state_before != SkydiveState::TaskRunning {
            let result = match state_before {
                SkydiveState::Unknown => TargetResult::Rejected(format!(
                    "Skydive state is unknown; task stop refused ({})",
                    report.reason
                )),
                other => TargetResult::Rejected(format!(
                    "no Skydive task is running (state {other}); task stop refused"
                )),
            };
            return self.record("stop_task", state_before, false, None, result);
        }
        let element = report
            .detail
            .stop_via
            .map_or(SkydiveElement::Stop, |via| via.element());
        if self.mode == ExecutionMode::DryRun {
            let result = TargetResult::Rejected(format!(
                "dry-run: would invoke '{}' in state {state_before}",
                element.name()
            ));
            return self.record("stop_task", state_before, true, None, result);
        }
        let result = match self.uia.stop_task() {
            Ok(()) => {
                let after = self.observe_until(self.settle, |state| {
                    !matches!(state, SkydiveState::TaskRunning | SkydiveState::Unknown)
                });
                match after.state {
                    SkydiveState::TaskRunning => TargetResult::Unconfirmed(format!(
                        "invoked '{}' but the task still appears to be running",
                        element.name()
                    )),
                    SkydiveState::Unknown => TargetResult::Unconfirmed(format!(
                        "invoked '{}' but the resulting state cannot be confirmed ({})",
                        element.name(),
                        after.reason
                    )),
                    _ => TargetResult::Confirmed,
                }
            }
            Err(error) => {
                TargetResult::Rejected(format!("could not invoke '{}': {error}", element.name()))
            }
        };
        self.record("stop_task", state_before, false, None, result)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use smb_core::identity::TxId;
    use smb_core::target::{GuardEvent, GuardTrigger, ListenGuard};

    use super::*;
    use crate::uia::{fixtures, plan_invoke, InvokeAction, UiError, UiSnapshot};

    /// Controller that confirms with a single read, so no test waits.
    fn immediate_controller<U: SkydiveUiBackend, S: ShortcutSender>(
        uia: U,
        sender: S,
        mode: ExecutionMode,
    ) -> SkydiveController<U, S> {
        SkydiveController::new(uia, sender, mode).with_settle_policy(SettlePolicy::immediate())
    }

    fn immediate_from_config<U: SkydiveUiBackend, S: ShortcutSender>(
        uia: U,
        sender: S,
        mode: ExecutionMode,
        shortcut: Option<&str>,
    ) -> Result<SkydiveController<U, S>, ShortcutError> {
        SkydiveController::from_config_shortcut(uia, sender, mode, shortcut)
            .map(|controller| controller.with_settle_policy(SettlePolicy::immediate()))
    }

    #[derive(Debug, Clone)]
    struct MockUiState {
        state: SkydiveState,
        complete: bool,
        start_error: Option<UiError>,
        stop_error: Option<UiError>,
        task_error: Option<UiError>,
        start_changes_state: bool,
        stop_changes_state: bool,
        task_changes_state: bool,
        task_uses_composer: bool,
        state_after_task_stop: SkydiveState,
        task_leaves_incomplete: bool,
        standby: bool,
        /// How many snapshots still show the old state after an invoke.
        settle_delay_snapshots: usize,
        /// A state change that becomes visible after some more snapshots.
        deferred: Option<(SkydiveState, usize)>,
        /// Number of snapshots taken.
        snapshots: usize,
    }

    impl MockUiState {
        fn new(state: SkydiveState) -> Self {
            Self {
                state,
                complete: true,
                start_error: None,
                stop_error: None,
                task_error: None,
                start_changes_state: true,
                stop_changes_state: true,
                task_changes_state: true,
                task_uses_composer: false,
                state_after_task_stop: SkydiveState::IdleNotListening,
                task_leaves_incomplete: false,
                standby: false,
                settle_delay_snapshots: 0,
                deferred: None,
                snapshots: 0,
            }
        }

        /// Change the state now, or after `settle_delay_snapshots` more
        /// snapshots when a delay is configured.
        fn transition_to(&mut self, state: SkydiveState) {
            if self.settle_delay_snapshots == 0 {
                self.state = state;
            } else {
                self.deferred = Some((state, self.settle_delay_snapshots));
            }
        }

        fn advance(&mut self) {
            self.snapshots += 1;
            match self.deferred {
                Some((state, 0)) => {
                    self.state = state;
                    self.standby = false;
                    self.complete = true;
                    self.deferred = None;
                }
                Some((state, remaining)) => self.deferred = Some((state, remaining - 1)),
                None => {}
            }
        }

        fn snapshot(&self) -> UiSnapshot {
            if self.standby {
                return fixtures::standby();
            }
            let mut snapshot = match self.state {
                SkydiveState::NotRunning => return UiSnapshot::not_running(),
                SkydiveState::IdleNotListening => fixtures::idle(),
                SkydiveState::Listening if self.task_uses_composer => {
                    let mut composer = fixtures::composer_work_starting();
                    composer.capture = crate::CaptureState::Active;
                    composer
                }
                SkydiveState::Listening => fixtures::listening(),
                SkydiveState::TaskRunning if self.task_uses_composer => {
                    fixtures::composer_work_starting()
                }
                SkydiveState::TaskRunning => {
                    fixtures::task_running_without_title("Drafting the report")
                }
                // A main window with nothing recognisable in it.
                SkydiveState::Unknown => {
                    let mut snapshot = fixtures::idle();
                    for window in &mut snapshot.windows {
                        window.elements.clear();
                    }
                    snapshot
                }
            };
            snapshot.complete = self.complete;
            snapshot
        }
    }

    #[derive(Clone)]
    struct MockUi {
        shared: Rc<RefCell<MockUiState>>,
        calls: Rc<RefCell<Vec<&'static str>>>,
    }

    impl MockUi {
        fn new(state: SkydiveState) -> Self {
            Self {
                shared: Rc::new(RefCell::new(MockUiState::new(state))),
                calls: Rc::new(RefCell::new(Vec::new())),
            }
        }

        fn handle(&self) -> Rc<RefCell<MockUiState>> {
            Rc::clone(&self.shared)
        }

        fn calls(&self) -> Vec<&'static str> {
            self.calls.borrow().clone()
        }
    }

    impl SkydiveUiBackend for MockUi {
        fn snapshot(&self) -> Result<UiSnapshot, UiError> {
            // A read takes this long on the test clock (zero by default).
            advance_test_clock(READ_COST.with(|cost| cost.get()));
            let mut state = self.shared.borrow_mut();
            state.advance();
            Ok(state.snapshot())
        }

        fn start_listening(&self) -> Result<(), UiError> {
            self.calls.borrow_mut().push("start_listening");
            let mut state = self.shared.borrow_mut();
            if let Some(error) = state.start_error.clone() {
                return Err(error);
            }
            if state.start_changes_state {
                state.transition_to(SkydiveState::Listening);
            }
            Ok(())
        }

        fn stop_listening(&self) -> Result<(), UiError> {
            self.calls.borrow_mut().push("stop_listening");
            let mut state = self.shared.borrow_mut();
            if let Some(error) = state.stop_error.clone() {
                return Err(error);
            }
            if state.stop_changes_state {
                state.transition_to(SkydiveState::IdleNotListening);
            }
            Ok(())
        }

        fn stop_task(&self) -> Result<(), UiError> {
            self.calls.borrow_mut().push("stop_task");
            let mut state = self.shared.borrow_mut();
            if let Some(error) = state.task_error.clone() {
                return Err(error);
            }
            plan_invoke(&state.snapshot(), InvokeAction::StopTask)?;
            if state.task_changes_state {
                let after = state.state_after_task_stop;
                state.transition_to(after);
            }
            if state.task_leaves_incomplete {
                state.complete = false;
            }
            Ok(())
        }

        fn stop_composer(&self) -> Result<(), UiError> {
            let mut state = self.shared.borrow_mut();
            plan_invoke(&state.snapshot(), InvokeAction::StopComposer)?;
            self.calls.borrow_mut().push("stop_composer");
            if let Some(error) = state.task_error.clone() {
                return Err(error);
            }
            if state.task_changes_state {
                let after = state.state_after_task_stop;
                state.transition_to(after);
            }
            Ok(())
        }
    }

    type SendCallback = Rc<dyn Fn(&ShortcutSpec)>;

    #[derive(Clone, Default)]
    struct MockSender {
        sent: Rc<RefCell<Vec<ShortcutSpec>>>,
        on_send: Option<SendCallback>,
        fail: bool,
    }

    impl MockSender {
        fn with_callback(callback: impl Fn(&ShortcutSpec) + 'static) -> Self {
            Self {
                sent: Rc::new(RefCell::new(Vec::new())),
                on_send: Some(Rc::new(callback)),
                fail: false,
            }
        }

        fn failing() -> Self {
            Self {
                fail: true,
                ..Self::default()
            }
        }

        fn sent(&self) -> Vec<ShortcutSpec> {
            self.sent.borrow().clone()
        }
    }

    impl ShortcutSender for MockSender {
        fn send(&mut self, spec: &ShortcutSpec) -> Result<(), ShortcutError> {
            self.sent.borrow_mut().push(*spec);
            if self.fail {
                return Err(ShortcutError::SendInputFailed {
                    inserted: 0,
                    expected: 4,
                    detail: "mock failure".to_string(),
                });
            }
            if let Some(callback) = &self.on_send {
                callback(spec);
            }
            Ok(())
        }
    }

    thread_local! {
        static SLEPT: RefCell<Vec<Duration>> = const { RefCell::new(Vec::new()) };
        /// Time passed on the test clock.
        static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        /// Where the test clock starts.
        static CLOCK_BASE: Instant = Instant::now();
        /// How long one UI read takes on the test clock.
        static READ_COST: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }

    fn advance_test_clock(duration: Duration) {
        CLOCK.with(|clock| clock.set(clock.get() + duration));
    }

    /// The test clock: it moves only when a pause or a UI read "takes time".
    fn test_now() -> Instant {
        CLOCK_BASE.with(|base| *base) + CLOCK.with(|clock| clock.get())
    }

    fn test_clock_elapsed() -> Duration {
        CLOCK.with(|clock| clock.get())
    }

    /// Sleeper that records the requested pause, lets that much time pass on
    /// the test clock and returns at once.
    fn recording_sleep(duration: Duration) {
        SLEPT.with(|slept| slept.borrow_mut().push(duration));
        advance_test_clock(duration);
    }

    fn slept() -> Vec<Duration> {
        SLEPT.with(|slept| slept.borrow().clone())
    }

    /// The production step and bound on the test clock, without any real
    /// waiting. A UI read takes `read_cost` on that clock.
    fn production_policy_with_read_cost(read_cost: Duration) -> SettlePolicy {
        SLEPT.with(|slept| slept.borrow_mut().clear());
        CLOCK.with(|clock| clock.set(Duration::ZERO));
        READ_COST.with(|cost| cost.set(read_cost));
        SettlePolicy::production()
            .with_sleeper(recording_sleep)
            .with_clock(test_now)
    }

    /// The production step and bound, without any real waiting.
    fn production_policy_without_waiting() -> SettlePolicy {
        production_policy_with_read_cost(Duration::ZERO)
    }

    #[test]
    fn a_slow_ui_cannot_stretch_the_wait_beyond_its_real_time_bound() {
        // Every read takes one second and the UI never changes. Counting
        // retries alone would allow 26 reads (26 s); the 2.5 s bound allows
        // three confirming reads and not a single pause.
        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().stop_changes_state = false;
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_with_read_cost(Duration::from_secs(1)));
        assert!(matches!(
            controller.stop_listening(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(ui.calls(), vec!["stop_listening"]);
        assert!(slept().is_empty());
        // One read before the Invoke, three confirming reads after it.
        assert_eq!(ui.handle().borrow().snapshots, 4);
        // The confirming wait began after the first read (1 s) and ran for
        // 3 s: the bound plus at most the one read that crossed it.
        assert_eq!(test_clock_elapsed(), Duration::from_secs(4));
        READ_COST.with(|cost| cost.set(Duration::ZERO));
    }

    #[test]
    fn the_time_a_read_took_is_taken_off_the_following_pause() {
        // Reads of 40 ms: they still start 100 ms apart, so each pause is
        // 60 ms, and the wait ends within the bound plus one read.
        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().stop_changes_state = false;
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_with_read_cost(Duration::from_millis(40)));
        assert!(matches!(
            controller.stop_listening(),
            TargetResult::Unconfirmed(_)
        ));
        let pauses = slept();
        assert_eq!(pauses.len(), 25);
        assert!(pauses
            .iter()
            .all(|pause| *pause == Duration::from_millis(60)));
        assert_eq!(ui.handle().borrow().snapshots, 27);
        // 40 ms for the read before the Invoke, then 2.5 s plus the last read.
        assert_eq!(test_clock_elapsed(), Duration::from_millis(40 + 2_500 + 40));

        // A read as long as the step leaves no pause at all.
        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().settle_delay_snapshots = 3;
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_with_read_cost(Duration::from_millis(100)));
        assert_eq!(controller.stop_listening(), TargetResult::Confirmed);
        assert!(slept().is_empty());
        READ_COST.with(|cost| cost.set(Duration::ZERO));
    }

    #[test]
    fn the_production_policy_measures_real_time() {
        // No injected clock: a sleeper that really waits ends the wait by
        // the real-time bound, well before the retry count is used up.
        fn short_sleep(_: Duration) {
            std::thread::sleep(Duration::from_millis(30));
        }
        let policy = SettlePolicy::new(Duration::from_millis(1), Duration::from_millis(120))
            .with_sleeper(short_sleep);
        assert_eq!(policy.max_retries(), 120);
        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().stop_changes_state = false;
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(policy);
        let started = Instant::now();
        assert!(matches!(
            controller.stop_listening(),
            TargetResult::Unconfirmed(_)
        ));
        let reads = ui.handle().borrow().snapshots;
        // 120 ms of 30 ms pauses is about four retries, never 120.
        assert!((2..=8).contains(&reads), "{reads} reads");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn production_settle_policy_is_100_ms_steps_for_at_most_2500_ms() {
        let policy = SettlePolicy::default();
        assert_eq!(policy.step(), Duration::from_millis(100));
        assert_eq!(policy.total(), Duration::from_millis(2_500));
        assert_eq!(policy.max_retries(), 25);
        assert_eq!(SettlePolicy::immediate().max_retries(), 0);
        assert_eq!(
            SettlePolicy::new(Duration::ZERO, Duration::from_secs(1)).max_retries(),
            0
        );
        let controller = SkydiveController::new(
            MockUi::new(SkydiveState::IdleNotListening),
            MockSender::default(),
            ExecutionMode::Live,
        );
        assert_eq!(controller.settle_policy().max_retries(), 25);
        // Starting to listen (and launching) gets 6 s in 200 ms steps.
        for policy in [
            SettlePolicy::listening_start(),
            controller.start_settle_policy(),
            controller.launch_settle_policy(),
        ] {
            assert_eq!(policy.step(), Duration::from_millis(200));
            assert_eq!(policy.total(), Duration::from_millis(6_000));
            assert_eq!(policy.max_retries(), 30);
        }
    }

    /// The default policies on the test clock, without any real waiting.
    fn default_controller_on_test_clock(ui: MockUi) -> SkydiveController<MockUi, MockSender> {
        SLEPT.with(|slept| slept.borrow_mut().clear());
        CLOCK.with(|clock| clock.set(Duration::ZERO));
        READ_COST.with(|cost| cost.set(Duration::ZERO));
        let on_test_clock =
            |policy: SettlePolicy| policy.with_sleeper(recording_sleep).with_clock(test_now);
        let controller = SkydiveController::new(ui, MockSender::default(), ExecutionMode::Live);
        let (stop, start, launch) = (
            controller.settle_policy(),
            controller.start_settle_policy(),
            controller.launch_settle_policy(),
        );
        controller
            .with_settle_policy(on_test_clock(stop))
            .with_start_settle_policy(on_test_clock(start))
            .with_launch_settle_policy(on_test_clock(launch))
    }

    #[test]
    fn a_start_that_takes_four_seconds_is_confirmed_and_a_stop_keeps_the_short_bound() {
        // Skydive shows "Listening" 4 s after the Invoke (20 reads of 200 ms):
        // confirmed, where the 2.5 s bound used to give up.
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        ui.handle().borrow_mut().settle_delay_snapshots = 20;
        let mut controller = default_controller_on_test_clock(ui.clone());
        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert_eq!(slept(), vec![Duration::from_millis(200); 20]);
        assert_eq!(test_clock_elapsed(), Duration::from_secs(4));

        // Never listening: the wait ends after 6 s, with the one Invoke.
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        ui.handle().borrow_mut().start_changes_state = false;
        let mut controller = default_controller_on_test_clock(ui.clone());
        assert!(matches!(
            controller.start_listening(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert_eq!(test_clock_elapsed(), Duration::from_secs(6));

        // A stop that never takes effect still gives up after 2.5 s.
        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().stop_changes_state = false;
        let mut controller = default_controller_on_test_clock(ui.clone());
        assert!(matches!(
            controller.stop_listening(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(test_clock_elapsed(), Duration::from_millis(2_500));
    }

    #[test]
    fn start_is_confirmed_when_the_ui_settles_late_and_is_invoked_only_once() {
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        ui.handle().borrow_mut().settle_delay_snapshots = 3;
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_without_waiting());
        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert_eq!(ui.calls(), vec!["start_listening"]);
        // Three reads still showed the old state, so three pauses of 100 ms.
        assert_eq!(slept(), vec![Duration::from_millis(100); 3]);
    }

    #[test]
    fn stop_and_task_stop_are_confirmed_when_the_ui_settles_late() {
        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().settle_delay_snapshots = 5;
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_without_waiting());
        assert_eq!(controller.stop_listening(), TargetResult::Confirmed);
        assert_eq!(ui.calls(), vec!["stop_listening"]);
        assert_eq!(slept().len(), 5);

        let ui = MockUi::new(SkydiveState::TaskRunning);
        ui.handle().borrow_mut().settle_delay_snapshots = 24;
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_without_waiting());
        assert_eq!(controller.stop_task(), TargetResult::Confirmed);
        assert_eq!(ui.calls(), vec!["stop_task"]);
        assert_eq!(slept().len(), 24);
    }

    #[test]
    fn waiting_is_bounded_and_never_repeats_the_operation() {
        // The UI never changes: the wait ends after exactly 2.5 s worth of
        // 100 ms steps and the result is Unconfirmed, with a single Invoke.
        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().stop_changes_state = false;
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_without_waiting());
        assert!(matches!(
            controller.stop_listening(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(ui.calls(), vec!["stop_listening"]);
        let pauses = slept();
        assert_eq!(pauses.len(), 25);
        assert_eq!(
            pauses.iter().sum::<Duration>(),
            Duration::from_millis(2_500)
        );
        // One read before the Invoke, one right after it, 25 retries.
        assert_eq!(ui.handle().borrow().snapshots, 27);

        // One step too late for the bound: still Unconfirmed.
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        ui.handle().borrow_mut().settle_delay_snapshots = 26;
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_without_waiting());
        assert!(matches!(
            controller.start_listening(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert_eq!(slept().len(), 25);
    }

    #[test]
    fn an_unreadable_state_while_waiting_is_read_again_not_acted_on() {
        // After the Invoke the window is unreadable (incomplete snapshot,
        // state Unknown) for three reads, then shows the idle window.
        let ui = MockUi::new(SkydiveState::TaskRunning);
        {
            let handle = ui.handle();
            let mut state = handle.borrow_mut();
            state.task_leaves_incomplete = true;
            state.settle_delay_snapshots = 3;
        }
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_without_waiting());
        assert_eq!(controller.stop_task(), TargetResult::Confirmed);
        assert_eq!(ui.calls(), vec!["stop_task"]);
        assert_eq!(slept().len(), 3);

        // Unreadable for the whole bound: never Confirmed, still one Invoke.
        let ui = MockUi::new(SkydiveState::TaskRunning);
        {
            let handle = ui.handle();
            let mut state = handle.borrow_mut();
            state.task_leaves_incomplete = true;
            state.task_changes_state = false;
        }
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_without_waiting());
        assert!(matches!(
            controller.stop_task(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(ui.calls(), vec!["stop_task"]);
        assert_eq!(slept().len(), 25);
    }

    #[test]
    fn dry_run_and_refused_operations_never_wait() {
        for state in [
            SkydiveState::IdleNotListening,
            SkydiveState::Listening,
            SkydiveState::TaskRunning,
            SkydiveState::Unknown,
        ] {
            let ui = MockUi::new(state);
            let mut controller =
                SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::DryRun)
                    .with_settle_policy(production_policy_without_waiting());
            controller.start_listening();
            controller.stop_listening();
            controller.stop_task();
            assert!(ui.calls().is_empty(), "state {state}");
            assert!(slept().is_empty(), "state {state}");
        }
        // Live, but every operation is refused from the Unknown state.
        let ui = MockUi::new(SkydiveState::Unknown);
        let mut controller =
            SkydiveController::new(ui.clone(), MockSender::default(), ExecutionMode::Live)
                .with_settle_policy(production_policy_without_waiting());
        assert!(matches!(
            controller.start_listening(),
            TargetResult::Rejected(_)
        ));
        assert!(matches!(
            controller.stop_listening(),
            TargetResult::Rejected(_)
        ));
        assert!(matches!(controller.stop_task(), TargetResult::Rejected(_)));
        assert!(ui.calls().is_empty());
        assert!(slept().is_empty());
    }

    #[test]
    fn launch_waits_for_the_window_then_starts_listening_once() {
        // The window appears four reads after the shortcut.
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let sender = MockSender::with_callback(move |_| {
            shared.borrow_mut().deferred = Some((SkydiveState::IdleNotListening, 4));
        });
        let mut controller = SkydiveController::from_config_shortcut(
            ui.clone(),
            sender.clone(),
            ExecutionMode::Live,
            Some("Ctrl+Alt+S"),
        )
        .expect("valid shortcut")
        .with_settle_policy(production_policy_without_waiting());
        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert_eq!(sender.sent().len(), 1);
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert_eq!(slept().len(), 4);
        assert_eq!(ui.handle().borrow().state, SkydiveState::Listening);
    }

    #[test]
    fn launch_that_opens_skydive_already_listening_is_confirmed_without_an_invoke() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let sender = MockSender::with_callback(move |_| {
            shared.borrow_mut().deferred = Some((SkydiveState::Listening, 2));
        });
        let mut controller = SkydiveController::from_config_shortcut(
            ui.clone(),
            sender.clone(),
            ExecutionMode::Live,
            Some("Ctrl+Alt+S"),
        )
        .expect("valid shortcut")
        .with_settle_policy(production_policy_without_waiting());
        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert_eq!(sender.sent().len(), 1);
        // Nothing was invoked: a second toggle would have stopped listening.
        assert!(ui.calls().is_empty());
        assert_eq!(slept().len(), 2);
    }

    #[test]
    fn launch_that_never_shows_a_window_is_unconfirmed_after_the_bound() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let mut controller = SkydiveController::from_config_shortcut(
            ui.clone(),
            sender.clone(),
            ExecutionMode::Live,
            Some("Ctrl+Alt+S"),
        )
        .expect("valid shortcut")
        .with_settle_policy(production_policy_without_waiting());
        assert!(matches!(
            controller.start_listening(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(sender.sent().len(), 1);
        assert!(ui.calls().is_empty());
        assert_eq!(slept().len(), 25);
    }

    #[test]
    fn standby_sends_only_the_configured_launch_shortcut() {
        let ui = MockUi::new(SkydiveState::Unknown);
        ui.handle().borrow_mut().standby = true;

        let sender = MockSender::default();
        let mut unconfigured =
            immediate_controller(ui.clone(), sender.clone(), ExecutionMode::Live);
        assert!(matches!(
            unconfigured.start_listening(),
            TargetResult::Rejected(_)
        ));
        assert!(sender.sent().is_empty());

        let mut configured = immediate_from_config(
            ui.clone(),
            sender.clone(),
            ExecutionMode::Live,
            Some("Ctrl+Alt+S"),
        )
        .expect("valid shortcut");
        assert!(matches!(
            configured.start_listening(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(sender.sent().len(), 1);
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn idle_start_transitions_to_listening_and_confirms() {
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        assert_eq!(controller.state(), SkydiveState::IdleNotListening);

        let result = controller.start_listening();
        assert_eq!(result, TargetResult::Confirmed);
        assert_eq!(controller.state(), SkydiveState::Listening);
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert_eq!(controller.intent_log().len(), 1);
        assert_eq!(controller.intent_log()[0].action, "start_listening");
        assert_eq!(
            controller.intent_log()[0].state_before,
            SkydiveState::IdleNotListening
        );
        assert!(!controller.intent_log()[0].dry_run);
        assert_eq!(controller.intent_log()[0].result, TargetResult::Confirmed);
    }

    #[test]
    fn listening_stop_transitions_to_idle_and_confirms() {
        let ui = MockUi::new(SkydiveState::Listening);
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        assert_eq!(
            controller.listening_state(controller.state()),
            ListeningState::On
        );

        let result = controller.stop_listening();
        assert_eq!(result, TargetResult::Confirmed);
        assert_eq!(controller.state(), SkydiveState::IdleNotListening);
        assert_eq!(ui.calls(), vec!["stop_listening"]);
        assert_eq!(controller.intent_log()[0].action, "stop_listening");
    }

    #[test]
    fn already_listening_start_is_rejected_without_any_toggle() {
        let ui = MockUi::new(SkydiveState::Listening);
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Rejected(ref why) if why.contains("already listening"))
        );
        assert!(ui.calls().is_empty());
        assert_eq!(controller.state(), SkydiveState::Listening);
    }

    #[test]
    fn idle_stop_is_rejected_without_any_toggle() {
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let result = controller.stop_listening();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("not listening")));
        assert!(ui.calls().is_empty());
        assert_eq!(controller.state(), SkydiveState::IdleNotListening);
    }

    #[test]
    fn unknown_state_is_never_acted_on() {
        let ui = MockUi::new(SkydiveState::Unknown);
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);

        let result = controller.start_listening();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("unknown")));
        let result = controller.stop_listening();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("unknown")));
        let result = controller.stop_task();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("unknown")));

        assert!(
            ui.calls().is_empty(),
            "no UI action may be performed in Unknown"
        );
        assert_eq!(controller.intent_log().len(), 3);
        assert!(controller
            .intent_log()
            .iter()
            .all(|record| matches!(record.result, TargetResult::Rejected(_))));
    }

    #[test]
    fn unreadable_ui_snapshot_is_treated_as_unknown() {
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        ui.handle().borrow_mut().complete = false;
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        assert_eq!(controller.state(), SkydiveState::Unknown);
        assert!(matches!(
            controller.start_listening(),
            TargetResult::Rejected(_)
        ));
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn dry_run_logs_intents_without_any_real_operation() {
        let idle_ui = MockUi::new(SkydiveState::IdleNotListening);
        let mut controller = immediate_controller(
            idle_ui.clone(),
            MockSender::default(),
            ExecutionMode::DryRun,
        );
        let result = controller.start_listening();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("dry-run")));
        assert!(idle_ui.calls().is_empty());
        assert_eq!(controller.state(), SkydiveState::IdleNotListening);
        assert_eq!(controller.intent_log().len(), 1);
        assert!(controller.intent_log()[0].dry_run);

        let listening_ui = MockUi::new(SkydiveState::Listening);
        let mut controller = immediate_controller(
            listening_ui.clone(),
            MockSender::default(),
            ExecutionMode::DryRun,
        );
        let result = controller.stop_listening();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("dry-run")));
        assert!(listening_ui.calls().is_empty());
        assert_eq!(controller.state(), SkydiveState::Listening);

        let task_ui = MockUi::new(SkydiveState::TaskRunning);
        let mut controller = immediate_controller(
            task_ui.clone(),
            MockSender::default(),
            ExecutionMode::DryRun,
        );
        let result = controller.stop_task();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("dry-run")));
        assert!(task_ui.calls().is_empty());
        assert_eq!(controller.state(), SkydiveState::TaskRunning);
        assert!(controller.intent_log().iter().all(|record| record.dry_run));
    }

    #[test]
    fn task_running_allows_only_stop_task_and_keeps_operations_separate() {
        let ui = MockUi::new(SkydiveState::TaskRunning);
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        assert_eq!(
            controller.listening_state(controller.state()),
            ListeningState::Unknown
        );
        assert!(controller.is_task_running(controller.state()));

        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Rejected(ref why) if why.contains("task is running"))
        );
        let result = controller.stop_listening();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("unverified")));
        assert!(ui.calls().is_empty());

        let result = controller.stop_task();
        assert_eq!(result, TargetResult::Confirmed);
        assert_eq!(ui.calls(), vec!["stop_task"]);
        assert_eq!(
            controller.intent_log().last().map(|record| record.action),
            Some("stop_task")
        );
        assert_eq!(controller.state(), SkydiveState::IdleNotListening);
    }

    #[test]
    fn task_stop_can_be_confirmed_when_the_voice_session_remains_open() {
        let ui = MockUi::new(SkydiveState::TaskRunning);
        ui.handle().borrow_mut().state_after_task_stop = SkydiveState::Listening;
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        assert_eq!(controller.stop_task(), TargetResult::Confirmed);
        assert_eq!(controller.state(), SkydiveState::Listening);
        assert_eq!(ui.calls(), vec!["stop_task"]);
    }

    #[test]
    fn composer_work_stop_is_invoked_once_and_confirms_idle_or_listening() {
        for after in [SkydiveState::IdleNotListening, SkydiveState::Listening] {
            let ui = MockUi::new(SkydiveState::TaskRunning);
            {
                let handle = ui.handle();
                let mut state = handle.borrow_mut();
                state.task_uses_composer = true;
                state.state_after_task_stop = after;
            }
            let mut controller =
                immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
            assert_eq!(controller.state(), SkydiveState::TaskRunning);
            assert_eq!(controller.stop_task(), TargetResult::Confirmed);
            assert_eq!(controller.state(), after);
            assert_eq!(ui.calls(), vec!["stop_task"]);
        }
    }

    #[test]
    fn smart_press_stops_the_same_composer_across_a_capture_flip() {
        for (before, after) in [
            (SkydiveState::Listening, SkydiveState::TaskRunning),
            (SkydiveState::TaskRunning, SkydiveState::Listening),
        ] {
            let ui = MockUi::new(before);
            ui.handle().borrow_mut().task_uses_composer = true;
            let mut controller =
                immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
            assert_eq!(controller.state(), before);
            ui.handle().borrow_mut().state = after;
            assert_eq!(
                controller.stop_from_single_press(before, true),
                (after, TargetResult::Confirmed)
            );
            assert_eq!(ui.calls(), vec!["stop_composer"]);
        }
    }

    #[test]
    fn smart_composer_stop_never_retargets_or_retries_after_dispatch() {
        let ui = MockUi::new(SkydiveState::TaskRunning);
        ui.handle().borrow_mut().task_uses_composer = true;
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let before = controller.state();
        ui.handle().borrow_mut().task_uses_composer = false;
        assert!(matches!(
            controller.stop_from_single_press(before, true).1,
            TargetResult::Rejected(_)
        ));
        assert!(ui.calls().is_empty());

        {
            let handle = ui.handle();
            let mut state = handle.borrow_mut();
            state.task_uses_composer = true;
            state.state_after_task_stop = SkydiveState::Listening;
        }
        let before = controller.state();
        assert!(matches!(
            controller.stop_from_single_press(before, true).1,
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(ui.calls(), vec!["stop_composer"]);
    }

    #[test]
    fn task_stop_is_rejected_when_no_task_is_running() {
        for state in [
            SkydiveState::IdleNotListening,
            SkydiveState::Listening,
            SkydiveState::NotRunning,
        ] {
            let ui = MockUi::new(state);
            let mut controller =
                immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
            let result = controller.stop_task();
            assert!(
                matches!(result, TargetResult::Rejected(ref why) if why.contains("no Skydive task")),
                "state {state}"
            );
            assert!(ui.calls().is_empty(), "state {state}");
        }
    }

    #[test]
    fn start_and_stop_are_unconfirmed_when_state_does_not_change() {
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        ui.handle().borrow_mut().start_changes_state = false;
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let result = controller.start_listening();
        assert!(matches!(result, TargetResult::Unconfirmed(ref why) if why.contains("Mic button")));
        assert_eq!(controller.state(), SkydiveState::IdleNotListening);

        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().stop_changes_state = false;
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let result = controller.stop_listening();
        assert!(
            matches!(result, TargetResult::Unconfirmed(ref why) if why.contains("Stop button"))
        );
        assert_eq!(controller.state(), SkydiveState::Listening);
    }

    #[test]
    fn task_stop_is_unconfirmed_when_task_keeps_running_or_state_is_unknown() {
        let ui = MockUi::new(SkydiveState::TaskRunning);
        ui.handle().borrow_mut().task_changes_state = false;
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let result = controller.stop_task();
        assert!(
            matches!(result, TargetResult::Unconfirmed(ref why) if why.contains("still appears to be running"))
        );
        assert_eq!(controller.state(), SkydiveState::TaskRunning);

        // After the stop, the UI becomes unreadable: must be Unconfirmed, not Confirmed.
        let ui = MockUi::new(SkydiveState::TaskRunning);
        ui.handle().borrow_mut().task_leaves_incomplete = true;
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let result = controller.stop_task();
        assert!(
            matches!(result, TargetResult::Unconfirmed(ref why) if why.contains("cannot be confirmed"))
        );
        assert_eq!(controller.state(), SkydiveState::Unknown);
    }

    #[test]
    fn missing_element_rejects_without_guessing() {
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        ui.handle().borrow_mut().start_error = Some(UiError::ElementMissing {
            element: SkydiveElement::Mic,
            why: "no visible, enabled element".to_string(),
        });
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let result = controller.start_listening();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("not found")));
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert_eq!(controller.state(), SkydiveState::IdleNotListening);
    }

    #[test]
    fn ambiguous_element_rejects_without_guessing() {
        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().stop_error = Some(UiError::ElementAmbiguous {
            element: SkydiveElement::Stop,
            matches: 2,
        });
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let result = controller.stop_listening();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("ambiguous")));
        assert_eq!(controller.state(), SkydiveState::Listening);
    }

    #[test]
    fn not_running_without_configured_shortcut_returns_configuration_error() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let mut controller = immediate_controller(ui.clone(), sender.clone(), ExecutionMode::Live);
        assert!(controller.launch_shortcut().is_none());

        let result = controller.start_listening();
        assert!(matches!(
            result,
            TargetResult::Rejected(ref why) if why.contains("no launch shortcut is configured")
        ));
        assert!(sender.sent().is_empty());
        assert!(ui.calls().is_empty());
        assert_eq!(controller.state(), SkydiveState::NotRunning);
    }

    #[test]
    fn not_running_with_configured_shortcut_launches_then_starts_listening() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let handle = ui.handle();
        let sender = MockSender::with_callback(move |_| {
            handle.borrow_mut().state = SkydiveState::IdleNotListening;
        });
        let spec = ShortcutSpec::parse("Alt+Shift+J").expect("valid custom shortcut");
        let mut controller = immediate_controller(ui.clone(), sender.clone(), ExecutionMode::Live)
            .with_launch_shortcut(Some(spec));

        let result = controller.start_listening();
        assert_eq!(result, TargetResult::Confirmed);
        assert_eq!(sender.sent(), vec![spec]);
        assert_eq!(sender.sent()[0].canonical_string(), "Alt+Shift+J");
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert_eq!(controller.state(), SkydiveState::Listening);
        let log = controller.intent_log();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].action, "start_listening");
        assert_eq!(log[0].state_before, SkydiveState::IdleNotListening);
        assert_eq!(log[0].shortcut.as_deref(), Some("Alt+Shift+J"));
        assert_eq!(log[0].result, TargetResult::Confirmed);
    }

    #[test]
    fn not_running_launch_in_dry_run_sends_nothing() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let spec = ShortcutSpec::parse("Ctrl+Alt+Space").expect("valid");
        let mut controller =
            immediate_controller(ui.clone(), sender.clone(), ExecutionMode::DryRun)
                .with_launch_shortcut(Some(spec));
        let result = controller.start_listening();
        assert!(matches!(result, TargetResult::Rejected(ref why) if why.contains("dry-run")));
        assert!(sender.sent().is_empty());
        assert!(ui.calls().is_empty());
        assert!(controller.intent_log()[0].dry_run);
        assert_eq!(
            controller.intent_log()[0].shortcut.as_deref(),
            Some("Ctrl+Alt+Space")
        );
    }

    #[test]
    fn launch_shortcut_failure_is_rejected() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::failing();
        let spec = ShortcutSpec::parse("Ctrl+Space").expect("valid");
        let mut controller = immediate_controller(ui.clone(), sender.clone(), ExecutionMode::Live)
            .with_launch_shortcut(Some(spec));
        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Rejected(ref why) if why.contains("failed to send"))
        );
        assert_eq!(sender.sent().len(), 1);
        assert!(ui.calls().is_empty());
        assert_eq!(controller.state(), SkydiveState::NotRunning);
    }

    #[test]
    fn launch_sent_but_app_not_ready_is_unconfirmed() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let spec = ShortcutSpec::parse("Ctrl+Space").expect("valid");
        let mut controller = immediate_controller(ui.clone(), sender.clone(), ExecutionMode::Live)
            .with_launch_shortcut(Some(spec));
        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Unconfirmed(ref why) if why.contains("retry when the window is idle"))
        );
        assert_eq!(sender.sent().len(), 1);
        assert!(ui.calls().is_empty());
        assert_eq!(controller.state(), SkydiveState::NotRunning);
    }

    #[test]
    fn from_config_shortcut_validates_user_setting() {
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        let controller = immediate_from_config(
            ui.clone(),
            MockSender::default(),
            ExecutionMode::Live,
            Some("  Ctrl+Shift+S "),
        )
        .expect("valid setting");
        assert_eq!(
            controller
                .launch_shortcut()
                .map(|spec| spec.canonical_string()),
            Some("Ctrl+Shift+S".to_string())
        );

        let controller =
            immediate_from_config(ui.clone(), MockSender::default(), ExecutionMode::Live, None)
                .expect("unset setting");
        assert!(controller.launch_shortcut().is_none());

        let controller = immediate_from_config(
            ui.clone(),
            MockSender::default(),
            ExecutionMode::Live,
            Some("   "),
        )
        .expect("blank setting means unset");
        assert!(controller.launch_shortcut().is_none());

        let error = SkydiveController::<MockUi, MockSender>::from_config_shortcut(
            ui,
            MockSender::default(),
            ExecutionMode::Live,
            Some("Ctrl+"),
        )
        .err()
        .expect("invalid setting is rejected");
        assert!(matches!(error, ShortcutError::InvalidSyntax(_)));
    }

    #[test]
    fn set_launch_shortcut_round_trip() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let mut controller = immediate_controller(ui, MockSender::default(), ExecutionMode::Live);
        let spec = ShortcutSpec::parse("Win+Alt+K").expect("valid");
        controller.set_launch_shortcut(Some(spec));
        assert_eq!(controller.launch_shortcut(), Some(spec));
        controller.set_launch_shortcut(None);
        assert!(controller.launch_shortcut().is_none());
    }

    #[test]
    fn listen_guard_stops_app_owned_session_through_controller() {
        let ui = MockUi::new(SkydiveState::Listening);
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let mut guard = ListenGuard::new();
        guard.note_listening_started(TxId::HardwareSerial("TX100000000001".to_string()));

        let event = guard.on_trigger(GuardTrigger::TxDisconnected, &mut controller);
        assert_eq!(
            event,
            GuardEvent::StopConfirmed {
                trigger: GuardTrigger::TxDisconnected,
                target: "Skydive".to_string(),
            }
        );
        assert_eq!(ui.calls(), vec!["stop_listening"]);
        assert_eq!(controller.state(), SkydiveState::IdleNotListening);
        assert!(!guard.is_owned());
    }

    #[test]
    fn listen_guard_warns_when_controller_cannot_confirm_stop() {
        let ui = MockUi::new(SkydiveState::Listening);
        ui.handle().borrow_mut().stop_changes_state = false;
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let mut guard = ListenGuard::new();
        guard.note_listening_started(TxId::ManualBinding("manual-tx".to_string()));

        let event = guard.on_trigger(GuardTrigger::RxDisconnected, &mut controller);
        assert!(event.is_warning());
        assert!(matches!(
            event,
            GuardEvent::StopUnconfirmed { ref target, .. } if target == "Skydive"
        ));
        assert!(guard.is_owned());
        assert_eq!(ui.calls(), vec!["stop_listening"]);
        assert_eq!(controller.state(), SkydiveState::Listening);
    }

    #[test]
    fn listen_guard_does_nothing_in_unknown_state() {
        let ui = MockUi::new(SkydiveState::Unknown);
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let mut guard = ListenGuard::new();
        guard.note_listening_started(TxId::HardwareSerial("TX100000000001".to_string()));

        let event = guard.on_trigger(GuardTrigger::AppExit, &mut controller);
        assert!(matches!(event, GuardEvent::NoOp { .. }));
        assert!(ui.calls().is_empty());
        assert!(guard.is_owned());
    }

    #[test]
    fn listen_guard_leaves_externally_started_session_untouched() {
        let ui = MockUi::new(SkydiveState::Listening);
        let mut controller =
            immediate_controller(ui.clone(), MockSender::default(), ExecutionMode::Live);
        let mut guard = ListenGuard::new();
        let event = guard.on_trigger(GuardTrigger::RxDisconnected, &mut controller);
        assert!(matches!(event, GuardEvent::NoOp { .. }));
        assert!(ui.calls().is_empty());
        assert_eq!(controller.state(), SkydiveState::Listening);
    }

    struct ScriptedLaunchUi {
        queue: Rc<RefCell<std::collections::VecDeque<UiSnapshot>>>,
        fallback: Rc<RefCell<UiSnapshot>>,
        start_after: Rc<RefCell<Option<Vec<UiSnapshot>>>>,
        calls: Rc<RefCell<Vec<&'static str>>>,
        snapshots: Rc<RefCell<usize>>,
    }

    impl ScriptedLaunchUi {
        fn new(initial: UiSnapshot) -> Self {
            Self {
                queue: Rc::new(RefCell::new(std::collections::VecDeque::new())),
                fallback: Rc::new(RefCell::new(initial)),
                start_after: Rc::new(RefCell::new(None)),
                calls: Rc::new(RefCell::new(Vec::new())),
                snapshots: Rc::new(RefCell::new(0)),
            }
        }

        fn enqueue(&self, frames: Vec<UiSnapshot>) {
            let mut queue = self.queue.borrow_mut();
            queue.clear();
            for frame in frames {
                queue.push_back(frame);
            }
        }

        fn on_start_listening(&self, frames: Vec<UiSnapshot>) {
            *self.start_after.borrow_mut() = Some(frames);
        }

        fn calls(&self) -> Vec<&'static str> {
            self.calls.borrow().clone()
        }

        fn snapshots(&self) -> usize {
            *self.snapshots.borrow()
        }
    }

    impl SkydiveUiBackend for ScriptedLaunchUi {
        fn snapshot(&self) -> Result<UiSnapshot, UiError> {
            *self.snapshots.borrow_mut() += 1;
            if let Some(next) = self.queue.borrow_mut().pop_front() {
                *self.fallback.borrow_mut() = next.clone();
                return Ok(next);
            }
            Ok(self.fallback.borrow().clone())
        }

        fn start_listening(&self) -> Result<(), UiError> {
            self.calls.borrow_mut().push("start_listening");
            if let Some(frames) = self.start_after.borrow_mut().take() {
                self.enqueue(frames);
            }
            Ok(())
        }

        fn stop_listening(&self) -> Result<(), UiError> {
            self.calls.borrow_mut().push("stop_listening");
            Ok(())
        }

        fn stop_task(&self) -> Result<(), UiError> {
            self.calls.borrow_mut().push("stop_task");
            Ok(())
        }

        fn stop_composer(&self) -> Result<(), UiError> {
            self.calls.borrow_mut().push("stop_composer");
            Ok(())
        }
    }

    struct CallbackSender {
        sent: Rc<RefCell<Vec<String>>>,
        on_send: Box<dyn FnMut()>,
    }

    impl CallbackSender {
        fn new(on_send: impl FnMut() + 'static) -> (Self, Rc<RefCell<Vec<String>>>) {
            let sent = Rc::new(RefCell::new(Vec::new()));
            (
                Self {
                    sent: Rc::clone(&sent),
                    on_send: Box::new(on_send),
                },
                sent,
            )
        }
    }

    impl ShortcutSender for CallbackSender {
        fn send(&mut self, spec: &ShortcutSpec) -> Result<(), ShortcutError> {
            self.sent.borrow_mut().push(spec.canonical_string());
            (self.on_send)();
            Ok(())
        }
    }

    #[test]
    fn launch_shortcut_waits_past_all_stop_only_task_frames_until_listening() {
        let mut untitled_pill = fixtures::listening();
        untitled_pill.capture = crate::CaptureState::Inactive;
        untitled_pill.windows[1]
            .elements
            .retain(|element| element.automation_id.as_deref() != Some("Title"));
        let empty_pill = fixtures::task_running("");
        let composer_stop = fixtures::composer_work_starting();
        let mut composer_close = fixtures::idle();
        composer_close.windows[0]
            .elements
            .retain(|element| element.automation_id.as_deref() != Some("Mic"));
        composer_close.windows[0]
            .elements
            .push(crate::uia::UiElementSnapshot::from_raw(
                crate::uia::RawElement {
                    name: "Stop and hide composer".to_string(),
                    automation_id: "Close".to_string(),
                    class_name: "Button".to_string(),
                    framework_id: "XAML".to_string(),
                    control_type: 50000,
                    is_enabled: Some(true),
                    is_offscreen: Some(false),
                    is_invokable: Some(true),
                },
            ));
        let composer_mic = fixtures::composer_voice("Stop Skydive", crate::CaptureState::Inactive);

        for (label, transient) in [
            ("untitled pill", untitled_pill),
            ("empty pill", empty_pill),
            ("composer Stop", composer_stop),
            ("composer Close", composer_close),
            ("composer Mic Stop Skydive", composer_mic),
        ] {
            let ui = ScriptedLaunchUi::new(UiSnapshot::not_running());
            let ui_queue = Rc::clone(&ui.queue);
            let transient_clone = transient.clone();
            let (sender, sent) = CallbackSender::new(move || {
                let mut q = ui_queue.borrow_mut();
                q.push_back(transient_clone.clone());
                q.push_back(fixtures::listening());
            });
            let spec = ShortcutSpec::parse("Ctrl+Shift+Space").expect("valid");
            let mut controller = SkydiveController::new(ui, sender, ExecutionMode::Live)
                .with_settle_policy(
                    SettlePolicy::new(Duration::from_millis(10), Duration::from_millis(40))
                        .with_sleeper(|_| {}),
                )
                .with_launch_shortcut(Some(spec));
            let result = controller.start_listening();
            assert_eq!(result, TargetResult::Confirmed, "{label}");
            assert_eq!(sent.borrow().len(), 1, "{label}: shortcut sent once");
            assert!(
                controller.ui().calls().is_empty(),
                "{label}: no Mic invoke when shortcut already reached Listening"
            );
            let confirmed = controller
                .take_confirmed_launch_listening()
                .expect("confirmed launch listening report");
            assert_eq!(confirmed.state, SkydiveState::Listening, "{label}");
            assert!(
                controller.take_confirmed_launch_listening().is_none(),
                "{label}: take is single-use"
            );
        }
    }

    #[test]
    fn launch_shortcut_waits_past_stop_only_frame_then_invokes_mic_once_when_idle() {
        let ui = ScriptedLaunchUi::new(UiSnapshot::not_running());
        ui.on_start_listening(vec![fixtures::listening()]);
        let ui_queue = Rc::clone(&ui.queue);
        let (sender, sent) = CallbackSender::new(move || {
            let mut q = ui_queue.borrow_mut();
            q.push_back(fixtures::composer_work_starting());
            q.push_back(fixtures::idle());
        });
        let spec = ShortcutSpec::parse("Ctrl+Shift+Space").expect("valid");
        let mut controller = SkydiveController::new(ui, sender, ExecutionMode::Live)
            .with_settle_policy(
                SettlePolicy::new(Duration::from_millis(10), Duration::from_millis(40))
                    .with_sleeper(|_| {}),
            )
            .with_launch_shortcut(Some(spec));

        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert_eq!(sent.borrow().len(), 1);
        assert_eq!(controller.ui().calls(), vec!["start_listening"]);
        assert_eq!(
            controller.intent_log().last().map(|r| r.state_before),
            Some(SkydiveState::IdleNotListening)
        );
        let confirmed = controller
            .take_confirmed_launch_listening()
            .expect("confirmed launch listening via Idle->Mic");
        assert_eq!(confirmed.state, SkydiveState::Listening);
    }

    #[test]
    fn launch_shortcut_stops_immediately_on_explicit_running_task_without_invoking() {
        let ui = ScriptedLaunchUi::new(UiSnapshot::not_running());
        let ui_queue = Rc::clone(&ui.queue);
        let (sender, sent) = CallbackSender::new(move || {
            let mut q = ui_queue.borrow_mut();
            q.push_back(fixtures::task_running_without_title("secret task"));
            // Should never be reached because explicit TaskRunning stops waiting immediately.
            q.push_back(fixtures::listening());
        });
        let spec = ShortcutSpec::parse("Ctrl+Shift+Space").expect("valid");
        let mut controller = SkydiveController::new(ui, sender, ExecutionMode::Live)
            .with_settle_policy(
                SettlePolicy::new(Duration::from_millis(10), Duration::from_millis(40))
                    .with_sleeper(|_| {}),
            )
            .with_launch_shortcut(Some(spec));

        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Unconfirmed(ref why) if why.contains("TaskRunning"))
        );
        assert_eq!(sent.borrow().len(), 1);
        assert!(controller.ui().calls().is_empty());
        // 1 initial NotRunning read + 1 explicit TaskRunning read (stopped immediately).
        assert_eq!(controller.ui().snapshots(), 2);
        assert!(controller.take_confirmed_launch_listening().is_none());
    }

    #[test]
    fn launch_shortcut_times_out_unconfirmed_when_stop_only_frame_never_settles() {
        let ui = ScriptedLaunchUi::new(UiSnapshot::not_running());
        let ui_queue = Rc::clone(&ui.queue);
        let (sender, sent) = CallbackSender::new(move || {
            let mut q = ui_queue.borrow_mut();
            q.push_back(fixtures::composer_work_starting());
        });
        let spec = ShortcutSpec::parse("Ctrl+Shift+Space").expect("valid");
        let mut controller = SkydiveController::new(ui, sender, ExecutionMode::Live)
            .with_settle_policy(
                SettlePolicy::new(Duration::from_millis(10), Duration::from_millis(20))
                    .with_sleeper(|_| {}),
            )
            .with_launch_shortcut(Some(spec));

        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Unconfirmed(ref why) if why.contains("TaskRunning"))
        );
        assert_eq!(sent.borrow().len(), 1);
        assert!(controller.ui().calls().is_empty());
        assert!(controller.take_confirmed_launch_listening().is_none());
    }

    #[test]
    fn direct_idle_start_does_not_arm_confirmed_launch_listening() {
        let ui = MockUi::new(SkydiveState::IdleNotListening);
        let mut controller = immediate_controller(ui, MockSender::default(), ExecutionMode::Live);
        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert!(controller.take_confirmed_launch_listening().is_none());
    }
}
