//! `serve-pipe`: the elevated side of the safe named-pipe link.
//!
//! The helper connects to the single-instance pipe created by `skydive-dot-mic-bridge.exe`,
//! verifies that the pipe server is its parent process and runs as the same
//! user, proves the one-use token in the first line, watches the parent
//! process handle and then serves only the four verbs `ping`, `snapshot`,
//! `invoke(action)` and `shutdown`.
//!
//! Every `invoke` is served through the [`SkydiveUiBackend`] given to
//! [`serve`]; the real backend ([`WindowsSkydiveUia`](smb_skydive::uia::WindowsSkydiveUia))
//! re-reads the live UI and re-checks the invoke plan itself before pressing
//! anything. The token and pipe name are never printed.

use std::time::Duration;

use smb_skydive::helper_ipc::{execute_request, HelperIpcError, HelperPipeClient, HelperResponse};
use smb_skydive::uia::{InvokeAction, SkydiveUiBackend};

/// Timeout for the connect handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a [`serve`] session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeEnd {
    /// The app sent `shutdown`.
    Shutdown,
    /// The app closed the pipe, exited, or the parent process is gone.
    ParentGone,
}

impl ServeEnd {
    /// Short description for logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shutdown => "shutdown",
            Self::ParentGone => "parent-gone",
        }
    }
}

/// Counts of what a session served (never contains the token or any title).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServeReport {
    /// Total requests answered.
    pub requests: usize,
    /// Snapshot requests answered (including failed ones).
    pub snapshots: usize,
    /// Invoke requests served (including ones the backend refused).
    pub invokes: usize,
    /// How the session ended.
    pub ended: Option<ServeEnd>,
}

/// Connects to the parent's pipe, authenticates, and serves requests until
/// `shutdown`, pipe disconnect or parent exit.
///
/// Returns the session report on a clean end (shutdown or the parent going
/// away); identity/handshake failures and I/O errors are returned as
/// [`HelperIpcError`].
pub fn serve<U: SkydiveUiBackend>(
    pipe_name: &str,
    parent_pid: u32,
    token: &str,
    ui: &U,
) -> Result<ServeReport, HelperIpcError> {
    let mut client = HelperPipeClient::connect(pipe_name, parent_pid)?;
    client.handshake(token, HANDSHAKE_TIMEOUT)?;
    let mut report = ServeReport::default();
    loop {
        let request = match client.next_request() {
            Ok(request) => request,
            Err(HelperIpcError::ParentExited) | Err(HelperIpcError::Disconnected(_)) => {
                report.ended = Some(ServeEnd::ParentGone);
                return Ok(report);
            }
            Err(other) => return Err(other),
        };
        report.requests += 1;
        let (response, stop) = answer(&request, ui, &mut report);
        if client.respond(&response).is_err() {
            report.ended = Some(ServeEnd::ParentGone);
            return Ok(report);
        }
        if stop {
            report.ended = Some(ServeEnd::Shutdown);
            return Ok(report);
        }
    }
}

fn answer<U: SkydiveUiBackend>(
    request: &smb_skydive::helper_ipc::HelperRequest,
    ui: &U,
    report: &mut ServeReport,
) -> (HelperResponse, bool) {
    match request {
        smb_skydive::helper_ipc::HelperRequest::Snapshot { .. } => report.snapshots += 1,
        smb_skydive::helper_ipc::HelperRequest::Invoke { .. } => report.invokes += 1,
        _ => {}
    }
    let mut snapshot = || ui.snapshot();
    let mut invoke = |action: InvokeAction| match action {
        InvokeAction::StartListening => ui.start_listening(),
        InvokeAction::StopListening => ui.stop_listening(),
        InvokeAction::StopTask => ui.stop_task(),
        InvokeAction::StopComposer => ui.stop_composer(),
    };
    execute_request(request, &mut snapshot, &mut invoke)
}
