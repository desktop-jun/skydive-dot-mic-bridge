//! State-confirmed Skydive controller.
//!
//! [`SkydiveController`] implements [`smb_core::target::ActionTarget`] and
//! only performs an operation after confirming the current [`SkydiveState`]
//! from the observed UI:
//!
//! * Start listening is only attempted from `IdleNotListening` (or, when
//!   Skydive is `NotRunning`, after sending a *user-configured* launch
//!   shortcut if one exists).
//! * `NotRunning` has two kinds, told apart by
//!   [`StateDetail::process_present`](crate::uia::StateDetail::process_present).
//!   With a `Skydive.exe` process waiting in the background, only the launch
//!   shortcut is sent, as ever. With no process at all the shortcut reaches
//!   nothing, so the Skydive app is opened once instead, through an injected
//!   [`SkydiveAppLauncher`] (never without one, and never in Dry-Run).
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
//! intents it would perform; it never invokes UI Automation, never sends a
//! shortcut and never opens an app.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use smb_core::target::{ActionTarget, ListeningState, SkydiveState, TargetResult};

use crate::app_launch::{AppLaunchError, SkydiveAppLauncher};
use crate::shortcut::{ShortcutError, ShortcutSender, ShortcutSpec};
use crate::uia::{
    evaluate_snapshot, SkydiveElement, SkydiveUiBackend, StateReport, StopVia, TitleKind, UiError,
};

/// How the controller executes operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
    /// Read state and log intents only; never invokes UI Automation, never
    /// sends a shortcut and never opens an app.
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

    /// Default pause between two reads while the Skydive app starts from
    /// nothing, in milliseconds.
    pub const COLD_LAUNCH_STEP_MS: u64 = 200;
    /// Default upper bound of the wait for the Skydive app to come up from
    /// nothing, in milliseconds.
    pub const COLD_LAUNCH_TOTAL_MS: u64 = 10_000;

    /// The policy for the wait after the Skydive app was opened with no
    /// `Skydive.exe` process running: re-read every 200 ms for at most 10 s.
    /// A whole app has to start, which takes longer than a window that only
    /// has to be shown.
    pub fn cold_launch() -> Self {
        Self::new(
            Duration::from_millis(Self::COLD_LAUNCH_STEP_MS),
            Duration::from_millis(Self::COLD_LAUNCH_TOTAL_MS),
        )
    }

    /// Default upper bound of the wait after the Skydive app was opened
    /// ahead of any press (see [`SkydiveController::warm_up_if_absent`]), in
    /// milliseconds.
    pub const WARM_UP_TOTAL_MS: u64 = 6_000;

    /// The policy for the wait after the Skydive app was opened ahead of any
    /// press: re-read every 200 ms for at most 6 s. No press is waiting for
    /// the outcome, so this gives up sooner than [`SettlePolicy::cold_launch`];
    /// a window that shows up later is still picked up by the next read.
    pub fn warm_up() -> Self {
        Self::new(
            Duration::from_millis(Self::COLD_LAUNCH_STEP_MS),
            Duration::from_millis(Self::WARM_UP_TOTAL_MS),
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
    /// The app entry (application user model ID) that was opened because no
    /// `Skydive.exe` process existed, if any. Like `shortcut` it names what
    /// the action was about to do: in Dry-Run nothing was opened, and
    /// `result` says how it went. With both set, the app was opened first
    /// and the shortcut followed because Skydive stayed in the background.
    pub app_launch: Option<String>,
    /// Result returned to the caller.
    pub result: TargetResult,
}

impl IntentRecord {
    /// True when the action had to bring Skydive up first, by its launch
    /// shortcut or by opening the app.
    pub fn launched(&self) -> bool {
        self.shortcut.is_some() || self.app_launch.is_some()
    }
}

/// How Skydive was brought up before an action, for the record.
#[derive(Debug, Clone, Default)]
struct LaunchTrace {
    shortcut: Option<String>,
    app: Option<String>,
}

impl LaunchTrace {
    fn shortcut(spec: &ShortcutSpec) -> Self {
        Self {
            shortcut: Some(spec.canonical_string()),
            app: None,
        }
    }

    fn app(app_id: &str) -> Self {
        Self {
            shortcut: None,
            app: Some(app_id.to_string()),
        }
    }

    fn any(&self) -> bool {
        self.shortcut.is_some() || self.app.is_some()
    }
}

/// True for a state the launch can be decided from: Skydive is on screen and
/// idle or listening, or a task with a title or a work label is running. A
/// stop-only `TaskRunning` frame is not one: Skydive shows it for a moment
/// while its voice session opens.
fn launch_settled(report: &StateReport) -> bool {
    matches!(
        report.state,
        SkydiveState::IdleNotListening | SkydiveState::Listening
    ) || (report.state == SkydiveState::TaskRunning && !report.is_stop_only_task())
}

/// Why [`SkydiveController::warm_up_if_absent`] opened nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmUpSkip {
    /// Dry-Run: nothing is ever opened.
    DryRun,
    /// No launcher is attached to this controller.
    NoLauncher,
    /// A `Skydive.exe` process exists (on screen or in the background), or
    /// whether one exists could not be read.
    NotAbsent,
    /// The app was opened less than [`APP_REOPEN_GUARD_MS`] ago and is still
    /// starting; it is not opened a second time.
    OpenedRecently,
}

/// What [`SkydiveController::warm_up_if_absent`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarmUp {
    /// Nothing was opened.
    Skipped(WarmUpSkip),
    /// Windows accepted the request to open the app. `after` is the last
    /// state read while waiting for it; see [`WarmUp::is_ready`].
    Opened {
        /// The app entry that was opened.
        app_id: String,
        /// The last report read during the bounded wait.
        after: StateReport,
    },
    /// The app could not be opened. Nothing else was done.
    Failed {
        /// The app entry that was asked for.
        app_id: String,
        /// Why it was not opened.
        error: AppLaunchError,
    },
}

impl WarmUp {
    /// True when the app was opened and its window was then seen: Skydive
    /// is on screen (idle, listening or working).
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Opened { after, .. } if launch_settled(after))
    }
}

/// The launcher of a controller that opens no app: the type a controller has
/// until [`SkydiveController::with_app_launcher`] attaches a real one. It is
/// never asked to open anything, and would refuse if it were.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoAppLauncher;

impl SkydiveAppLauncher for NoAppLauncher {
    fn app_id(&self) -> &str {
        ""
    }

    fn launch(&mut self) -> Result<(), AppLaunchError> {
        Err(AppLaunchError::Unsupported)
    }
}

/// How long Skydive may stay in the background after its app was opened
/// before the launch shortcut is sent to show its window, in milliseconds.
/// While the app starts, the process exists for a moment before its window
/// does; that moment must not count as "stayed in the background".
pub const COLD_LAUNCH_STANDBY_GRACE_MS: u64 = 2_000;

/// For how long after the Skydive app was opened it is not opened again, in
/// milliseconds. An app that takes longer to start than one press waits for
/// is still starting: another press within this time only waits for it.
pub const APP_REOPEN_GUARD_MS: u64 = 30_000;

/// Controller that drives Skydive through a [`SkydiveUiBackend`] and an
/// optional user-configured launch shortcut.
///
/// Generic over the UI backend, the shortcut sender and the app launcher so
/// all three can be replaced with mocks in tests. The launcher defaults to
/// [`NoAppLauncher`]: `SkydiveController<U, S>` never opens an app.
pub struct SkydiveController<
    U: SkydiveUiBackend,
    S: ShortcutSender,
    L: SkydiveAppLauncher = NoAppLauncher,
> {
    uia: U,
    sender: S,
    launch_shortcut: Option<ShortcutSpec>,
    mode: ExecutionMode,
    settle: SettlePolicy,
    start_settle: SettlePolicy,
    launch_settle: SettlePolicy,
    cold_launch_settle: SettlePolicy,
    warm_up_settle: SettlePolicy,
    standby_grace: Duration,
    app_launcher: Option<L>,
    /// When Windows last accepted the request to open the app.
    app_opened_at: Option<Instant>,
    log: Vec<IntentRecord>,
    last_observation: RefCell<Option<StateReport>>,
    /// The actual `Listening` report observed when the most recent
    /// `start_listening` that had to bring Skydive up confirmed.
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
    ///
    /// No app launcher is attached: without
    /// [`SkydiveController::with_app_launcher`] the controller never opens
    /// an app, whatever it observes.
    pub fn new(uia: U, sender: S, mode: ExecutionMode) -> Self {
        Self {
            uia,
            sender,
            launch_shortcut: None,
            mode,
            settle: SettlePolicy::production(),
            start_settle: SettlePolicy::listening_start(),
            launch_settle: SettlePolicy::listening_start(),
            cold_launch_settle: SettlePolicy::cold_launch(),
            warm_up_settle: SettlePolicy::warm_up(),
            standby_grace: Duration::from_millis(COLD_LAUNCH_STANDBY_GRACE_MS),
            app_launcher: None,
            app_opened_at: None,
            log: Vec::new(),
            last_observation: RefCell::new(None),
            confirmed_launch_listening: None,
        }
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

    /// Attach the launcher that opens the Skydive app when no `Skydive.exe`
    /// process exists at all.
    ///
    /// On a press it is used only for that case, only in
    /// [`ExecutionMode::Live`], only with a launch shortcut configured (the
    /// user's "bring Skydive up for me" setting), and at most once per
    /// press. While `Skydive.exe` waits in the background the launch
    /// shortcut alone is sent, exactly as without a launcher.
    ///
    /// Apart from presses, [`SkydiveController::warm_up_if_absent`] uses it
    /// for the same case when the caller asks for Skydive to be brought up
    /// ahead of time.
    pub fn with_app_launcher<L: SkydiveAppLauncher>(
        self,
        launcher: L,
    ) -> SkydiveController<U, S, L> {
        SkydiveController {
            uia: self.uia,
            sender: self.sender,
            launch_shortcut: self.launch_shortcut,
            mode: self.mode,
            settle: self.settle,
            start_settle: self.start_settle,
            launch_settle: self.launch_settle,
            cold_launch_settle: self.cold_launch_settle,
            warm_up_settle: self.warm_up_settle,
            standby_grace: self.standby_grace,
            app_launcher: Some(launcher),
            app_opened_at: self.app_opened_at,
            log: self.log,
            last_observation: self.last_observation,
            confirmed_launch_listening: self.confirmed_launch_listening,
        }
    }
}

impl<U: SkydiveUiBackend, S: ShortcutSender, L: SkydiveAppLauncher> SkydiveController<U, S, L> {
    /// Use `policy` for every confirming wait (after an Invoke, after the
    /// launch shortcut and after opening the app).
    pub fn with_settle_policy(mut self, policy: SettlePolicy) -> Self {
        self.settle = policy;
        self.start_settle = policy;
        self.launch_settle = policy;
        self.cold_launch_settle = policy;
        self.warm_up_settle = policy;
        self
    }

    /// Use a separate policy for the wait after the Skydive app was opened
    /// ahead of any press (see [`SkydiveController::warm_up_if_absent`]).
    pub fn with_warm_up_settle_policy(mut self, policy: SettlePolicy) -> Self {
        self.warm_up_settle = policy;
        self
    }

    /// The policy used after the Skydive app was opened ahead of any press.
    pub fn warm_up_settle_policy(&self) -> SettlePolicy {
        self.warm_up_settle
    }

    /// Use a separate policy for the wait after the Skydive app was opened
    /// with no `Skydive.exe` process running.
    pub fn with_cold_launch_settle_policy(mut self, policy: SettlePolicy) -> Self {
        self.cold_launch_settle = policy;
        self
    }

    /// The policy used after the Skydive app was opened.
    pub fn cold_launch_settle_policy(&self) -> SettlePolicy {
        self.cold_launch_settle
    }

    /// Change how long Skydive may stay in the background after its app was
    /// opened before the launch shortcut follows (see
    /// [`COLD_LAUNCH_STANDBY_GRACE_MS`]).
    pub fn with_standby_grace(mut self, grace: Duration) -> Self {
        self.standby_grace = grace;
        self
    }

    /// The app entry the attached launcher opens, if a launcher is attached.
    pub fn app_launch_id(&self) -> Option<&str> {
        self.app_launcher.as_ref().map(SkydiveAppLauncher::app_id)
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
    /// `start_listening` that had to bring Skydive up (by the launch
    /// shortcut or by opening the app) confirmed, if any.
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
        let launch = LaunchTrace {
            shortcut,
            app: None,
        };
        self.record_launch(action, state_before, dry_run, launch, result)
    }

    fn record_launch(
        &mut self,
        action: &'static str,
        state_before: SkydiveState,
        dry_run: bool,
        launch: LaunchTrace,
        result: TargetResult,
    ) -> TargetResult {
        self.confirmed_launch_listening = None;
        self.log.push(IntentRecord {
            action,
            state_before,
            dry_run,
            shortcut: launch.shortcut,
            app_launch: launch.app,
            result: result.clone(),
        });
        result
    }

    fn invoke_start(&mut self, state_before: SkydiveState, launch: LaunchTrace) -> TargetResult {
        let element = SkydiveElement::Mic;
        if self.mode == ExecutionMode::DryRun {
            let result = TargetResult::Rejected(format!(
                "dry-run: would invoke '{}' in state {state_before}",
                element.name()
            ));
            return self.record_launch("start_listening", state_before, true, launch, result);
        }
        let mut confirmed_launch = None;
        let result = match self.uia.start_listening() {
            Ok(()) => {
                let after =
                    self.observe_until(self.start_settle, |state| state == SkydiveState::Listening);
                if after.state == SkydiveState::Listening {
                    if launch.any() {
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
        let result = self.record_launch("start_listening", state_before, false, launch, result);
        self.confirmed_launch_listening = confirmed_launch;
        result
    }

    /// Bring Skydive up from `NotRunning` and start listening.
    ///
    /// `process_present` is what the state was read with: `true` while
    /// `Skydive.exe` waits in the background (the launch shortcut shows its
    /// window), `false` when no process exists at all (the shortcut reaches
    /// nothing, so the app is opened instead when a launcher is attached).
    fn launch_and_start(&mut self, process_present: bool) -> TargetResult {
        let state_before = SkydiveState::NotRunning;
        // The launch shortcut is the user's "bring Skydive up for me"
        // setting. Without one nothing is sent and nothing is opened.
        let Some(spec) = self.launch_shortcut else {
            let result = TargetResult::Rejected(
                "Skydive is not running and no launch shortcut is configured; set the launch shortcut in the settings (no default shortcut is assumed)".to_string(),
            );
            return self.record("start_listening", state_before, false, None, result);
        };
        if !process_present && self.app_launcher.is_some() {
            return self.open_app_and_start(spec);
        }
        if self.mode == ExecutionMode::DryRun {
            let result = TargetResult::Rejected(format!(
                "dry-run: would send the configured launch shortcut {spec} and then invoke '{}'",
                SkydiveElement::Mic.name()
            ));
            let launch = LaunchTrace::shortcut(&spec);
            return self.record_launch("start_listening", state_before, true, launch, result);
        }
        self.send_shortcut_and_start(spec, LaunchTrace::default())
    }

    /// Send the launch shortcut once, wait for the window and start
    /// listening. `launch` already names the app when the shortcut follows
    /// an app that was opened and stayed in the background.
    fn send_shortcut_and_start(
        &mut self,
        spec: ShortcutSpec,
        mut launch: LaunchTrace,
    ) -> TargetResult {
        let state_before = SkydiveState::NotRunning;
        let after_app = launch.app.is_some();
        launch.shortcut = Some(spec.canonical_string());
        if let Err(error) = self.sender.send(&spec) {
            let detail = format!("failed to send the configured launch shortcut {spec}: {error}");
            // With the app opened before, something was done: only that it
            // led to listening is unknown.
            let result = if after_app {
                TargetResult::Unconfirmed(format!(
                    "the Skydive app was opened and stayed in the background; {detail}"
                ))
            } else {
                TargetResult::Rejected(detail)
            };
            return self.record_launch("start_listening", state_before, false, launch, result);
        }
        // The window needs a moment to appear. Wait (read-only) until the
        // state is one a decision can be made from. A stop-only TaskRunning
        // frame (Stop/Close visible before WASAPI capture opens, with no
        // explicit task title or work label) can appear transiently while the
        // launch shortcut is opening voice listening, so keep waiting for it
        // to settle instead of aborting early.
        let after = self.observe_until_report(self.launch_settle, launch_settled);
        if after.state == SkydiveState::IdleNotListening {
            return self.invoke_start(after.state, launch);
        }
        if after.state == SkydiveState::Listening {
            // The shortcut itself opened Skydive already listening: the goal
            // is reached and observed, so nothing more is invoked.
            let result = self.record_launch(
                "start_listening",
                state_before,
                false,
                launch,
                TargetResult::Confirmed,
            );
            self.confirmed_launch_listening = Some(after);
            return result;
        }
        let result = TargetResult::Unconfirmed(format!(
            "launch shortcut {spec} sent, but Skydive is now {} ({}); retry when the window is idle",
            after.state, after.reason
        ));
        self.record_launch("start_listening", state_before, false, launch, result)
    }

    /// No `Skydive.exe` process exists: open the Skydive app once, wait for
    /// it to come up and start listening.
    ///
    /// The app is opened at most once per press, not again within
    /// [`APP_REOPEN_GUARD_MS`] of the last time, and never in Dry-Run. Once
    /// Windows accepted the request, every outcome that is not a confirmed
    /// start is `Unconfirmed` (something was done), never `Rejected`.
    fn open_app_and_start(&mut self, spec: ShortcutSpec) -> TargetResult {
        let state_before = SkydiveState::NotRunning;
        let Some(launcher) = self.app_launcher.as_mut() else {
            // Not reachable: the caller checked. Refuse rather than guess.
            let result = TargetResult::Rejected("no app launcher is attached".to_string());
            return self.record("start_listening", state_before, false, None, result);
        };
        let app_id = launcher.app_id().to_string();
        let launch = LaunchTrace::app(&app_id);
        if self.mode == ExecutionMode::DryRun {
            let result = TargetResult::Rejected(format!(
                "dry-run: would open the Skydive app ({app_id}) because no Skydive process is running, and then invoke '{}'",
                SkydiveElement::Mic.name()
            ));
            return self.record_launch("start_listening", state_before, true, launch, result);
        }
        // An app that was opened a moment ago and has no process yet is
        // still starting. It is not opened a second time: this press only
        // waits for it.
        let policy = self.cold_launch_settle;
        let guard = Duration::from_millis(APP_REOPEN_GUARD_MS);
        let now = (policy.now)();
        let still_starting = self
            .app_opened_at
            .is_some_and(|opened| now.saturating_duration_since(opened) < guard);
        let opened = if still_starting {
            "the Skydive app was opened a moment ago and is not opened again"
        } else {
            if let Err(error) = launcher.launch() {
                let result = TargetResult::Rejected(format!(
                    "could not open the Skydive app ({app_id}): {error}; nothing else was sent"
                ));
                return self.record_launch("start_listening", state_before, false, launch, result);
            }
            self.app_opened_at = Some(now);
            "opened the Skydive app"
        };

        // The app starts from nothing: first the process appears, then its
        // window. Wait (read-only) for a state a decision can be made from.
        // Two more things end the wait early: the UI is out of reach behind
        // the integrity barrier (waiting cannot change that; the user has to
        // connect), or Skydive has been sitting in the background for the
        // whole grace period, so its window is not coming by itself.
        let grace = self.standby_grace;
        let standby_since = std::cell::Cell::new(None::<Instant>);
        let after = self.observe_until_report(policy, |report| {
            if report.is_background_standby() {
                let now = (policy.now)();
                let since = standby_since.get().unwrap_or(now);
                standby_since.set(Some(since));
                return now.saturating_duration_since(since) >= grace;
            }
            standby_since.set(None);
            report.detail.uipi_blocked || launch_settled(report)
        });

        if after.state == SkydiveState::IdleNotListening {
            return self.invoke_start(after.state, launch);
        }
        if after.state == SkydiveState::Listening {
            // The app came up already listening: the goal is reached and
            // observed, so nothing more is invoked.
            let result = self.record_launch(
                "start_listening",
                state_before,
                false,
                launch,
                TargetResult::Confirmed,
            );
            self.confirmed_launch_listening = Some(after);
            return result;
        }
        if after.is_background_standby() {
            // The app is running but shows no window: this is the state the
            // launch shortcut is for. It is sent once; the app is not opened
            // a second time.
            return self.send_shortcut_and_start(spec, launch);
        }
        let result = if after.detail.uipi_blocked {
            TargetResult::Unconfirmed(format!(
                "{opened} ({app_id}), but Skydive runs at a higher integrity level and its window cannot be read or operated from here; connect to Skydive, then press again ({})",
                after.reason
            ))
        } else {
            TargetResult::Unconfirmed(format!(
                "{opened} ({app_id}), but Skydive is now {} ({}); retry when the window is idle",
                after.state, after.reason
            ))
        };
        self.record_launch("start_listening", state_before, false, launch, result)
    }
}

impl<U: SkydiveUiBackend, S: ShortcutSender, L: SkydiveAppLauncher> SkydiveController<U, S, L> {
    /// Open the Skydive app ahead of any press when no `Skydive.exe` process
    /// exists at all, and wait (read-only) for its window, so that the first
    /// press finds Skydive already idle.
    ///
    /// This only brings the app up. It never invokes `Mic`, never sends the
    /// launch shortcut and never starts listening, whatever state the app
    /// comes up in; nothing is added to the intent log, which holds presses.
    ///
    /// The app is opened only in [`ExecutionMode::Live`], only with a
    /// launcher attached, only when a fresh read says that no process exists
    /// (an unreadable state is not taken for "absent"), and not within
    /// [`APP_REOPEN_GUARD_MS`] of the last time it was opened. Opening it
    /// here starts that same guard, so a press right afterwards waits for
    /// the app instead of opening it again.
    pub fn warm_up_if_absent(&mut self) -> WarmUp {
        if self.mode == ExecutionMode::DryRun {
            return WarmUp::Skipped(WarmUpSkip::DryRun);
        }
        if self.app_launcher.is_none() {
            return WarmUp::Skipped(WarmUpSkip::NoLauncher);
        }
        if !self.observe().is_process_absent() {
            return WarmUp::Skipped(WarmUpSkip::NotAbsent);
        }
        let policy = self.warm_up_settle;
        let now = (policy.now)();
        let guard = Duration::from_millis(APP_REOPEN_GUARD_MS);
        if self
            .app_opened_at
            .is_some_and(|opened| now.saturating_duration_since(opened) < guard)
        {
            return WarmUp::Skipped(WarmUpSkip::OpenedRecently);
        }
        let Some(launcher) = self.app_launcher.as_mut() else {
            return WarmUp::Skipped(WarmUpSkip::NoLauncher);
        };
        let app_id = launcher.app_id().to_string();
        match launcher.launch() {
            Ok(()) => {}
            // A process appeared between the read and the request: Skydive
            // is being brought up by someone else, which is the goal.
            Err(AppLaunchError::AlreadyRunning) => {
                return WarmUp::Skipped(WarmUpSkip::NotAbsent);
            }
            Err(error) => return WarmUp::Failed { app_id, error },
        }
        self.app_opened_at = Some(now);
        // Read-only wait: the process appears first, then its window. A
        // window that cannot be read from here ends the wait at once.
        let after = self.observe_until_report(policy, |report| {
            report.detail.uipi_blocked || launch_settled(report)
        });
        WarmUp::Opened { app_id, after }
    }
}

impl<U: SkydiveUiBackend, S: ShortcutSender, L: SkydiveAppLauncher> ActionTarget
    for SkydiveController<U, S, L>
{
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
            SkydiveState::IdleNotListening => {
                self.invoke_start(state_before, LaunchTrace::default())
            }
            SkydiveState::NotRunning => self.launch_and_start(report.detail.process_present),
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
        /// `Skydive.exe` is running elevated and its window cannot be read.
        blocked: bool,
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
                blocked: false,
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
                    self.blocked = false;
                    self.complete = true;
                    self.deferred = None;
                }
                Some((state, remaining)) => self.deferred = Some((state, remaining - 1)),
                None => {}
            }
        }

        fn snapshot(&self) -> UiSnapshot {
            if self.blocked {
                return fixtures::blocked_by_integrity(false, crate::CaptureState::Inactive);
            }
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

    type LaunchCallback = Rc<dyn Fn()>;

    /// The app entry the mock launcher claims to open. It is not the real
    /// one: nothing here could open Skydive even by mistake.
    const MOCK_APP_ID: &str = "Mock.Package_0000000000000!Skydive";

    #[derive(Clone, Default)]
    struct MockLauncher {
        opened: Rc<Cell<usize>>,
        on_launch: Option<LaunchCallback>,
        fail: Option<AppLaunchError>,
    }

    impl MockLauncher {
        fn with_callback(callback: impl Fn() + 'static) -> Self {
            Self {
                on_launch: Some(Rc::new(callback)),
                ..Self::default()
            }
        }

        fn failing(error: AppLaunchError) -> Self {
            Self {
                fail: Some(error),
                ..Self::default()
            }
        }

        fn opened(&self) -> usize {
            self.opened.get()
        }
    }

    impl SkydiveAppLauncher for MockLauncher {
        fn app_id(&self) -> &str {
            MOCK_APP_ID
        }

        fn launch(&mut self) -> Result<(), AppLaunchError> {
            self.opened.set(self.opened.get() + 1);
            if let Some(error) = self.fail.clone() {
                return Err(error);
            }
            if let Some(callback) = &self.on_launch {
                callback();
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

    // ----- No Skydive process at all: the app is opened instead -----

    /// A controller with the launch shortcut set and a launcher attached,
    /// on the test clock: the production waits, without any real waiting.
    fn cold_controller(
        ui: &MockUi,
        sender: &MockSender,
        launcher: &MockLauncher,
        mode: ExecutionMode,
    ) -> SkydiveController<MockUi, MockSender, MockLauncher> {
        let on_test_clock = production_policy_without_waiting();
        SkydiveController::from_config_shortcut(
            ui.clone(),
            sender.clone(),
            mode,
            Some("Ctrl+Shift+Space"),
        )
        .expect("valid shortcut")
        .with_settle_policy(on_test_clock)
        .with_cold_launch_settle_policy(
            SettlePolicy::cold_launch()
                .with_sleeper(recording_sleep)
                .with_clock(test_now),
        )
        .with_warm_up_settle_policy(
            SettlePolicy::warm_up()
                .with_sleeper(recording_sleep)
                .with_clock(test_now),
        )
        .with_app_launcher(launcher.clone())
    }

    #[test]
    fn the_cold_launch_wait_is_200_ms_steps_for_at_most_10_s() {
        let policy = SettlePolicy::cold_launch();
        assert_eq!(policy.step(), Duration::from_millis(200));
        assert_eq!(policy.total(), Duration::from_secs(10));
        let controller = SkydiveController::new(
            MockUi::new(SkydiveState::NotRunning),
            MockSender::default(),
            ExecutionMode::Live,
        );
        assert_eq!(
            controller.cold_launch_settle_policy().total(),
            policy.total()
        );
        // No launcher unless one is attached: nothing can be opened.
        assert_eq!(controller.app_launch_id(), None);
        assert_eq!(
            controller
                .with_app_launcher(MockLauncher::default())
                .app_launch_id(),
            Some(MOCK_APP_ID)
        );
    }

    #[test]
    fn with_no_skydive_process_the_app_is_opened_once_and_listening_starts() {
        // The window appears four reads after the app was opened.
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let launcher = MockLauncher::with_callback(move || {
            shared.borrow_mut().deferred = Some((SkydiveState::IdleNotListening, 4));
        });
        let sender = MockSender::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);

        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert_eq!(launcher.opened(), 1);
        // The shortcut reaches nothing without a process: it is not sent.
        assert!(sender.sent().is_empty());
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert_eq!(slept().len(), 4);
        let log = controller.intent_log();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].action, "start_listening");
        assert_eq!(log[0].app_launch.as_deref(), Some(MOCK_APP_ID));
        assert_eq!(log[0].shortcut, None);
        assert!(log[0].launched());
        assert!(!log[0].dry_run);
        assert_eq!(log[0].result, TargetResult::Confirmed);
        // The listening that was seen is kept for the display, as after the
        // launch shortcut.
        let seen = controller.take_confirmed_launch_listening();
        assert_eq!(
            seen.map(|report| report.state),
            Some(SkydiveState::Listening)
        );
    }

    #[test]
    fn while_skydive_waits_in_the_background_only_the_shortcut_is_sent() {
        // Whatever follows the shortcut, the app is never opened.
        for after in [
            None,
            Some(SkydiveState::IdleNotListening),
            Some(SkydiveState::Listening),
            Some(SkydiveState::TaskRunning),
        ] {
            let ui = MockUi::new(SkydiveState::Unknown);
            ui.handle().borrow_mut().standby = true;
            let shared = ui.handle();
            let sender = MockSender::with_callback(move |_| {
                if let Some(state) = after {
                    shared.borrow_mut().deferred = Some((state, 2));
                }
            });
            let launcher = MockLauncher::default();
            let mut with_launcher = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
            let result = with_launcher.start_listening();
            assert_eq!(launcher.opened(), 0, "{after:?}");
            assert_eq!(sender.sent().len(), 1, "{after:?}");
            let record = with_launcher.intent_log()[0].clone();
            assert_eq!(record.app_launch, None, "{after:?}");
            assert_eq!(record.shortcut.as_deref(), Some("Ctrl+Shift+Space"));

            // Exactly what a controller without any launcher does.
            let plain_ui = MockUi::new(SkydiveState::Unknown);
            plain_ui.handle().borrow_mut().standby = true;
            let shared = plain_ui.handle();
            let plain_sender = MockSender::with_callback(move |_| {
                if let Some(state) = after {
                    shared.borrow_mut().deferred = Some((state, 2));
                }
            });
            let mut plain = SkydiveController::from_config_shortcut(
                plain_ui.clone(),
                plain_sender.clone(),
                ExecutionMode::Live,
                Some("Ctrl+Shift+Space"),
            )
            .expect("valid shortcut")
            .with_settle_policy(production_policy_without_waiting());
            assert_eq!(plain.start_listening(), result, "{after:?}");
            assert_eq!(plain.intent_log(), &[record][..], "{after:?}");
            assert_eq!(plain_ui.calls(), ui.calls(), "{after:?}");
            assert_eq!(plain_sender.sent(), sender.sent(), "{after:?}");
        }
    }

    #[test]
    fn without_a_launcher_no_process_still_means_the_shortcut_alone() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let mut controller = immediate_from_config(
            ui.clone(),
            sender.clone(),
            ExecutionMode::Live,
            Some("Ctrl+Shift+Space"),
        )
        .expect("valid shortcut");
        assert!(controller.observe().is_process_absent());
        assert!(matches!(
            controller.start_listening(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(sender.sent().len(), 1);
        assert_eq!(controller.intent_log()[0].app_launch, None);
    }

    #[test]
    fn the_app_is_opened_only_from_not_running_without_a_process() {
        for state in [
            SkydiveState::IdleNotListening,
            SkydiveState::Listening,
            SkydiveState::TaskRunning,
            SkydiveState::Unknown,
        ] {
            let ui = MockUi::new(state);
            let sender = MockSender::default();
            let launcher = MockLauncher::default();
            let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
            let _ = controller.start_listening();
            let _ = controller.stop_listening();
            let _ = controller.stop_task();
            assert_eq!(launcher.opened(), 0, "{state}");
            assert!(sender.sent().is_empty(), "{state}");
        }
        // Behind the integrity barrier the state is unknown, not "absent".
        let ui = MockUi::new(SkydiveState::Unknown);
        ui.handle().borrow_mut().blocked = true;
        let sender = MockSender::default();
        let launcher = MockLauncher::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        assert!(matches!(
            controller.start_listening(),
            TargetResult::Rejected(_)
        ));
        assert_eq!(launcher.opened(), 0);
        // Stopping never opens anything, even with no process.
        let ui = MockUi::new(SkydiveState::NotRunning);
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        let _ = controller.stop_listening();
        let _ = controller.stop_task();
        assert_eq!(launcher.opened(), 0);
        assert!(sender.sent().is_empty());
    }

    #[test]
    fn without_a_launch_shortcut_nothing_is_opened_and_nothing_is_sent() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let launcher = MockLauncher::default();
        let mut controller = immediate_controller(ui.clone(), sender.clone(), ExecutionMode::Live)
            .with_app_launcher(launcher.clone());
        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Rejected(ref why) if why.contains("no launch shortcut")),
            "{result:?}"
        );
        assert_eq!(launcher.opened(), 0);
        assert!(sender.sent().is_empty());
        assert_eq!(controller.intent_log()[0].app_launch, None);
    }

    #[test]
    fn dry_run_never_opens_the_app_and_records_the_intent() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let launcher = MockLauncher::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::DryRun);
        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Rejected(ref why)
                if why.starts_with("dry-run: would open the Skydive app")),
            "{result:?}"
        );
        assert_eq!(launcher.opened(), 0);
        assert!(sender.sent().is_empty());
        assert!(ui.calls().is_empty());
        assert!(slept().is_empty());
        let record = &controller.intent_log()[0];
        assert!(record.dry_run);
        assert_eq!(record.app_launch.as_deref(), Some(MOCK_APP_ID));
        assert_eq!(record.shortcut, None);
        assert_eq!(controller.take_confirmed_launch_listening(), None);
    }

    #[test]
    fn an_app_that_cannot_be_opened_is_refused_quietly_and_nothing_else_is_sent() {
        for error in [
            AppLaunchError::Activation {
                hresult: 0x8027_0254_u32 as i32,
                detail: "not installed".to_string(),
            },
            AppLaunchError::AlreadyRunning,
            AppLaunchError::ProcessCheckFailed("denied".to_string()),
            AppLaunchError::Unsupported,
        ] {
            let ui = MockUi::new(SkydiveState::NotRunning);
            let sender = MockSender::default();
            let launcher = MockLauncher::failing(error.clone());
            let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
            let result = controller.start_listening();
            assert!(
                matches!(result, TargetResult::Rejected(ref why)
                    if why.contains("could not open the Skydive app") && why.contains(&error.to_string())),
                "{result:?}"
            );
            // One attempt, no retry, no shortcut as a substitute, no wait.
            assert_eq!(launcher.opened(), 1);
            assert!(sender.sent().is_empty());
            assert!(ui.calls().is_empty());
            assert!(slept().is_empty());
            let record = &controller.intent_log()[0];
            assert_eq!(record.app_launch.as_deref(), Some(MOCK_APP_ID));
            assert!(!record.dry_run);
        }
    }

    #[test]
    fn an_app_that_comes_up_listening_is_confirmed_without_an_invoke() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let launcher = MockLauncher::with_callback(move || {
            shared.borrow_mut().deferred = Some((SkydiveState::Listening, 3));
        });
        let sender = MockSender::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        // Nothing was invoked: a second toggle would have stopped listening.
        assert!(ui.calls().is_empty());
        assert!(sender.sent().is_empty());
        assert_eq!(launcher.opened(), 1);
        assert_eq!(slept().len(), 3);
        assert_eq!(
            controller
                .take_confirmed_launch_listening()
                .map(|report| report.state),
            Some(SkydiveState::Listening)
        );
    }

    #[test]
    fn an_app_that_comes_up_out_of_reach_ends_the_wait_at_once() {
        // Skydive runs elevated: its window appears but cannot be read.
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let launcher = MockLauncher::with_callback(move || {
            let mut state = shared.borrow_mut();
            state.state = SkydiveState::Unknown;
            state.blocked = true;
        });
        let sender = MockSender::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Unconfirmed(ref why)
                if why.contains("opened the Skydive app") && why.contains("connect to Skydive")),
            "{result:?}"
        );
        // Not a single pause: waiting cannot change who may read the window.
        assert!(slept().is_empty());
        assert!(ui.calls().is_empty());
        assert!(sender.sent().is_empty());
        assert_eq!(launcher.opened(), 1);
        assert!(controller.observe().detail.uipi_blocked);
    }

    #[test]
    fn an_app_that_stays_in_the_background_gets_the_shortcut_once() {
        // The app starts but shows no window; the shortcut then shows it.
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let launcher = MockLauncher::with_callback(move || {
            shared.borrow_mut().standby = true;
        });
        let shared = ui.handle();
        let sender = MockSender::with_callback(move |_| {
            shared.borrow_mut().deferred = Some((SkydiveState::IdleNotListening, 2));
        });
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);

        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        // The app once, the shortcut once, Mic once.
        assert_eq!(launcher.opened(), 1);
        assert_eq!(sender.sent().len(), 1);
        assert_eq!(ui.calls(), vec!["start_listening"]);
        // Two seconds in the background (ten pauses of 200 ms), then the
        // usual wait for the window after the shortcut (two pauses).
        let pauses = slept();
        assert_eq!(pauses.len(), 12, "{pauses:?}");
        assert_eq!(
            pauses[..10].iter().sum::<Duration>(),
            Duration::from_millis(COLD_LAUNCH_STANDBY_GRACE_MS)
        );
        let log = controller.intent_log();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].app_launch.as_deref(), Some(MOCK_APP_ID));
        assert_eq!(log[0].shortcut.as_deref(), Some("Ctrl+Shift+Space"));
        assert_eq!(log[0].result, TargetResult::Confirmed);
        assert!(controller.take_confirmed_launch_listening().is_some());
    }

    #[test]
    fn a_moment_in_the_background_while_the_app_starts_sends_no_shortcut() {
        // The process is there before its window: that is not "stayed in
        // the background".
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let launcher = MockLauncher::with_callback(move || {
            let mut state = shared.borrow_mut();
            state.standby = true;
            state.deferred = Some((SkydiveState::IdleNotListening, 5));
        });
        let sender = MockSender::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert!(sender.sent().is_empty());
        assert_eq!(launcher.opened(), 1);
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert_eq!(controller.intent_log()[0].shortcut, None);
    }

    #[test]
    fn a_shortcut_that_fails_after_the_app_was_opened_is_unconfirmed_not_refused() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let launcher = MockLauncher::with_callback(move || {
            shared.borrow_mut().standby = true;
        });
        let sender = MockSender::failing();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        let result = controller.start_listening();
        // The app was opened: "nothing was done" would be wrong.
        assert!(
            matches!(result, TargetResult::Unconfirmed(ref why)
                if why.contains("the Skydive app was opened") && why.contains("failed to send")),
            "{result:?}"
        );
        assert_eq!(launcher.opened(), 1);
        assert_eq!(sender.sent().len(), 1);
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn an_app_that_never_comes_up_is_unconfirmed_after_ten_seconds_without_a_shortcut() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let launcher = MockLauncher::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        let result = controller.start_listening();
        assert!(
            matches!(result, TargetResult::Unconfirmed(ref why)
                if why.contains("opened the Skydive app")),
            "{result:?}"
        );
        // 10 s in steps of 200 ms. No process ever appeared, so the shortcut
        // would reach nothing: it is not sent, and the app is not reopened.
        assert_eq!(slept().len(), 50);
        assert_eq!(test_clock_elapsed(), Duration::from_secs(10));
        assert_eq!(launcher.opened(), 1);
        assert!(sender.sent().is_empty());
        assert!(ui.calls().is_empty());
        assert_eq!(controller.take_confirmed_launch_listening(), None);
    }

    #[test]
    fn an_app_that_is_still_starting_is_not_opened_again_by_the_next_presses() {
        // The app never shows up. Each press waits its ten seconds.
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let launcher = MockLauncher::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        let first = controller.start_listening();
        assert!(
            matches!(first, TargetResult::Unconfirmed(ref why) if why.starts_with("opened the Skydive app")),
            "{first:?}"
        );
        assert_eq!(launcher.opened(), 1);
        // 10 s and 20 s after it was opened: only waited for.
        for _ in 0..2 {
            let again = controller.start_listening();
            assert!(
                matches!(again, TargetResult::Unconfirmed(ref why)
                    if why.starts_with("the Skydive app was opened a moment ago and is not opened again")),
                "{again:?}"
            );
            assert_eq!(launcher.opened(), 1);
        }
        assert_eq!(
            test_clock_elapsed(),
            Duration::from_millis(APP_REOPEN_GUARD_MS)
        );
        // Half a minute later it is not "still starting" any more.
        let later = controller.start_listening();
        assert!(matches!(later, TargetResult::Unconfirmed(_)), "{later:?}");
        assert_eq!(launcher.opened(), 2);
        // Never a shortcut (no process to receive it), never an invoke.
        assert!(sender.sent().is_empty());
        assert!(ui.calls().is_empty());
        // Every press is on record with the app it relied on.
        assert!(controller
            .intent_log()
            .iter()
            .all(|record| record.app_launch.as_deref() == Some(MOCK_APP_ID)));
    }

    #[test]
    fn an_app_that_was_opened_a_moment_ago_and_now_shows_up_is_used_without_reopening() {
        // The first press gave up after ten seconds; the window appears
        // while the second press waits.
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let launcher = MockLauncher::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        assert!(matches!(
            controller.start_listening(),
            TargetResult::Unconfirmed(_)
        ));
        ui.handle().borrow_mut().deferred = Some((SkydiveState::IdleNotListening, 3));
        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert_eq!(launcher.opened(), 1);
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert!(sender.sent().is_empty());
    }

    #[test]
    fn an_app_that_comes_up_with_a_task_running_is_left_alone() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let launcher = MockLauncher::with_callback(move || {
            shared.borrow_mut().deferred = Some((SkydiveState::TaskRunning, 2));
        });
        let sender = MockSender::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        let result = controller.start_listening();
        assert!(matches!(result, TargetResult::Unconfirmed(_)), "{result:?}");
        assert_eq!(slept().len(), 2);
        assert!(ui.calls().is_empty());
        assert!(sender.sent().is_empty());
        assert_eq!(launcher.opened(), 1);
    }

    // --- opening the app ahead of any press ----------------------------------

    #[test]
    fn the_warm_up_wait_is_200_ms_steps_for_at_most_6_s() {
        let policy = SettlePolicy::warm_up();
        assert_eq!(policy.step(), Duration::from_millis(200));
        assert_eq!(policy.total(), Duration::from_secs(6));
        let controller = SkydiveController::new(
            MockUi::new(SkydiveState::NotRunning),
            MockSender::default(),
            ExecutionMode::Live,
        );
        let used = controller.warm_up_settle_policy();
        assert_eq!((used.step(), used.total()), (policy.step(), policy.total()));
    }

    #[test]
    fn warming_up_opens_the_app_once_and_starts_nothing() {
        // Whatever the app comes up as, it is only waited for: no Mic, no
        // shortcut, nothing in the log of presses.
        for (comes_up, ready) in [
            (SkydiveState::IdleNotListening, true),
            (SkydiveState::Listening, true),
            (SkydiveState::TaskRunning, true),
        ] {
            let ui = MockUi::new(SkydiveState::NotRunning);
            let shared = ui.handle();
            let launcher = MockLauncher::with_callback(move || {
                shared.borrow_mut().deferred = Some((comes_up, 4));
            });
            let sender = MockSender::default();
            let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);

            let outcome = controller.warm_up_if_absent();
            assert_eq!(outcome.is_ready(), ready, "{comes_up:?}");
            let WarmUp::Opened { app_id, after } = outcome else {
                panic!("{comes_up:?}: {outcome:?}");
            };
            assert_eq!(app_id, MOCK_APP_ID);
            assert_eq!(after.state, comes_up);
            assert_eq!(launcher.opened(), 1, "{comes_up:?}");
            assert_eq!(slept().len(), 4, "{comes_up:?}");
            assert!(ui.calls().is_empty(), "{comes_up:?}");
            assert!(sender.sent().is_empty(), "{comes_up:?}");
            assert!(controller.intent_log().is_empty(), "{comes_up:?}");
            assert!(controller.take_confirmed_launch_listening().is_none());
        }
    }

    #[test]
    fn warming_up_does_nothing_while_a_skydive_process_exists() {
        // On screen in any state, or waiting in the background.
        let mut cases: Vec<MockUi> = [
            SkydiveState::IdleNotListening,
            SkydiveState::Listening,
            SkydiveState::TaskRunning,
        ]
        .into_iter()
        .map(MockUi::new)
        .collect();
        let standby = MockUi::new(SkydiveState::Unknown);
        standby.handle().borrow_mut().standby = true;
        cases.push(standby);
        // Out of reach behind the integrity barrier: a process exists.
        let blocked = MockUi::new(SkydiveState::Unknown);
        blocked.handle().borrow_mut().blocked = true;
        cases.push(blocked);
        // A window that could not be read completely is still a process.
        let unreadable = MockUi::new(SkydiveState::IdleNotListening);
        unreadable.handle().borrow_mut().complete = false;
        cases.push(unreadable);

        for (index, ui) in cases.into_iter().enumerate() {
            let sender = MockSender::default();
            let launcher = MockLauncher::default();
            let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
            assert_eq!(
                controller.warm_up_if_absent(),
                WarmUp::Skipped(WarmUpSkip::NotAbsent),
                "case {index}"
            );
            assert_eq!(launcher.opened(), 0, "case {index}");
            assert!(slept().is_empty(), "case {index}");
            assert!(ui.calls().is_empty(), "case {index}");
            assert!(sender.sent().is_empty(), "case {index}");
        }
    }

    #[test]
    fn warming_up_never_opens_anything_in_dry_run_or_without_a_launcher() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let launcher = MockLauncher::default();
        let mut dry = cold_controller(&ui, &sender, &launcher, ExecutionMode::DryRun);
        assert_eq!(dry.warm_up_if_absent(), WarmUp::Skipped(WarmUpSkip::DryRun));
        assert_eq!(launcher.opened(), 0);
        assert!(dry.intent_log().is_empty());

        let mut plain = immediate_controller(
            MockUi::new(SkydiveState::NotRunning),
            sender.clone(),
            ExecutionMode::Live,
        );
        assert_eq!(
            plain.warm_up_if_absent(),
            WarmUp::Skipped(WarmUpSkip::NoLauncher)
        );
        assert!(sender.sent().is_empty());
        assert!(slept().is_empty());
    }

    #[test]
    fn warming_up_needs_no_launch_shortcut_and_never_sends_one() {
        // Only the press path is tied to the launch shortcut setting.
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let launcher = MockLauncher::with_callback(move || {
            shared.borrow_mut().deferred = Some((SkydiveState::IdleNotListening, 1));
        });
        let sender = MockSender::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        controller.set_launch_shortcut(None);
        assert!(controller.warm_up_if_absent().is_ready());
        assert_eq!(launcher.opened(), 1);
        assert!(sender.sent().is_empty());
        assert!(ui.calls().is_empty());
    }

    #[test]
    fn a_warm_up_that_cannot_open_the_app_does_nothing_else() {
        for error in [
            AppLaunchError::Activation {
                hresult: -2147009770,
                detail: "not installed".to_string(),
            },
            AppLaunchError::ProcessCheckFailed("denied".to_string()),
            AppLaunchError::Unsupported,
        ] {
            let ui = MockUi::new(SkydiveState::NotRunning);
            let sender = MockSender::default();
            let launcher = MockLauncher::failing(error.clone());
            let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
            let outcome = controller.warm_up_if_absent();
            assert!(!outcome.is_ready());
            assert_eq!(
                outcome,
                WarmUp::Failed {
                    app_id: MOCK_APP_ID.to_string(),
                    error
                }
            );
            assert_eq!(launcher.opened(), 1);
            assert!(slept().is_empty());
            assert!(ui.calls().is_empty());
            assert!(sender.sent().is_empty());
            // A failed request does not count as "opened a moment ago".
            assert!(matches!(
                controller.warm_up_if_absent(),
                WarmUp::Failed { .. }
            ));
            assert_eq!(launcher.opened(), 2);
        }
    }

    #[test]
    fn a_process_that_appears_just_before_the_warm_up_is_not_a_failure() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let launcher = MockLauncher::failing(AppLaunchError::AlreadyRunning);
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        assert_eq!(
            controller.warm_up_if_absent(),
            WarmUp::Skipped(WarmUpSkip::NotAbsent)
        );
        assert!(slept().is_empty());
        assert!(sender.sent().is_empty());
    }

    #[test]
    fn a_warm_up_that_sees_no_window_gives_up_after_6_s_without_a_shortcut() {
        // Nothing shows up, or Skydive stays in the background: the wait
        // runs out and nothing is sent.
        for standby_after in [false, true] {
            let ui = MockUi::new(SkydiveState::NotRunning);
            let shared = ui.handle();
            let launcher = MockLauncher::with_callback(move || {
                shared.borrow_mut().standby = standby_after;
            });
            let sender = MockSender::default();
            let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
            let outcome = controller.warm_up_if_absent();
            assert!(!outcome.is_ready(), "{standby_after:?}");
            assert!(matches!(outcome, WarmUp::Opened { .. }), "{outcome:?}");
            assert_eq!(slept().len(), 30, "{standby_after:?}");
            assert_eq!(test_clock_elapsed(), Duration::from_secs(6));
            assert_eq!(launcher.opened(), 1);
            assert!(sender.sent().is_empty(), "{standby_after:?}");
            assert!(ui.calls().is_empty(), "{standby_after:?}");
        }
    }

    #[test]
    fn a_warm_up_behind_the_integrity_barrier_stops_waiting_at_once() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let shared = ui.handle();
        let launcher = MockLauncher::with_callback(move || {
            shared.borrow_mut().blocked = true;
        });
        let sender = MockSender::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        let outcome = controller.warm_up_if_absent();
        assert!(!outcome.is_ready());
        assert!(
            matches!(outcome, WarmUp::Opened { ref after, .. } if after.detail.uipi_blocked),
            "{outcome:?}"
        );
        assert!(slept().is_empty());
        assert!(sender.sent().is_empty());
    }

    #[test]
    fn a_press_right_after_a_warm_up_does_not_open_the_app_again() {
        // The warm-up gave up after six seconds; the app is still starting.
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let launcher = MockLauncher::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        assert!(matches!(
            controller.warm_up_if_absent(),
            WarmUp::Opened { .. }
        ));
        assert_eq!(launcher.opened(), 1);
        // A second warm-up and a press inside the guard only wait.
        assert_eq!(
            controller.warm_up_if_absent(),
            WarmUp::Skipped(WarmUpSkip::OpenedRecently)
        );
        ui.handle().borrow_mut().deferred = Some((SkydiveState::IdleNotListening, 3));
        assert_eq!(controller.start_listening(), TargetResult::Confirmed);
        assert_eq!(launcher.opened(), 1);
        assert_eq!(ui.calls(), vec!["start_listening"]);
        assert!(sender.sent().is_empty());
    }

    #[test]
    fn a_warm_up_right_after_a_press_opened_the_app_does_not_open_it_again() {
        let ui = MockUi::new(SkydiveState::NotRunning);
        let sender = MockSender::default();
        let launcher = MockLauncher::default();
        let mut controller = cold_controller(&ui, &sender, &launcher, ExecutionMode::Live);
        assert!(matches!(
            controller.start_listening(),
            TargetResult::Unconfirmed(_)
        ));
        assert_eq!(
            controller.warm_up_if_absent(),
            WarmUp::Skipped(WarmUpSkip::OpenedRecently)
        );
        assert_eq!(launcher.opened(), 1);
        // Past the guard a still-absent Skydive may be opened again.
        advance_test_clock(Duration::from_millis(APP_REOPEN_GUARD_MS));
        assert!(matches!(
            controller.warm_up_if_absent(),
            WarmUp::Opened { .. }
        ));
        assert_eq!(launcher.opened(), 2);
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
