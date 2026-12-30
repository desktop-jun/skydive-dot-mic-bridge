//! Non-elevated self-check (`--self-check`).
//!
//! Every item runs against a fake [`SkydiveUiBackend`] built on the
//! library's recorded fixtures. Nothing here touches the real Skydive
//! window, UI Automation, the registry, the file system or the network, and
//! the fake shortcut sender fails the check if it is ever asked to send a
//! key.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use smb_core::target::SkydiveState;
use smb_skydive::capture::CaptureState;
use smb_skydive::helper_ipc::{HelperCall, HelperIpcError, HelperPipeServer, HelperReply};
use smb_skydive::shortcut::{ShortcutError, ShortcutSender, ShortcutSpec};
use smb_skydive::uia::{
    evaluate_snapshot, fixtures, InvokeAction, SkydiveUiBackend, UiError, UiSnapshot,
};
use smb_skydive::{ExecutionMode, SettlePolicy, SkydiveController};

use crate::cli::{self, Command, MicExpect, StopExpect};
use crate::report::{exit_codes, InvokeReport, Outcome, TOOL_VERSION};
use crate::run::{run_invoke, run_snapshot, InvokeRequest};
use crate::serve_pipe::{ServeEnd, ServeReport};

/// Title text used to prove that task titles never reach any output.
const SECRET_TITLE: &str = "ProjectSecretTitle-Zx9Q4m";

/// Outcome of one self-check item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    /// Item name.
    pub name: String,
    /// `Ok(())` on pass, `Err(detail)` on failure.
    pub result: Result<(), String>,
}

/// Run every self-check item. Never touches the real Skydive UI.
pub fn run_checks() -> Vec<CheckResult> {
    let mut results = Vec::new();
    cli_checks(&mut results);
    snapshot_checks(&mut results);
    invoke_checks(&mut results);
    privacy_checks(&mut results);
    pipe_checks(&mut results);
    results
}

/// Print the self-check report and return the process exit code
/// ([`exit_codes::OK`] when every item passed).
pub fn run() -> i32 {
    println!("smb-skydive-helper {TOOL_VERSION} - self-check (fake UI backend, non-elevated)");
    let results = run_checks();
    let mut failed = 0usize;
    for item in &results {
        match &item.result {
            Ok(()) => println!("[ok]   {}", item.name),
            Err(detail) => {
                failed += 1;
                println!("[FAIL] {}: {detail}", item.name);
            }
        }
    }
    let total = results.len();
    if failed == 0 {
        println!("self-check: {total} passed, 0 failed");
        exit_codes::OK
    } else {
        println!("self-check: {} passed, {failed} failed", total - failed);
        exit_codes::UNCONFIRMED
    }
}

fn record(results: &mut Vec<CheckResult>, name: &str, result: Result<(), String>) {
    results.push(CheckResult {
        name: name.to_string(),
        result,
    });
}

fn check(results: &mut Vec<CheckResult>, name: &str, body: impl FnOnce() -> Result<(), String>) {
    results.push(CheckResult {
        name: name.to_string(),
        result: body(),
    });
}

fn ensure(condition: bool, message: impl Into<String>) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

// ---------------------------------------------------------------------------
// CLI parsing
// ---------------------------------------------------------------------------

fn cli_checks(results: &mut Vec<CheckResult>) {
    let accepted: &[(&str, &[&str], Command)] = &[
        (
            "cli: snapshot",
            &["snapshot"],
            Command::Snapshot { json: false },
        ),
        (
            "cli: snapshot --json",
            &["snapshot", "--json"],
            Command::Snapshot { json: true },
        ),
        (
            "cli: invoke mic",
            &["invoke", "mic"],
            Command::InvokeMic {
                expect: MicExpect::Idle,
                json: false,
            },
        ),
        (
            "cli: invoke mic --expect idle --json",
            &["invoke", "mic", "--expect", "idle", "--json"],
            Command::InvokeMic {
                expect: MicExpect::Idle,
                json: true,
            },
        ),
        (
            "cli: invoke stop (defaults to --expect listening)",
            &["invoke", "stop"],
            Command::InvokeStop {
                expect: StopExpect::Listening,
                json: false,
            },
        ),
        (
            "cli: invoke stop --expect any --json",
            &["invoke", "stop", "--expect", "any", "--json"],
            Command::InvokeStop {
                expect: StopExpect::Any,
                json: true,
            },
        ),
        (
            "cli: invoke stop --expect=any",
            &["invoke", "stop", "--expect=any"],
            Command::InvokeStop {
                expect: StopExpect::Any,
                json: false,
            },
        ),
        ("cli: --help", &["--help"], Command::Help),
        ("cli: --version", &["--version"], Command::Version),
        ("cli: --self-check", &["--self-check"], Command::SelfCheck),
        (
            "cli: serve-pipe (internal)",
            &[
                "serve-pipe",
                "--pipe",
                r"\\.\pipe\SkydiveDotMicBridge-skydive-helper-0123456789abcdef",
                "--parent-pid",
                "4242",
                "--token",
                "a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1",
            ],
            Command::ServePipe {
                pipe: r"\\.\pipe\SkydiveDotMicBridge-skydive-helper-0123456789abcdef".to_string(),
                parent_pid: 4242,
                token: "a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1"
                    .to_string(),
            },
        ),
    ];

    for (name, args, expected) in accepted {
        let actual = cli::parse(&owned(args));
        record(
            results,
            name,
            ensure(
                actual.as_ref() == Ok(expected),
                format!("parsed to {actual:?}, expected {expected:?}"),
            ),
        );
    }

    let rejected: &[(&str, &[&str])] = &[
        ("cli: rejects a missing command", &[]),
        ("cli: rejects an unknown command", &["frobnicate"]),
        ("cli: rejects 'invoke' without a target", &["invoke"]),
        (
            "cli: rejects an unknown invoke target",
            &["invoke", "start"],
        ),
        (
            "cli: rejects --expect listening for invoke mic",
            &["invoke", "mic", "--expect", "listening"],
        ),
        (
            "cli: rejects --expect idle for invoke stop",
            &["invoke", "stop", "--expect", "idle"],
        ),
        (
            "cli: rejects --expect without a value",
            &["invoke", "mic", "--expect"],
        ),
        ("cli: rejects an unknown flag", &["snapshot", "--elevate"]),
        (
            "cli: rejects trailing arguments after --self-check",
            &["--self-check", "--json"],
        ),
        (
            "cli: rejects serve-pipe with a foreign pipe name",
            &[
                "serve-pipe",
                "--pipe",
                r"\\.\pipe\other-pipe",
                "--parent-pid",
                "1",
                "--token",
                "a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1",
            ],
        ),
        (
            "cli: rejects serve-pipe without a token",
            &[
                "serve-pipe",
                "--pipe",
                r"\\.\pipe\SkydiveDotMicBridge-skydive-helper-0123456789abcdef",
                "--parent-pid",
                "1",
            ],
        ),
    ];

    for (name, args) in rejected {
        let actual = cli::parse(&owned(args));
        record(
            results,
            name,
            ensure(
                actual.is_err(),
                format!("accepted as {actual:?}, expected a usage error"),
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// Fake backend and fake shortcut sender
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Calls {
    start: usize,
    stop_listening: usize,
    stop_task: usize,
}

struct FakeInner {
    snapshot: UiSnapshot,
    start_calls: usize,
    stop_listening_calls: usize,
    stop_task_calls: usize,
    /// Whether an accepted Invoke changes the fake UI.
    effect: bool,
    /// When set, `start_listening` returns `UiError::Blocked` with this detail.
    blocked_on_start: Option<&'static str>,
    /// When true, `snapshot` fails with `UiError::Automation`.
    snapshot_fails: bool,
}

#[derive(Clone)]
struct FakeUi {
    inner: Rc<RefCell<FakeInner>>,
}

impl FakeUi {
    fn new(snapshot: UiSnapshot) -> Self {
        Self {
            inner: Rc::new(RefCell::new(FakeInner {
                snapshot,
                start_calls: 0,
                stop_listening_calls: 0,
                stop_task_calls: 0,
                effect: true,
                blocked_on_start: None,
                snapshot_fails: false,
            })),
        }
    }

    fn without_effect(snapshot: UiSnapshot) -> Self {
        let ui = Self::new(snapshot);
        ui.inner.borrow_mut().effect = false;
        ui
    }

    fn blocked_on_start(snapshot: UiSnapshot, detail: &'static str) -> Self {
        let ui = Self::new(snapshot);
        ui.inner.borrow_mut().blocked_on_start = Some(detail);
        ui
    }

    fn failing_snapshot() -> Self {
        let ui = Self::new(UiSnapshot::default());
        ui.inner.borrow_mut().snapshot_fails = true;
        ui
    }

    fn calls(&self) -> Calls {
        let inner = self.inner.borrow();
        Calls {
            start: inner.start_calls,
            stop_listening: inner.stop_listening_calls,
            stop_task: inner.stop_task_calls,
        }
    }

    fn state(&self) -> SkydiveState {
        evaluate_snapshot(&self.inner.borrow().snapshot).state
    }
}

impl SkydiveUiBackend for FakeUi {
    fn snapshot(&self) -> Result<UiSnapshot, UiError> {
        let inner = self.inner.borrow();
        if inner.snapshot_fails {
            return Err(UiError::Automation(
                "simulated snapshot failure".to_string(),
            ));
        }
        Ok(inner.snapshot.clone())
    }

    fn start_listening(&self) -> Result<(), UiError> {
        let mut inner = self.inner.borrow_mut();
        inner.start_calls += 1;
        if let Some(detail) = inner.blocked_on_start {
            return Err(UiError::Blocked(detail.to_string()));
        }
        let state = evaluate_snapshot(&inner.snapshot).state;
        if state != SkydiveState::IdleNotListening {
            return Err(UiError::PreconditionFailed {
                action: InvokeAction::StartListening,
                why: format!("observed state {state}"),
            });
        }
        if inner.effect {
            inner.snapshot = fixtures::listening();
        }
        Ok(())
    }

    fn stop_listening(&self) -> Result<(), UiError> {
        let mut inner = self.inner.borrow_mut();
        inner.stop_listening_calls += 1;
        let state = evaluate_snapshot(&inner.snapshot).state;
        if state != SkydiveState::Listening {
            return Err(UiError::PreconditionFailed {
                action: InvokeAction::StopListening,
                why: format!("observed state {state}"),
            });
        }
        if inner.effect {
            inner.snapshot = fixtures::idle();
        }
        Ok(())
    }

    fn stop_task(&self) -> Result<(), UiError> {
        let mut inner = self.inner.borrow_mut();
        inner.stop_task_calls += 1;
        let state = evaluate_snapshot(&inner.snapshot).state;
        if state != SkydiveState::TaskRunning {
            return Err(UiError::PreconditionFailed {
                action: InvokeAction::StopTask,
                why: format!("observed state {state}"),
            });
        }
        if inner.effect {
            inner.snapshot = fixtures::idle();
        }
        Ok(())
    }

    fn stop_composer(&self) -> Result<(), UiError> {
        let mut inner = self.inner.borrow_mut();
        inner.stop_task_calls += 1;
        smb_skydive::plan_invoke(&inner.snapshot, InvokeAction::StopComposer)?;
        if inner.effect {
            inner.snapshot = fixtures::idle();
        }
        Ok(())
    }
}

/// Shortcut sender that only counts calls. The helper never configures a
/// launch shortcut, so a non-zero count is a failure.
struct FakeSender {
    calls: Rc<Cell<usize>>,
}

impl ShortcutSender for FakeSender {
    fn send(&mut self, _spec: &ShortcutSpec) -> Result<(), ShortcutError> {
        self.calls.set(self.calls.get() + 1);
        Ok(())
    }
}

struct FakeRun {
    report: InvokeReport,
    ui: FakeUi,
    sends: usize,
}

fn run_invoke_fake(ui: FakeUi, request: InvokeRequest) -> FakeRun {
    let sends = Rc::new(Cell::new(0));
    let mut controller = SkydiveController::new(
        ui.clone(),
        FakeSender {
            calls: Rc::clone(&sends),
        },
        ExecutionMode::Live,
    )
    .with_settle_policy(SettlePolicy::immediate());
    let report = run_invoke(&mut controller, request);
    FakeRun {
        report,
        ui,
        sends: sends.get(),
    }
}

fn verify_outcome(run: &FakeRun, expected: Outcome, step: &str) -> Result<(), String> {
    ensure(
        run.sends == 0,
        format!("a shortcut was sent {} time(s)", run.sends),
    )?;
    ensure(
        run.report.outcome == expected,
        format!(
            "outcome {} (expected {}): {}",
            run.report.outcome.as_str(),
            expected.as_str(),
            run.report.message
        ),
    )?;
    ensure(
        run.report.step == step,
        format!(
            "step {} (expected {step}): {}",
            run.report.step, run.report.message
        ),
    )?;
    ensure(
        run.report.outcome.exit_code() == expected.exit_code(),
        "exit code does not match the outcome",
    )?;
    let json = run.report.to_json_line();
    ensure(
        !json.contains('\n') && !json.contains('\r'),
        "JSON report is not exactly one line",
    )?;
    ensure(
        serde_json::from_str::<serde_json::Value>(&json).is_ok(),
        format!("JSON report does not parse: {json}"),
    )?;
    ensure(
        json.contains(&format!("\"outcome\":\"{}\"", expected.as_str())),
        format!("JSON report misses the outcome field: {json}"),
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Snapshot
// ---------------------------------------------------------------------------

fn snapshot_checks(results: &mut Vec<CheckResult>) {
    check(
        results,
        "snapshot: idle fixture is IdleNotListening",
        || {
            let ui = FakeUi::new(fixtures::idle());
            let report = run_snapshot(&ui).map_err(|error| error.to_string())?;
            ensure(
                report.state == "IdleNotListening",
                format!("state {}", report.state),
            )?;
            ensure(report.read_only, "read_only must be true")?;
            ensure(report.skydive_process_present, "process must be present")?;
            ensure(!report.has_task_window, "no task window expected")?;
            let main = report
                .windows
                .iter()
                .find(|window| window.title == "Skydive")
                .ok_or("main window summary is missing")?;
            let mic = main
                .recognised
                .iter()
                .find(|slot| slot.automation_id == "Mic")
                .ok_or("Mic slot is missing")?;
            ensure(mic.count == 1, format!("Mic count {}", mic.count))?;
            ensure(
                mic.invoke_ready == 1,
                format!("Mic ready {}", mic.invoke_ready),
            )?;
            ensure(
                report
                    .to_json_line()
                    .contains("\"state\":\"IdleNotListening\""),
                "JSON state missing",
            )
        },
    );

    check(
        results,
        "snapshot: listening fixture shows the task pill",
        || {
            let ui = FakeUi::new(fixtures::listening());
            let report = run_snapshot(&ui).map_err(|error| error.to_string())?;
            ensure(
                report.state == "Listening",
                format!("state {}", report.state),
            )?;
            ensure(report.has_task_window, "task window expected")?;
            ensure(
                report.task_title_kind.as_deref() == Some("listening"),
                format!("task title kind {:?}", report.task_title_kind),
            )?;
            let task = report
                .windows
                .iter()
                .find(|window| window.title == "Skydive task")
                .ok_or("task window summary is missing")?;
            let stop = task
                .recognised
                .iter()
                .find(|slot| slot.automation_id == "Stop")
                .ok_or("Stop slot is missing")?;
            ensure(stop.count == 1, format!("Stop count {}", stop.count))?;
            Ok(())
        },
    );

    check(
        results,
        "snapshot: task_running fixture keeps the title withheld",
        || {
            let ui = FakeUi::new(fixtures::task_running(SECRET_TITLE));
            let report = run_snapshot(&ui).map_err(|error| error.to_string())?;
            ensure(
                report.state == "TaskRunning",
                format!("state {}", report.state),
            )?;
            ensure(report.has_task_window, "task window expected")?;
            ensure(
                report.task_title_kind.as_deref() == Some("other-task"),
                format!("task title kind {:?}", report.task_title_kind),
            )?;
            let task = report
                .windows
                .iter()
                .find(|window| window.title == "Skydive task")
                .ok_or("task window summary is missing")?;
            ensure(
                task.withheld_text >= 1,
                "the task title text must be counted as withheld",
            )?;
            let json = report.to_json_line();
            ensure(!json.contains(SECRET_TITLE), "task title leaked into JSON")?;
            ensure(
                !json.contains("ProjectSecret"),
                "task title fragment leaked into JSON",
            )?;
            ensure(
                !report.to_human().contains(SECRET_TITLE),
                "task title leaked into human output",
            )?;
            Ok(())
        },
    );

    check(
        results,
        "snapshot: integrity barrier fixture reports UIPI",
        || {
            let ui = FakeUi::new(fixtures::blocked_by_integrity(true, CaptureState::Inactive));
            let report = run_snapshot(&ui).map_err(|error| error.to_string())?;
            ensure(report.state == "Unknown", format!("state {}", report.state))?;
            ensure(report.uipi_blocked, "uipi_blocked must be true")?;
            ensure(report.integrity.target_is_higher, "target must be higher")?;
            Ok(())
        },
    );

    check(results, "snapshot: standby fixture is NotRunning", || {
        let ui = FakeUi::new(fixtures::standby());
        let report = run_snapshot(&ui).map_err(|error| error.to_string())?;
        ensure(
            report.state == "NotRunning",
            format!("state {}", report.state),
        )?;
        ensure(report.windows.is_empty(), "no recognised windows expected")?;
        Ok(())
    });

    check(results, "snapshot: missing Skydive is NotRunning", || {
        let ui = FakeUi::new(UiSnapshot::default());
        let report = run_snapshot(&ui).map_err(|error| error.to_string())?;
        ensure(
            report.state == "NotRunning",
            format!("state {}", report.state),
        )?;
        ensure(!report.skydive_process_present, "no process expected")?;
        Ok(())
    });

    check(
        results,
        "snapshot: read error is returned as an error",
        || {
            let ui = FakeUi::failing_snapshot();
            ensure(
                run_snapshot(&ui).is_err(),
                "expected an error from run_snapshot",
            )
        },
    );

    check(
        results,
        "snapshot: JSON is a single line of valid JSON",
        || {
            let ui = FakeUi::new(fixtures::listening());
            let report = run_snapshot(&ui).map_err(|error| error.to_string())?;
            let json = report.to_json_line();
            ensure(
                !json.contains('\n') && !json.contains('\r'),
                "JSON is not exactly one line",
            )?;
            let parsed: serde_json::Value = serde_json::from_str(&json)
                .map_err(|error| format!("JSON does not parse: {error}"))?;
            ensure(parsed["tool"] == "smb-skydive-helper", "tool field")?;
            ensure(parsed["command"] == "snapshot", "command field")?;
            ensure(parsed["read_only"] == true, "read_only field")?;
            ensure(parsed["state"] == "Listening", "state field")?;
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// Invoke
// ---------------------------------------------------------------------------

fn invoke_checks(results: &mut Vec<CheckResult>) {
    check(
        results,
        "invoke mic: idle -> confirmed with one StartListening",
        || {
            let run = run_invoke_fake(FakeUi::new(fixtures::idle()), InvokeRequest::MicIdle);
            verify_outcome(&run, Outcome::Confirmed, "start_listening")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 1,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            ensure(run.report.dispatched, "must be dispatched")?;
            ensure(
                run.report.state_before == "IdleNotListening",
                "state before",
            )?;
            ensure(
                run.report.state_after.as_deref() == Some("Listening"),
                format!("state after {:?}", run.report.state_after),
            )?;
            ensure(
                run.ui.state() == SkydiveState::Listening,
                "fake state after",
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke mic: listening -> rejected, nothing invoked",
        || {
            let run = run_invoke_fake(FakeUi::new(fixtures::listening()), InvokeRequest::MicIdle);
            verify_outcome(&run, Outcome::Rejected, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            ensure(!run.report.dispatched, "must not be dispatched")?;
            ensure(
                run.report.state_after.is_none(),
                "state after must be unset",
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke mic: task running -> rejected, nothing invoked",
        || {
            let run = run_invoke_fake(
                FakeUi::new(fixtures::task_running(SECRET_TITLE)),
                InvokeRequest::MicIdle,
            );
            verify_outcome(&run, Outcome::Rejected, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            verify_no_title(&run.report)?;
            Ok(())
        },
    );

    check(
        results,
        "invoke mic: not running -> rejected, nothing invoked",
        || {
            let run = run_invoke_fake(FakeUi::new(UiSnapshot::default()), InvokeRequest::MicIdle);
            verify_outcome(&run, Outcome::Rejected, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke mic: UIPI barrier -> permission_blocked, nothing invoked",
        || {
            let run = run_invoke_fake(
                FakeUi::new(fixtures::blocked_by_integrity(true, CaptureState::Inactive)),
                InvokeRequest::MicIdle,
            );
            verify_outcome(&run, Outcome::PermissionBlocked, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            ensure(!run.report.dispatched, "must not be dispatched")?;
            Ok(())
        },
    );

    check(
        results,
        "invoke mic: another user -> permission_blocked, nothing invoked",
        || {
            let mut snapshot = fixtures::idle();
            snapshot.integrity.same_user = Some(false);
            let run = run_invoke_fake(FakeUi::new(snapshot), InvokeRequest::MicIdle);
            verify_outcome(&run, Outcome::PermissionBlocked, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            ensure(
                run.ui.state() == SkydiveState::IdleNotListening,
                "fake state changed",
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke mic: state unchanged -> unconfirmed after one Invoke",
        || {
            let run = run_invoke_fake(
                FakeUi::without_effect(fixtures::idle()),
                InvokeRequest::MicIdle,
            );
            verify_outcome(&run, Outcome::Unconfirmed, "start_listening")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 1,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            ensure(
                run.report.state_after.as_deref() == Some("IdleNotListening"),
                format!("state after {:?}", run.report.state_after),
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke mic: barrier at dispatch time -> permission_blocked",
        || {
            let run = run_invoke_fake(
                FakeUi::blocked_on_start(fixtures::idle(), "simulated barrier"),
                InvokeRequest::MicIdle,
            );
            verify_outcome(&run, Outcome::PermissionBlocked, "start_listening")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 1,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke stop --expect listening: listening -> confirmed",
        || {
            let run = run_invoke_fake(
                FakeUi::new(fixtures::listening()),
                InvokeRequest::StopListening,
            );
            verify_outcome(&run, Outcome::Confirmed, "stop_listening")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 1,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            ensure(
                run.report.state_after.as_deref() == Some("IdleNotListening"),
                format!("state after {:?}", run.report.state_after),
            )?;
            ensure(
                run.ui.state() == SkydiveState::IdleNotListening,
                "fake state after",
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke stop --expect listening: task running -> rejected",
        || {
            let run = run_invoke_fake(
                FakeUi::new(fixtures::task_running(SECRET_TITLE)),
                InvokeRequest::StopListening,
            );
            verify_outcome(&run, Outcome::Rejected, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke stop --expect listening: idle -> rejected",
        || {
            let run = run_invoke_fake(FakeUi::new(fixtures::idle()), InvokeRequest::StopListening);
            verify_outcome(&run, Outcome::Rejected, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke stop --expect any: task running -> StopTask only",
        || {
            let run = run_invoke_fake(
                FakeUi::new(fixtures::task_running(SECRET_TITLE)),
                InvokeRequest::StopAny,
            );
            verify_outcome(&run, Outcome::Confirmed, "stop_task")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 1,
                    },
                format!("backend calls {calls:?}"),
            )?;
            ensure(
                run.report.state_after.as_deref() == Some("IdleNotListening"),
                format!("state after {:?}", run.report.state_after),
            )?;
            verify_no_title(&run.report)?;
            Ok(())
        },
    );

    check(
        results,
        "invoke stop --expect any: listening -> StopListening only",
        || {
            let run = run_invoke_fake(FakeUi::new(fixtures::listening()), InvokeRequest::StopAny);
            verify_outcome(&run, Outcome::Confirmed, "stop_listening")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 1,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke stop --expect any: idle -> rejected",
        || {
            let run = run_invoke_fake(FakeUi::new(fixtures::idle()), InvokeRequest::StopAny);
            verify_outcome(&run, Outcome::Rejected, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke stop --expect any: barrier -> permission_blocked",
        || {
            let run = run_invoke_fake(
                FakeUi::new(fixtures::blocked_by_integrity(true, CaptureState::Inactive)),
                InvokeRequest::StopAny,
            );
            verify_outcome(&run, Outcome::PermissionBlocked, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            Ok(())
        },
    );

    check(
        results,
        "invoke stop --expect any: not running -> rejected",
        || {
            let run = run_invoke_fake(FakeUi::new(UiSnapshot::default()), InvokeRequest::StopAny);
            verify_outcome(&run, Outcome::Rejected, "none")?;
            let calls = run.ui.calls();
            ensure(
                calls
                    == Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    },
                format!("backend calls {calls:?}"),
            )?;
            Ok(())
        },
    );
}

fn verify_no_title(report: &InvokeReport) -> Result<(), String> {
    let json = report.to_json_line();
    let human = report.to_human();
    ensure(!json.contains(SECRET_TITLE), "task title leaked into JSON")?;
    ensure(
        !json.contains("ProjectSecret"),
        "task title fragment leaked into JSON",
    )?;
    ensure(
        !human.contains(SECRET_TITLE),
        "task title leaked into human output",
    )?;
    ensure(
        !human.contains("ProjectSecret"),
        "task title fragment leaked into human output",
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Privacy and output shape
// ---------------------------------------------------------------------------

fn privacy_checks(results: &mut Vec<CheckResult>) {
    check(
        results,
        "privacy: snapshot output never contains the task title",
        || {
            let ui = FakeUi::new(fixtures::task_running(SECRET_TITLE));
            let report = run_snapshot(&ui).map_err(|error| error.to_string())?;
            verify_no_title_str(&report.to_json_line(), "JSON")?;
            verify_no_title_str(&report.to_human(), "human output")?;
            Ok(())
        },
    );

    check(
        results,
        "privacy: invoke output never contains the task title",
        || {
            let run = run_invoke_fake(
                FakeUi::new(fixtures::task_running(SECRET_TITLE)),
                InvokeRequest::StopAny,
            );
            verify_no_title(&run.report)
        },
    );

    check(results, "privacy: JSON output is exactly one line", || {
        let ui = FakeUi::new(fixtures::task_running(SECRET_TITLE));
        let snapshot = run_snapshot(&ui).map_err(|error| error.to_string())?;
        ensure(
            !snapshot.to_json_line().contains('\n') && !snapshot.to_json_line().contains('\r'),
            "snapshot JSON contains a line break",
        )?;
        let run = run_invoke_fake(FakeUi::new(fixtures::idle()), InvokeRequest::MicIdle);
        let invoke_json = run.report.to_json_line();
        ensure(
            !invoke_json.contains('\n') && !invoke_json.contains('\r'),
            "invoke JSON contains a line break",
        )?;
        ensure(
            serde_json::from_str::<serde_json::Value>(&invoke_json).is_ok(),
            "invoke JSON does not parse",
        )?;
        Ok(())
    });

    check(
        results,
        "privacy: the helper never sends a shortcut",
        || {
            let run = run_invoke_fake(FakeUi::new(fixtures::idle()), InvokeRequest::MicIdle);
            ensure(
                run.sends == 0,
                format!("shortcut sent {} time(s)", run.sends),
            )
        },
    );
}

// ---------------------------------------------------------------------------
// Named-pipe round trips (real pipe server, fake UI backend)
// ---------------------------------------------------------------------------

/// The app side of a round trip, running on its own thread so that the helper
/// side (`serve-pipe`, which needs the single-threaded [`FakeUi`]) can run on
/// this thread.
struct AppSide {
    pipe_name: String,
    token: String,
    thread: std::thread::JoinHandle<Result<Vec<HelperReply>, HelperIpcError>>,
}

fn spawn_app_side(script: Vec<HelperCall>, shutdown: bool) -> Result<AppSide, String> {
    let mut server = HelperPipeServer::create().map_err(|e| format!("pipe server: {e}"))?;
    let pipe_name = server.pipe_name().to_string();
    let token = server.token().to_string();
    let thread = std::thread::spawn(move || -> Result<Vec<HelperReply>, HelperIpcError> {
        server.accept(Duration::from_secs(5), None)?;
        let mut replies = Vec::new();
        for call in script {
            let reply = server.call(call, Duration::from_secs(5), None)?;
            replies.push(reply);
            if matches!(call, HelperCall::Shutdown) {
                break;
            }
        }
        if !shutdown {
            // Simulate the app closing the pipe (or going away).
            server.disconnect();
        }
        Ok(replies)
    });
    Ok(AppSide {
        pipe_name,
        token,
        thread,
    })
}

fn join_app_side(app: AppSide) -> Result<Vec<HelperReply>, String> {
    app.thread
        .join()
        .map_err(|_| "app thread panicked".to_string())?
        .map_err(|e| format!("app side: {e}"))
}

fn pipe_checks(results: &mut Vec<CheckResult>) {
    check(
        results,
        "pipe: ping / snapshot / invoke / shutdown round trip",
        || {
            let fake = FakeUi::new(fixtures::idle());
            let app = spawn_app_side(
                vec![
                    HelperCall::Ping,
                    HelperCall::Snapshot,
                    HelperCall::Invoke(InvokeAction::StartListening),
                    HelperCall::Snapshot,
                    HelperCall::Shutdown,
                ],
                true,
            )?;
            let serve =
                crate::serve_pipe::serve(&app.pipe_name, std::process::id(), &app.token, &fake);
            let replies = join_app_side(app)?;
            let report = serve.map_err(|e| format!("serve-pipe: {e}"))?;
            ensure(
                report.ended == Some(ServeEnd::Shutdown),
                format!("unexpected end: {:?}", report.ended),
            )?;
            ensure(
                report.requests == 5 && report.snapshots == 2 && report.invokes == 1,
                format!("unexpected counts: {report:?}"),
            )?;
            ensure(
                replies
                    == vec![
                        HelperReply::Pong,
                        HelperReply::Snapshot(fixtures::idle()),
                        HelperReply::Invoked,
                        HelperReply::Snapshot(fixtures::listening()),
                        HelperReply::ShuttingDown,
                    ],
                format!("unexpected replies: {replies:?}"),
            )?;
            let calls = fake.calls();
            ensure(
                calls.start == 1 && calls.stop_listening == 0 && calls.stop_task == 0,
                format!("unexpected backend calls: {calls:?}"),
            )?;
            ensure(
                fake.state() == SkydiveState::Listening,
                format!("state is {:?}", fake.state()),
            )
        },
    );

    check(
        results,
        "pipe: a wrong token is rejected by both sides",
        || {
            let fake = FakeUi::new(fixtures::idle());
            let app = spawn_app_side(vec![], false)?;
            let wrong = "0".repeat(64);
            let serve = crate::serve_pipe::serve(&app.pipe_name, std::process::id(), &wrong, &fake);
            ensure(
                matches!(serve, Err(HelperIpcError::Rejected(_))),
                format!("helper side did not reject: {serve:?}"),
            )?;
            let app_result = app
                .thread
                .join()
                .map_err(|_| "app thread panicked".to_string())?;
            ensure(
                matches!(app_result, Err(HelperIpcError::Rejected(_))),
                format!("app side did not reject: {app_result:?}"),
            )
        },
    );

    check(
        results,
        "pipe: helper refuses a pipe server that is not its parent",
        || {
            let fake = FakeUi::new(fixtures::idle());
            let server = HelperPipeServer::create().map_err(|e| format!("pipe server: {e}"))?;
            let other_pid = std::process::id().wrapping_add(4321);
            let serve =
                crate::serve_pipe::serve(server.pipe_name(), other_pid, server.token(), &fake);
            ensure(
                matches!(serve, Err(HelperIpcError::Rejected(_))),
                format!("helper accepted a foreign parent pid: {serve:?}"),
            )?;
            ensure(
                fake.calls()
                    == (Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    }),
                "the backend was called despite the rejection",
            )
        },
    );

    check(
        results,
        "pipe: helper stops when the app closes the pipe (no orphan)",
        || {
            let fake = FakeUi::new(fixtures::idle());
            let app = spawn_app_side(vec![HelperCall::Ping], false)?;
            let serve =
                crate::serve_pipe::serve(&app.pipe_name, std::process::id(), &app.token, &fake);
            let replies = join_app_side(app)?;
            let report: ServeReport = serve.map_err(|e| format!("serve-pipe: {e}"))?;
            ensure(
                report.ended == Some(ServeEnd::ParentGone),
                format!("unexpected end: {:?}", report.ended),
            )?;
            ensure(
                replies == vec![HelperReply::Pong],
                format!("unexpected replies: {replies:?}"),
            )?;
            ensure(
                fake.calls()
                    == (Calls {
                        start: 0,
                        stop_listening: 0,
                        stop_task: 0,
                    }),
                "the backend was called without an Invoke",
            )
        },
    );

    check(
        results,
        "pipe: an invoke refused by the backend is answered as an error and changes nothing",
        || {
            // Listening + StartListening is refused by the fake backend itself.
            let fake = FakeUi::new(fixtures::listening());
            let app = spawn_app_side(
                vec![
                    HelperCall::Invoke(InvokeAction::StartListening),
                    HelperCall::Shutdown,
                ],
                true,
            )?;
            let serve =
                crate::serve_pipe::serve(&app.pipe_name, std::process::id(), &app.token, &fake);
            let app_result = app
                .thread
                .join()
                .map_err(|_| "app thread panicked".to_string())?;
            let report = serve.map_err(|e| format!("serve-pipe: {e}"))?;
            match app_result {
                Err(HelperIpcError::Remote(UiError::PreconditionFailed { action, .. })) => {
                    ensure(
                        action == InvokeAction::StartListening,
                        format!("unexpected refused action: {action:?}"),
                    )?;
                }
                other => {
                    return Err(format!("unexpected app-side result: {other:?}"));
                }
            }
            // The app-side script aborted at the error, so its pipe closed.
            ensure(
                report.ended == Some(ServeEnd::ParentGone),
                format!("unexpected end: {:?}", report.ended),
            )?;
            ensure(
                fake.state() == SkydiveState::Listening,
                format!("state changed to {:?}", fake.state()),
            )?;
            ensure(
                fake.calls().start == 1,
                format!("unexpected calls: {:?}", fake.calls()),
            )
        },
    );

    check(
        results,
        "pipe: real helper child process exits when the app disconnects",
        child_process_pipe_check,
    );
}

/// Spawns the real helper binary in `serve-pipe` mode as a child of this
/// process, pings it over the pipe, then closes the pipe and requires that the
/// child exits by itself (no orphan). Only runs when the current executable is
/// the helper binary itself (under `cargo test` it is the test harness, so this
/// item passes without spawning anything; the integration test
/// `tests/pipe_roundtrip.rs` covers the same path).
fn child_process_pipe_check() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name != "smb-skydive-helper.exe" {
        return Ok(());
    }
    let mut server = HelperPipeServer::create().map_err(|e| format!("pipe server: {e}"))?;
    let parent = std::process::id().to_string();
    let mut child = std::process::Command::new(&exe)
        .args([
            "serve-pipe",
            "--pipe",
            server.pipe_name(),
            "--parent-pid",
            parent.as_str(),
            "--token",
            server.token(),
        ])
        .spawn()
        .map_err(|e| format!("spawn helper child: {e}"))?;
    server
        .accept(Duration::from_secs(10), None)
        .map_err(|e| format!("accept helper child: {e}"))?;
    let reply = server
        .call(HelperCall::Ping, Duration::from_secs(10), None)
        .map_err(|e| format!("ping helper child: {e}"))?;
    ensure(
        reply == HelperReply::Pong,
        format!("unexpected ping reply: {reply:?}"),
    )?;
    // Drop the pipe without a shutdown: the helper must notice and exit.
    drop(server);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return ensure(
                    status.success(),
                    format!("helper child exited with {status}"),
                );
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("helper child did not exit after the pipe closed".to_string());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("wait for helper child: {e}")),
        }
    }
}

fn verify_no_title_str(text: &str, what: &str) -> Result<(), String> {
    ensure(
        !text.contains(SECRET_TITLE),
        format!("task title leaked into {what}"),
    )?;
    ensure(
        !text.contains("ProjectSecret"),
        format!("task title fragment leaked into {what}"),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_self_check_item_passes() {
        let results = run_checks();
        assert!(!results.is_empty());
        let failed: Vec<&CheckResult> =
            results.iter().filter(|item| item.result.is_err()).collect();
        assert!(failed.is_empty(), "failed self-check items: {failed:?}");
    }

    #[test]
    fn self_check_exit_code_is_zero_when_everything_passes() {
        assert_eq!(run(), exit_codes::OK);
    }
}
