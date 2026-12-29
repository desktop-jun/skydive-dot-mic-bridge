//! Execution of `snapshot` and `invoke` against a [`SkydiveUiBackend`].
//!
//! Both entry points are generic over the UI backend and the shortcut
//! sender, so the same code paths are exercised by `--self-check` with a
//! fake backend and by the real binary with `WindowsSkydiveUia`.

use smb_core::target::{ActionTarget, SkydiveState, TargetResult};
use smb_skydive::shortcut::ShortcutSender;
use smb_skydive::uia::{evaluate_snapshot, StateReport, UiError};
use smb_skydive::{SkydiveController, SkydiveUiBackend};

use crate::cli::{MicExpect, StopExpect};
use crate::report::{
    CaptureReport, IntegrityReport, InvokeReport, Outcome, SnapshotReport, TOOL_NAME, TOOL_VERSION,
};

/// What the helper was asked to invoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvokeRequest {
    /// `invoke mic --expect idle`: one `StartListening` from
    /// `IdleNotListening`.
    MicIdle,
    /// `invoke stop --expect listening`: one `StopListening` while
    /// `Listening`.
    StopListening,
    /// `invoke stop --expect any`: `StopListening` while `Listening`,
    /// `StopTask` while `TaskRunning`, refused otherwise.
    StopAny,
}

impl InvokeRequest {
    /// Map the parsed `--expect` value of `invoke mic`.
    pub const fn from_mic(expect: MicExpect) -> Self {
        match expect {
            MicExpect::Idle => Self::MicIdle,
        }
    }

    /// Map the parsed `--expect` value of `invoke stop`.
    pub const fn from_stop(expect: StopExpect) -> Self {
        match expect {
            StopExpect::Listening => Self::StopListening,
            StopExpect::Any => Self::StopAny,
        }
    }

    /// `"mic"` or `"stop"`, as written in reports.
    pub const fn action(self) -> &'static str {
        match self {
            Self::MicIdle => "mic",
            Self::StopListening | Self::StopAny => "stop",
        }
    }

    /// `"idle"`, `"listening"` or `"any"`, as written in reports.
    pub const fn expect(self) -> &'static str {
        match self {
            Self::MicIdle => "idle",
            Self::StopListening => "listening",
            Self::StopAny => "any",
        }
    }
}

/// Read the UI once and classify the state. Read-only: never invokes
/// anything.
pub fn run_snapshot<U: SkydiveUiBackend>(ui: &U) -> Result<SnapshotReport, UiError> {
    let snapshot = ui.snapshot()?;
    let state = evaluate_snapshot(&snapshot);
    Ok(SnapshotReport::from_snapshot(&snapshot, &state))
}

/// Execute one `invoke` command.
///
/// The backend is read once before anything else. When Windows hides the
/// Skydive UI (UIPI, higher integrity level or another user) the result is
/// [`Outcome::PermissionBlocked`] and nothing is invoked. When the observed
/// state does not match the `--expect` precondition the result is
/// [`Outcome::Rejected`] and nothing is invoked. Only then is the matching
/// [`SkydiveController`] action dispatched exactly once, which re-observes
/// the UI, checks the precondition again and confirms the resulting state
/// with the controller's settle policy.
///
/// The returned report never contains task title text: it is built from the
/// classified [`StateReport`] only.
pub fn run_invoke<U, S>(
    controller: &mut SkydiveController<U, S>,
    request: InvokeRequest,
) -> InvokeReport
where
    U: SkydiveUiBackend,
    S: ShortcutSender,
{
    let before = controller.observe();

    let mut report = InvokeReport {
        tool: TOOL_NAME,
        version: TOOL_VERSION,
        command: "invoke",
        action: request.action(),
        expect: request.expect(),
        step: "none",
        outcome: Outcome::Rejected,
        dispatched: false,
        message: String::new(),
        state_before: before.state.to_string(),
        reason_before: before.reason.clone(),
        state_after: None,
        reason_after: None,
        evidence_before: before.evidence.clone(),
        evidence_after: Vec::new(),
        uipi_blocked: before.detail.uipi_blocked,
        integrity: IntegrityReport::from_info(&before.detail.integrity),
        capture: CaptureReport::from_state(before.detail.capture),
        has_task_window: before.detail.has_task_window,
    };

    if is_permission_blocked(&before) {
        report.outcome = Outcome::PermissionBlocked;
        report.message = format!(
            "Skydive UI is not reachable from this process ({}); nothing was pressed",
            before.reason
        );
        return report;
    }

    let state = before.state;
    let result = match request {
        InvokeRequest::MicIdle => {
            if state != SkydiveState::IdleNotListening {
                report.message = format!(
                    "expected state IdleNotListening but observed {state} ({}); nothing was pressed",
                    before.reason
                );
                return report;
            }
            dispatch(&mut report, "start_listening", || {
                controller.start_listening()
            })
        }
        InvokeRequest::StopListening => {
            if state != SkydiveState::Listening {
                report.message = format!(
                    "expected state Listening but observed {state} ({}); nothing was pressed",
                    before.reason
                );
                return report;
            }
            dispatch(&mut report, "stop_listening", || {
                controller.stop_listening()
            })
        }
        InvokeRequest::StopAny => match state {
            SkydiveState::Listening => dispatch(&mut report, "stop_listening", || {
                controller.stop_listening()
            }),
            SkydiveState::TaskRunning => {
                dispatch(&mut report, "stop_task", || controller.stop_task())
            }
            other => {
                report.message = format!(
                    "Skydive is {other}: there is nothing to stop ({}); nothing was pressed",
                    before.reason
                );
                return report;
            }
        },
    };

    // The controller has already settled on the post-action state for its
    // result; read once more so the report carries the final state and
    // evidence. This is another read-only snapshot.
    let after = controller.observe();
    report.state_after = Some(after.state.to_string());
    report.reason_after = Some(after.reason.clone());
    report.evidence_after = after.evidence;
    apply_result(&mut report, result);
    report
}

fn dispatch(
    report: &mut InvokeReport,
    step: &'static str,
    call: impl FnOnce() -> TargetResult,
) -> TargetResult {
    report.step = step;
    report.dispatched = true;
    call()
}

fn apply_result(report: &mut InvokeReport, result: TargetResult) {
    match result {
        TargetResult::Confirmed => {
            report.outcome = Outcome::Confirmed;
            report.message = "confirmed: the resulting state was observed".to_string();
        }
        TargetResult::Unconfirmed(message) => {
            report.outcome = Outcome::Unconfirmed;
            report.message = message;
        }
        TargetResult::Rejected(message) => {
            if is_permission_block_message(&message) {
                report.outcome = Outcome::PermissionBlocked;
            } else {
                report.outcome = Outcome::Rejected;
            }
            report.message = message;
        }
    }
}

fn is_permission_blocked(state: &StateReport) -> bool {
    state.detail.uipi_blocked || state.detail.integrity.different_user()
}

/// Recognise a permission barrier reported by the backend or the controller
/// (for example when the barrier appears between the pre-check and the
/// Invoke).
fn is_permission_block_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("out of reach") || lower.contains("different user")
}
