//! Reports printed by the helper, as one-line JSON or short human summaries.
//!
//! Every field is derived from the library's privacy-filtered types. Raw
//! element text never enters this module: window summaries carry only counts
//! of recognised elements, and pill titles are reduced to a
//! [`TitleKind`](smb_skydive::uia::TitleKind).

use serde::Serialize;
use smb_skydive::capture::CaptureState;
use smb_skydive::integrity::{integrity_name, IntegrityInfo};
use smb_skydive::uia::{
    NameKind, SkydiveElement, StateReport, TitleKind, UiSnapshot, UiWindowSnapshot,
};

/// Name written into every report.
pub const TOOL_NAME: &str = "smb-skydive-helper";

/// Version written into every report.
pub const TOOL_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Process exit codes used by `smb-skydive-helper`.
pub mod exit_codes {
    /// Success: confirmed, snapshot succeeded, or self-check passed.
    pub const OK: i32 = 0;
    /// Invoked, but the expected new state was not observed.
    pub const UNCONFIRMED: i32 = 1;
    /// Usage error; nothing was done.
    pub const USAGE: i32 = 2;
    /// Rejected: a precondition was not met and nothing was pressed.
    pub const REJECTED: i32 = 3;
    /// Permission blocked: UIPI, a higher integrity level or another user.
    /// Nothing was pressed.
    pub const PERMISSION_BLOCKED: i32 = 4;
    /// Error: the Skydive UI could not be read. Nothing was pressed.
    pub const ERROR: i32 = 5;
}

/// Overall result of an `invoke` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The action was invoked and the expected new state was observed.
    Confirmed,
    /// The action was invoked, but the expected new state was not observed.
    Unconfirmed,
    /// Nothing was pressed: a precondition was not met.
    Rejected,
    /// Nothing was pressed: Windows blocks UI Automation (UIPI, integrity
    /// level, or another user).
    PermissionBlocked,
}

impl Outcome {
    /// Lower-case name used in JSON.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Unconfirmed => "unconfirmed",
            Self::Rejected => "rejected",
            Self::PermissionBlocked => "permission_blocked",
        }
    }

    /// Process exit code for this outcome.
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Confirmed => exit_codes::OK,
            Self::Unconfirmed => exit_codes::UNCONFIRMED,
            Self::Rejected => exit_codes::REJECTED,
            Self::PermissionBlocked => exit_codes::PERMISSION_BLOCKED,
        }
    }
}

/// Serialise a report as exactly one line of JSON (no trailing newline).
pub fn to_json_line<T: Serialize>(value: &T) -> String {
    match serde_json::to_string(value) {
        Ok(line) => line,
        Err(_) => "{\"tool\":\"smb-skydive-helper\",\"outcome\":\"error\",\"error\":\"json serialisation failed\"}".to_string(),
    }
}

/// Integrity and UIPI facts, reduced to plain JSON values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IntegrityReport {
    /// Name of this process's integrity level (`"High (0x3000)"`) or
    /// `"unreadable"`.
    pub own: String,
    /// Integrity RID of this process, when readable.
    pub own_rid: Option<u32>,
    /// Name of `Skydive.exe`'s integrity level, or `"unreadable"`.
    pub target: String,
    /// Integrity RID of `Skydive.exe`, when readable.
    pub target_rid: Option<u32>,
    /// Whether `Skydive.exe` carries the UIAccess flag, when readable.
    pub target_ui_access: Option<bool>,
    /// Whether `Skydive.exe` runs as the same user, when readable.
    pub same_user: Option<bool>,
    /// True when `Skydive.exe` runs at a higher integrity level than this
    /// process.
    pub target_is_higher: bool,
    /// True when `Skydive.exe` is known to run as another user.
    pub different_user: bool,
}

impl IntegrityReport {
    /// Build from the library's integrity record.
    pub fn from_info(info: &IntegrityInfo) -> Self {
        Self {
            own: level_name(info.own_rid),
            own_rid: info.own_rid,
            target: level_name(info.target_rid),
            target_rid: info.target_rid,
            target_ui_access: info.target_ui_access,
            same_user: info.same_user,
            target_is_higher: info.target_is_higher(),
            different_user: info.different_user(),
        }
    }

    /// One-line description for human output.
    pub fn summary(&self) -> String {
        format!(
            "own={}, target={}, ui_access={}, same_user={}, target_is_higher={}, different_user={}",
            self.own,
            self.target,
            tri_option(self.target_ui_access),
            tri_option(self.same_user),
            self.target_is_higher,
            self.different_user
        )
    }
}

/// WASAPI capture state of `Skydive.exe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureReport {
    /// `"unknown"`, `"no-session"`, `"inactive"` or `"active"`.
    pub state: String,
    /// `Some(true)` while the microphone is open, `Some(false)` when
    /// confirmed closed, `None` when unreadable.
    pub microphone_open: Option<bool>,
}

impl CaptureReport {
    /// Build from the library's capture state.
    pub fn from_state(state: CaptureState) -> Self {
        Self {
            state: state.to_string(),
            microphone_open: state.active(),
        }
    }
}

/// How many times one recognised Skydive element appeared in a window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ElementCount {
    /// `AutomationId` (`x:Name`) of the element.
    pub automation_id: &'static str,
    /// Short label used in messages.
    pub element: &'static str,
    /// How many such elements the window holds.
    pub count: usize,
    /// How many of them are visible, enabled and invokable.
    pub invoke_ready: usize,
}

/// Privacy-safe summary of one recognised Skydive window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowSummary {
    /// Recognised window title (`"Skydive"` or `"Skydive task"`).
    pub title: &'static str,
    /// Total elements read from the window.
    pub total_elements: usize,
    /// Elements served by Skydive's XAML provider.
    pub xaml_elements: usize,
    /// Counts for the recognised elements, in [`SkydiveElement::ALL`] order.
    pub recognised: Vec<ElementCount>,
    /// XAML elements that are not recognised.
    pub unrecognised_xaml: usize,
    /// Non-XAML elements (window shells).
    pub other_elements: usize,
    /// Elements whose text was dropped because it was not a fixed UI string.
    pub withheld_text: usize,
    /// Classification of the pill title (never its text), when a `Title`
    /// element exists.
    pub title_kind: Option<String>,
}

impl WindowSummary {
    /// Summarise one recognised window without reading any raw text.
    pub fn from_window(window: &UiWindowSnapshot) -> Self {
        let mut recognised: Vec<ElementCount> = SkydiveElement::ALL
            .iter()
            .map(|element| ElementCount {
                automation_id: element.automation_id(),
                element: element.name(),
                count: 0,
                invoke_ready: 0,
            })
            .collect();
        let mut total = 0;
        let mut xaml = 0;
        let mut unrecognised = 0;
        let mut other = 0;
        let mut withheld = 0;
        let mut title_kind = None;

        for element in &window.elements {
            total += 1;
            if element.name_kind == NameKind::Redacted {
                withheld += 1;
            }
            if !element.is_xaml() {
                other += 1;
                continue;
            }
            xaml += 1;
            match element.known_element() {
                Some(known) => {
                    if let Some(slot) = recognised
                        .iter_mut()
                        .find(|slot| slot.automation_id == known.automation_id())
                    {
                        slot.count += 1;
                        if element.invoke_ready() {
                            slot.invoke_ready += 1;
                        }
                    }
                    if known == SkydiveElement::Title && title_kind.is_none() {
                        title_kind = Some(element.title_kind().to_string());
                    }
                }
                None => unrecognised += 1,
            }
        }

        Self {
            title: window.kind.title(),
            total_elements: total,
            xaml_elements: xaml,
            recognised,
            unrecognised_xaml: unrecognised,
            other_elements: other,
            withheld_text: withheld,
            title_kind,
        }
    }

    /// One-line description for human output.
    pub fn summary(&self) -> String {
        let mut pieces = vec![format!("{} elements", self.total_elements)];
        pieces.push(format!("xaml {}", self.xaml_elements));
        let found: Vec<String> = self
            .recognised
            .iter()
            .filter(|slot| slot.count > 0)
            .map(|slot| {
                format!(
                    "{} x{} (ready {})",
                    slot.element, slot.count, slot.invoke_ready
                )
            })
            .collect();
        if found.is_empty() {
            pieces.push("recognised: none".to_string());
        } else {
            pieces.push(format!("recognised: {}", found.join(", ")));
        }
        pieces.push(format!("unrecognised xaml {}", self.unrecognised_xaml));
        pieces.push(format!("other {}", self.other_elements));
        pieces.push(format!("withheld text {}", self.withheld_text));
        if let Some(kind) = &self.title_kind {
            pieces.push(format!("title kind {kind}"));
        }
        pieces.join(", ")
    }
}

/// Result of the read-only `snapshot` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SnapshotReport {
    /// Always `"smb-skydive-helper"`.
    pub tool: &'static str,
    /// Helper version.
    pub version: &'static str,
    /// Always `"snapshot"`.
    pub command: &'static str,
    /// Always `true`: this command never presses anything.
    pub read_only: bool,
    /// Classified Skydive state.
    pub state: String,
    /// Short explanation of the decision.
    pub reason: String,
    /// Evidence items used for the decision.
    pub evidence: Vec<String>,
    /// Whether Windows hides Skydive's UI from this process (UIPI).
    pub uipi_blocked: bool,
    /// Integrity facts.
    pub integrity: IntegrityReport,
    /// WASAPI capture state of `Skydive.exe`.
    pub capture: CaptureReport,
    /// Whether a `Skydive.exe` process exists.
    pub skydive_process_present: bool,
    /// Number of `Skydive.exe` processes found.
    pub process_count: usize,
    /// Whether a recognised window is the task pill.
    pub has_task_window: bool,
    /// Classification of the pill title (never the text), when read.
    pub task_title_kind: Option<String>,
    /// Number of XAML elements read across recognised windows.
    pub xaml_elements: usize,
    /// True when the state was decided by a rule not yet confirmed on a real
    /// machine.
    pub unverified_rule: bool,
    /// Whether every recognised window was read without errors.
    pub snapshot_complete: bool,
    /// Per-window summaries in the order the windows were read.
    pub windows: Vec<WindowSummary>,
    /// Visible Skydive windows that are not recognised.
    pub unrecognised_windows: usize,
    /// Auxiliary (taskbar or minimized) Skydive windows skipped.
    pub auxiliary_windows_skipped: usize,
    /// Errors hit while reading the UI.
    pub errors: Vec<String>,
}

impl SnapshotReport {
    /// Build the report from a raw snapshot and its evaluated state.
    pub fn from_snapshot(snapshot: &UiSnapshot, state: &StateReport) -> Self {
        Self {
            tool: TOOL_NAME,
            version: TOOL_VERSION,
            command: "snapshot",
            read_only: true,
            state: state.state.to_string(),
            reason: state.reason.clone(),
            evidence: state.evidence.clone(),
            uipi_blocked: state.detail.uipi_blocked,
            integrity: IntegrityReport::from_info(&state.detail.integrity),
            capture: CaptureReport::from_state(state.detail.capture),
            skydive_process_present: snapshot.process_present,
            process_count: snapshot.process_ids.len(),
            has_task_window: state.detail.has_task_window,
            task_title_kind: state.detail.task_title.map(title_kind_text),
            xaml_elements: state.detail.xaml_elements,
            unverified_rule: state.detail.unverified_rule,
            snapshot_complete: snapshot.complete,
            windows: snapshot
                .windows
                .iter()
                .map(WindowSummary::from_window)
                .collect(),
            unrecognised_windows: snapshot.unrecognised_windows,
            auxiliary_windows_skipped: snapshot.auxiliary_windows_skipped,
            errors: snapshot.errors.clone(),
        }
    }

    /// Serialise as one line of JSON.
    pub fn to_json_line(&self) -> String {
        to_json_line(self)
    }

    /// Concise human-readable summary.
    pub fn to_human(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{TOOL_NAME} {TOOL_VERSION} - snapshot (read-only)\n"
        ));
        out.push_str(&format!("state        : {}\n", self.state));
        out.push_str(&format!("reason       : {}\n", self.reason));
        out.push_str(&format!(
            "integrity    : {}, uipi_blocked={}\n",
            self.integrity.summary(),
            self.uipi_blocked
        ));
        out.push_str(&format!(
            "capture      : {} (microphone_open={})\n",
            self.capture.state,
            tri_option(self.capture.microphone_open)
        ));
        out.push_str(&format!(
            "process      : present={} (count {})\n",
            self.skydive_process_present, self.process_count
        ));
        out.push_str(&format!(
            "task window  : has_task_window={}, title kind={}\n",
            self.has_task_window,
            self.task_title_kind.as_deref().unwrap_or("none")
        ));
        out.push_str(&format!(
            "xaml elements: {} (unverified_rule={})\n",
            self.xaml_elements, self.unverified_rule
        ));
        out.push_str(&format!(
            "snapshot     : complete={} (unrecognised windows {}, auxiliary skipped {})\n",
            self.snapshot_complete, self.unrecognised_windows, self.auxiliary_windows_skipped
        ));
        if self.windows.is_empty() {
            out.push_str("windows      : none\n");
        } else {
            out.push_str("windows      :\n");
            for window in &self.windows {
                out.push_str(&format!("  - \"{}\": {}\n", window.title, window.summary()));
            }
        }
        if self.evidence.is_empty() {
            out.push_str("evidence     : none\n");
        } else {
            out.push_str("evidence     :\n");
            for item in &self.evidence {
                out.push_str(&format!("  - {item}\n"));
            }
        }
        if self.errors.is_empty() {
            out.push_str("errors       : none");
        } else {
            out.push_str("errors       :\n");
            for error in &self.errors {
                out.push_str(&format!("  - {error}\n"));
            }
            out.pop();
        }
        out
    }
}

/// Result of an `invoke` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InvokeReport {
    /// Always `"smb-skydive-helper"`.
    pub tool: &'static str,
    /// Helper version.
    pub version: &'static str,
    /// Always `"invoke"`.
    pub command: &'static str,
    /// `"mic"` or `"stop"`.
    pub action: &'static str,
    /// `"idle"`, `"listening"` or `"any"`.
    pub expect: &'static str,
    /// Controller step that was attempted: `"start_listening"`,
    /// `"stop_listening"`, `"stop_task"`, or `"none"` when the helper
    /// refused before dispatching anything.
    pub step: &'static str,
    /// Outcome of the command.
    pub outcome: Outcome,
    /// True when the controller action was dispatched (the backend may still
    /// have refused inside).
    pub dispatched: bool,
    /// Explanation of the outcome, including the controller's message.
    pub message: String,
    /// State observed before any action.
    pub state_before: String,
    /// Reason recorded with the state before any action.
    pub reason_before: String,
    /// State observed after the controller finished, when it was dispatched.
    pub state_after: Option<String>,
    /// Reason recorded with the state after the controller finished.
    pub reason_after: Option<String>,
    /// Evidence behind the state before any action.
    pub evidence_before: Vec<String>,
    /// Evidence behind the state after the controller finished.
    pub evidence_after: Vec<String>,
    /// Whether Windows hides Skydive's UI from this process (UIPI), before
    /// any action.
    pub uipi_blocked: bool,
    /// Integrity facts, before any action.
    pub integrity: IntegrityReport,
    /// WASAPI capture state, before any action.
    pub capture: CaptureReport,
    /// Whether a task pill window existed, before any action.
    pub has_task_window: bool,
}

impl InvokeReport {
    /// Serialise as one line of JSON.
    pub fn to_json_line(&self) -> String {
        to_json_line(self)
    }

    /// Concise human-readable summary.
    pub fn to_human(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{TOOL_NAME} {TOOL_VERSION} - invoke {} (--expect {})\n",
            self.action, self.expect
        ));
        out.push_str(&format!(
            "outcome      : {} (exit {})\n",
            self.outcome.as_str(),
            self.outcome.exit_code()
        ));
        out.push_str(&format!("step         : {}\n", self.step));
        out.push_str(&format!("dispatched   : {}\n", self.dispatched));
        out.push_str(&format!("message      : {}\n", self.message));
        out.push_str(&format!(
            "state before : {} - {}\n",
            self.state_before, self.reason_before
        ));
        out.push_str(&format!(
            "integrity    : {}, uipi_blocked={}\n",
            self.integrity.summary(),
            self.uipi_blocked
        ));
        out.push_str(&format!(
            "capture      : {} (microphone_open={})\n",
            self.capture.state,
            tri_option(self.capture.microphone_open)
        ));
        match (&self.state_after, &self.reason_after) {
            (Some(state), Some(reason)) => {
                out.push_str(&format!("state after  : {state} - {reason}\n"));
            }
            (Some(state), None) => {
                out.push_str(&format!("state after  : {state}\n"));
            }
            _ => out.push_str("state after  : (not observed: nothing was dispatched)\n"),
        }
        if !self.evidence_after.is_empty() {
            out.push_str("evidence     :\n");
            for item in &self.evidence_after {
                out.push_str(&format!("  - {item}\n"));
            }
            out.pop();
        }
        out
    }
}

/// JSON report printed when a command fails before producing its normal
/// report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorReport {
    /// Always `"smb-skydive-helper"`.
    pub tool: &'static str,
    /// Helper version.
    pub version: &'static str,
    /// Command that failed (`"snapshot"` or `"invoke"`).
    pub command: &'static str,
    /// Always `"error"`.
    pub outcome: &'static str,
    /// Error message.
    pub error: String,
}

impl ErrorReport {
    /// Build an error report for `command`.
    pub fn new(command: &'static str, error: impl Into<String>) -> Self {
        Self {
            tool: TOOL_NAME,
            version: TOOL_VERSION,
            command,
            outcome: "error",
            error: error.into(),
        }
    }

    /// Serialise as one line of JSON.
    pub fn to_json_line(&self) -> String {
        to_json_line(self)
    }
}

fn level_name(rid: Option<u32>) -> String {
    match rid {
        Some(rid) => format!("{} (0x{rid:04X})", integrity_name(rid)),
        None => "unreadable".to_string(),
    }
}

fn title_kind_text(kind: TitleKind) -> String {
    kind.to_string()
}

fn tri_option(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smb_skydive::uia::{evaluate_snapshot, fixtures};

    const SECRET: &str = "ProjectSecretTitle-Zx9Q4m";

    #[test]
    fn snapshot_report_is_one_json_line_without_the_task_title() {
        let snapshot = fixtures::task_running(SECRET);
        let state = evaluate_snapshot(&snapshot);
        let report = SnapshotReport::from_snapshot(&snapshot, &state);
        let json = report.to_json_line();
        let human = report.to_human();

        assert!(!json.contains('\n'), "JSON must be a single line");
        assert!(!json.contains(SECRET), "task title leaked into JSON");
        assert!(
            !human.contains(SECRET),
            "task title leaked into human output"
        );
        assert!(json.contains("\"state\":\"TaskRunning\""));
        assert!(json.contains("\"read_only\":true"));
        assert!(json.contains("\"title_kind\":\"other-task\""));
        assert_eq!(report.task_title_kind.as_deref(), Some("other-task"));
        assert!(report.has_task_window);
        assert!(report
            .windows
            .iter()
            .any(|window| window.title == "Skydive task" && window.withheld_text >= 1));
    }

    #[test]
    fn snapshot_report_matches_the_idle_fixture() {
        let snapshot = fixtures::idle();
        let state = evaluate_snapshot(&snapshot);
        let report = SnapshotReport::from_snapshot(&snapshot, &state);

        assert_eq!(report.state, "IdleNotListening");
        assert_eq!(report.command, "snapshot");
        assert!(report.read_only);
        assert!(report.skydive_process_present);
        assert_eq!(report.process_count, snapshot.process_ids.len());
        assert!(!report.has_task_window);
        assert_eq!(report.windows.len(), 1);
        let main = &report.windows[0];
        assert_eq!(main.title, "Skydive");
        let mic = main
            .recognised
            .iter()
            .find(|slot| slot.automation_id == "Mic")
            .expect("Mic slot");
        assert_eq!(mic.count, 1);
        assert!(mic.invoke_ready >= 1);
    }

    #[test]
    fn integrity_report_uses_level_names() {
        let snapshot = fixtures::idle();
        let state = evaluate_snapshot(&snapshot);
        let report = IntegrityReport::from_info(&state.detail.integrity);
        assert!(report.own.starts_with("High"), "own was {}", report.own);
        assert!(
            report.target.starts_with("High"),
            "target was {}",
            report.target
        );
        assert!(report.own_rid.is_some());
        assert!(!report.target_is_higher);
        assert!(!report.different_user);
    }

    #[test]
    fn outcome_exit_codes_are_distinct() {
        let codes: Vec<i32> = [
            Outcome::Confirmed,
            Outcome::Unconfirmed,
            Outcome::Rejected,
            Outcome::PermissionBlocked,
        ]
        .into_iter()
        .map(Outcome::exit_code)
        .collect();
        assert_eq!(codes, vec![0, 1, 3, 4]);
        assert_eq!(Outcome::PermissionBlocked.as_str(), "permission_blocked");
    }
}
