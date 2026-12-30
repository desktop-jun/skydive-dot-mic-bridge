//! A [`SkydiveUiBackend`] that reaches Skydive through the elevated helper.
//!
//! [`HelperBackedSkydiveUi`] keeps a local medium-integrity
//! [`WindowsSkydiveUia`] for its read-only snapshot fallback, and an optional
//! connection to `smb-skydive-helper.exe serve-pipe` over the safe named pipe
//! of [`crate::helper_ipc`]:
//!
//! * **Not connected** — `snapshot()` falls back to the local reader, which
//!   still honestly reports the UIPI barrier, the measured WASAPI capture state
//!   and whether a Skydive task window exists. `invoke*()` does nothing and
//!   returns [`UiError::Blocked`] with the "enable Skydive control" message.
//! * **Connected** — `snapshot()` and `invoke*()` are served by the elevated
//!   helper (which re-reads the live UI and re-checks the invoke plan itself
//!   before pressing anything).
//!
//! [`enable_helper`](HelperBackedSkydiveUi::enable_helper) launches *this same
//! executable* again with [`SELF_HELPER_FLAG`] (`--skydive-helper`) using
//! `ShellExecuteExW(runas)` + `SW_HIDE` and waits for the authenticated
//! connection, so the app ships and runs as a single `skydive-dot-mic-bridge.exe` file.
//! [`enable_helper_at`](HelperBackedSkydiveUi::enable_helper_at) keeps the
//! separate-executable form (`smb-skydive-helper.exe serve-pipe ...`) for
//! development and diagnostics. [`disable_helper`](HelperBackedSkydiveUi::disable_helper)
//! sends `shutdown` and disconnects. `Drop` always sends `shutdown`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessId, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};

use crate::helper_ipc::{
    HelperCall, HelperIpcError, HelperPipeServer, HelperReply, DEFAULT_CONNECT_TIMEOUT,
    DEFAULT_REQUEST_TIMEOUT,
};
use crate::uia::{
    InvokeAction, LightSignal, SkydiveUiBackend, UiError, UiSnapshot, WindowsSkydiveUia,
};

/// File name of the optional stand-alone helper executable
/// (`smb-skydive-helper.exe`, used only by [`HelperBackedSkydiveUi::enable_helper_at`]
/// for development and diagnostics; the app itself does not need it).
pub const HELPER_EXE_NAME: &str = "smb-skydive-helper.exe";

/// Command-line flag that switches `skydive-dot-mic-bridge.exe` into the embedded helper
/// mode. `skydive-dot-mic-bridge.exe --skydive-helper --pipe <name> --parent-pid <pid> --token <token>`
/// behaves exactly like `smb-skydive-helper.exe serve-pipe ...` and nothing else.
pub const SELF_HELPER_FLAG: &str = "--skydive-helper";

/// Sub-command of the stand-alone `smb-skydive-helper.exe` used by
/// [`HelperBackedSkydiveUi::enable_helper_at`].
const SERVE_PIPE_SUBCOMMAND: &str = "serve-pipe";

/// `STILL_ACTIVE` return value of `GetExitCodeProcess`.
const STILL_ACTIVE: u32 = 259;

/// `SW_HIDE` window show command for the launched helper.
const SW_HIDE: i32 = 0;

/// How long [`HelperBackedSkydiveUi::disable_helper`] waits for the helper to
/// exit after `shutdown` before terminating it.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

/// How long the link may stay silent before
/// [`SkydiveUiBackend::light_signal`] sends one `ping`.
///
/// While nothing changes the app asks the helper for nothing, so without
/// this a helper that hangs would only be noticed at the next button press.
/// A `ping` is answered by the helper alone; it does not read the Skydive UI.
pub const HELPER_PING_INTERVAL: Duration = Duration::from_secs(30);

/// How long a liveness `ping` may take.
const HELPER_PING_TIMEOUT: Duration = Duration::from_secs(2);

/// State of the helper link, as reported by
/// [`HelperBackedSkydiveUi::helper_status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperStatus {
    /// No helper is connected (the local read-only fallback is in use).
    Disconnected,
    /// The helper was launched with elevation and the connection is being
    /// established.
    Starting,
    /// A helper is connected, authenticated and serving requests.
    Connected {
        /// Process id of the connected helper.
        pid: u32,
    },
    /// The last launch attempt or the last connection failed.
    Error(String),
}

/// Result of [`HelperBackedSkydiveUi::enable_helper`] /
/// [`HelperBackedSkydiveUi::enable_helper_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperEnableOutcome {
    /// The helper connected and passed the handshake.
    Connected {
        /// Process id of the connected helper.
        pid: u32,
    },
    /// The user declined the UAC prompt (the helper was not started).
    Cancelled,
    /// The helper executable was not found at the given path.
    NotFound,
    /// The helper connected but failed an identity or handshake check
    /// (different user, different parent, wrong token, ...).
    Rejected(String),
    /// Launching or connecting failed for another reason (including timeout).
    Failed(String),
}

impl HelperEnableOutcome {
    /// Whether the outcome is [`HelperEnableOutcome::Connected`].
    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Connected { .. })
    }

    /// A short human-readable description.
    pub fn summary(&self) -> String {
        match self {
            Self::Connected { pid } => format!("connected (helper pid {pid})"),
            Self::Cancelled => "the elevation prompt was canceled".to_string(),
            Self::NotFound => format!("{HELPER_EXE_NAME} was not found at the given path"),
            Self::Rejected(reason) => format!("the helper was rejected: {reason}"),
            Self::Failed(reason) => format!("the helper could not be started: {reason}"),
        }
    }
}

struct ConnectedHelper {
    server: HelperPipeServer,
    helper_process: Option<OwnedHandle>,
    pid: u32,
}

struct Inner {
    local: WindowsSkydiveUia,
    connected: Option<ConnectedHelper>,
    status: HelperStatus,
    connect_timeout: Duration,
    request_timeout: Duration,
    ping_interval: Duration,
    /// When the helper last answered a request.
    last_answer: Instant,
}

impl Inner {
    fn call(&mut self, call: HelperCall, timeout: Duration) -> Result<HelperReply, HelperIpcError> {
        let Some(conn) = self.connected.as_mut() else {
            return Err(HelperIpcError::Disconnected(
                "no helper is connected".to_string(),
            ));
        };
        let reply = conn
            .server
            .call(call, timeout, conn.helper_process.as_ref());
        if reply.is_ok() {
            self.last_answer = Instant::now();
        }
        reply
    }

    /// Notice a helper that is gone or hangs, without reading the Skydive UI.
    ///
    /// The process handle is checked on every call (a local, instant check).
    /// A `ping` is sent only after the link has been silent for
    /// `ping_interval`.
    fn check_helper(&mut self) {
        let Some(conn) = self.connected.as_ref() else {
            return;
        };
        if conn.helper_process.as_ref().is_some_and(has_exited) {
            self.drop_connection("the helper process exited".to_string());
            return;
        }
        if self.last_answer.elapsed() < self.ping_interval {
            return;
        }
        match self.call(HelperCall::Ping, HELPER_PING_TIMEOUT) {
            Ok(HelperReply::Pong) => {}
            Ok(_) => self.drop_connection("the helper sent an unexpected ping reply".to_string()),
            Err(error) => self.drop_connection(format!("helper link lost: {error}")),
        }
    }

    fn drop_connection(&mut self, message: String) {
        // Dropping the server disconnects the pipe; the helper sees the broken
        // pipe and exits on its own.
        self.connected = None;
        self.status = HelperStatus::Error(message);
    }
}

/// See the [module documentation](self).
pub struct HelperBackedSkydiveUi {
    inner: RefCell<Inner>,
}

impl HelperBackedSkydiveUi {
    /// Creates the backend with the local (medium-integrity) reader and no
    /// helper connection yet.
    pub fn new() -> Result<Self, UiError> {
        let local = WindowsSkydiveUia::new()?;
        Ok(Self {
            inner: RefCell::new(Inner {
                local,
                connected: None,
                status: HelperStatus::Disconnected,
                connect_timeout: DEFAULT_CONNECT_TIMEOUT,
                request_timeout: DEFAULT_REQUEST_TIMEOUT,
                ping_interval: HELPER_PING_INTERVAL,
                last_answer: Instant::now(),
            }),
        })
    }

    /// Overrides how long the link may stay silent before a liveness `ping`
    /// (default [`HELPER_PING_INTERVAL`]).
    pub fn with_ping_interval(&mut self, interval: Duration) -> &mut Self {
        self.inner.borrow_mut().ping_interval = interval;
        self
    }

    /// Overrides the timeout used while waiting for the helper to connect
    /// (default [`DEFAULT_CONNECT_TIMEOUT`]).
    pub fn with_connect_timeout(&mut self, timeout: Duration) -> &mut Self {
        self.inner.borrow_mut().connect_timeout = timeout;
        self
    }

    /// Overrides the timeout of a single request/response round trip (default
    /// [`DEFAULT_REQUEST_TIMEOUT`]).
    pub fn with_request_timeout(&mut self, timeout: Duration) -> &mut Self {
        self.inner.borrow_mut().request_timeout = timeout;
        self
    }

    /// The current state of the helper link.
    pub fn helper_status(&self) -> HelperStatus {
        self.inner.borrow().status.clone()
    }

    /// Whether an authenticated helper is connected.
    pub fn is_helper_connected(&self) -> bool {
        self.inner.borrow().connected.is_some()
    }

    /// Launches *this same executable* again with [`SELF_HELPER_FLAG`]
    /// (`--skydive-helper`) using `ShellExecuteExW(runas)` + `SW_HIDE`, passes
    /// it the pipe name, parent process id and one-use token, and waits for the
    /// authenticated connection. No separate helper executable is needed.
    pub fn enable_helper(&mut self) -> HelperEnableOutcome {
        let exe = match std::env::current_exe() {
            Ok(path) => path,
            Err(err) => {
                let message = format!("could not locate the current executable: {err}");
                self.inner.borrow_mut().status = HelperStatus::Error(message.clone());
                return HelperEnableOutcome::Failed(message);
            }
        };
        self.enable_helper_with_command(&exe, SELF_HELPER_FLAG, true)
    }

    /// Same as [`Self::enable_helper`], with an explicit stand-alone helper
    /// executable (`smb-skydive-helper.exe serve-pipe ...`). Kept for
    /// development and diagnostics; the shipped app does not need it.
    pub fn enable_helper_at(&mut self, helper_exe: &Path) -> HelperEnableOutcome {
        self.enable_helper_with_command(helper_exe, SERVE_PIPE_SUBCOMMAND, false)
    }

    fn enable_helper_with_command(
        &mut self,
        helper_exe: &Path,
        command: &str,
        embedded: bool,
    ) -> HelperEnableOutcome {
        let mut inner = self.inner.borrow_mut();
        if let Some(conn) = &inner.connected {
            return HelperEnableOutcome::Connected { pid: conn.pid };
        }
        if !helper_exe.is_file() {
            let message = if embedded {
                format!(
                    "the current executable was not found at {}",
                    helper_exe.display()
                )
            } else {
                format!(
                    "{HELPER_EXE_NAME} was not found at {}",
                    helper_exe.display()
                )
            };
            inner.status = HelperStatus::Error(message);
            return HelperEnableOutcome::NotFound;
        }
        let mut server = match HelperPipeServer::create() {
            Ok(server) => server,
            Err(err) => {
                let message = format!("could not create the helper pipe: {err}");
                inner.status = HelperStatus::Error(message.clone());
                return HelperEnableOutcome::Failed(message);
            }
        };
        let params = helper_command_line(
            command,
            server.pipe_name(),
            std::process::id(),
            server.token(),
        );
        let process = match launch_elevated_helper(helper_exe, &params) {
            Ok(process) => process,
            Err(HelperEnableOutcome::Cancelled) => {
                inner.status = HelperStatus::Disconnected;
                return HelperEnableOutcome::Cancelled;
            }
            Err(outcome) => {
                inner.status = HelperStatus::Error(outcome.summary());
                return outcome;
            }
        };
        // SAFETY: `process` is a valid handle returned by ShellExecuteExW.
        let pid = unsafe { GetProcessId(raw_handle(&process)) };
        inner.status = HelperStatus::Starting;
        match server.accept(inner.connect_timeout, Some(&process)) {
            Ok(()) => {
                inner.status = HelperStatus::Connected { pid };
                inner.last_answer = Instant::now();
                inner.connected = Some(ConnectedHelper {
                    server,
                    helper_process: Some(process),
                    pid,
                });
                HelperEnableOutcome::Connected { pid }
            }
            Err(err) => {
                // Never leave a half-started helper behind.
                terminate_if_running(&process);
                let outcome = match err {
                    HelperIpcError::Rejected(reason) => HelperEnableOutcome::Rejected(reason),
                    other => HelperEnableOutcome::Failed(other.to_string()),
                };
                inner.status = HelperStatus::Error(outcome.summary());
                outcome
            }
        }
    }

    /// Sends `shutdown` to the connected helper, waits briefly for it to exit,
    /// terminates it if it does not, and disconnects. Safe to call when no
    /// helper is connected.
    pub fn disable_helper(&mut self) {
        let mut inner = self.inner.borrow_mut();
        if let Some(mut conn) = inner.connected.take() {
            let _ = conn
                .server
                .call(HelperCall::Shutdown, Duration::from_secs(2), None);
            conn.server.disconnect();
            if let Some(process) = conn.helper_process.as_ref() {
                // SAFETY: `process` is our launched helper process handle.
                unsafe {
                    let _ =
                        WaitForSingleObject(raw_handle(process), SHUTDOWN_WAIT.as_millis() as u32);
                }
                terminate_if_running(process);
            }
        }
        inner.status = HelperStatus::Disconnected;
    }

    fn invoke(&self, action: InvokeAction) -> Result<(), UiError> {
        let mut inner = self.inner.borrow_mut();
        if inner.connected.is_none() {
            return Err(UiError::Blocked(
                smb_core::status::skydive_permission_required_message().to_string(),
            ));
        }
        let timeout = inner.request_timeout;
        match inner.call(HelperCall::Invoke(action), timeout) {
            Ok(HelperReply::Invoked) => Ok(()),
            Ok(_) => Err(UiError::Automation(
                "the helper sent an unexpected invoke reply".to_string(),
            )),
            Err(HelperIpcError::Remote(error)) => Err(error),
            Err(other) => {
                let message = format!("helper link lost while invoking {action:?}: {other}");
                inner.drop_connection(message.clone());
                Err(UiError::Automation(message))
            }
        }
    }
}

impl SkydiveUiBackend for HelperBackedSkydiveUi {
    fn snapshot(&self) -> Result<UiSnapshot, UiError> {
        let mut inner = self.inner.borrow_mut();
        if inner.connected.is_some() {
            let timeout = inner.request_timeout;
            match inner.call(HelperCall::Snapshot, timeout) {
                Ok(HelperReply::Snapshot(snapshot)) => return Ok(snapshot),
                Ok(_) => inner
                    .drop_connection("the helper sent an unexpected snapshot reply".to_string()),
                Err(HelperIpcError::Remote(error)) => return Err(error),
                Err(other) => inner.drop_connection(format!("helper link lost: {other}")),
            }
        }
        inner.local.snapshot()
    }

    /// Always read by the local medium-integrity reader, connected or not:
    /// the process list, the window list and the capture session. Nothing
    /// is asked of the helper's UI reader and nothing reaches `Skydive.exe`,
    /// so this is what a caller polls while it waits. It is also where a
    /// helper that has gone away is noticed (see [`HELPER_PING_INTERVAL`]).
    fn light_signal(&self) -> Option<LightSignal> {
        let mut inner = self.inner.borrow_mut();
        inner.check_helper();
        inner.local.light_signal()
    }

    fn start_listening(&self) -> Result<(), UiError> {
        self.invoke(InvokeAction::StartListening)
    }

    fn stop_listening(&self) -> Result<(), UiError> {
        self.invoke(InvokeAction::StopListening)
    }

    fn stop_task(&self) -> Result<(), UiError> {
        self.invoke(InvokeAction::StopTask)
    }

    fn stop_composer(&self) -> Result<(), UiError> {
        self.invoke(InvokeAction::StopComposer)
    }
}

impl Drop for HelperBackedSkydiveUi {
    fn drop(&mut self) {
        self.disable_helper();
    }
}

/// The command line passed to the elevated helper process: either the
/// embedded mode of this executable ([`SELF_HELPER_FLAG`]) or the stand-alone
/// `serve-pipe` sub-command.
fn helper_command_line(command: &str, pipe_name: &str, parent_pid: u32, token: &str) -> String {
    format!("{command} --pipe \"{pipe_name}\" --parent-pid {parent_pid} --token {token}")
}

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn raw_handle(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle() as isize)
}

fn owned_from_handle(handle: HANDLE) -> OwnedHandle {
    // SAFETY: the handle was returned by ShellExecuteExW with
    // SEE_MASK_NOCLOSEPROCESS and is owned by us.
    unsafe { OwnedHandle::from_raw_handle(handle.0 as *mut c_void as RawHandle) }
}

/// Whether `process` has exited (an instant, local check).
fn has_exited(process: &OwnedHandle) -> bool {
    // SAFETY: `process` is a valid process handle owned by the caller.
    unsafe { WaitForSingleObject(raw_handle(process), 0) == WAIT_OBJECT_0 }
}

/// Terminates `process` if it is still running; does nothing otherwise.
fn terminate_if_running(process: &OwnedHandle) {
    let mut code = 0u32;
    // SAFETY: `process` is a valid process handle owned by the caller.
    let ok = unsafe { GetExitCodeProcess(raw_handle(process), &mut code) }.is_ok();
    if ok && code == STILL_ACTIVE {
        // SAFETY: terminating our own launched helper.
        let _ = unsafe { TerminateProcess(raw_handle(process), 1) };
    }
}

/// Launches the helper with `ShellExecuteExW(runas)` + `SW_HIDE`.
fn launch_elevated_helper(
    helper_exe: &Path,
    params: &str,
) -> Result<OwnedHandle, HelperEnableOutcome> {
    let exe_wide = wide_null(&helper_exe.to_string_lossy());
    let params_wide = wide_null(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe_wide.as_ptr()),
        lpParameters: PCWSTR(params_wide.as_ptr()),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: `info` is fully initialised and the wide strings outlive the call.
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => {
            if info.hProcess.0 == 0 {
                return Err(HelperEnableOutcome::Failed(
                    "ShellExecuteExW returned no process handle".to_string(),
                ));
            }
            Ok(owned_from_handle(info.hProcess))
        }
        Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => {
            Err(HelperEnableOutcome::Cancelled)
        }
        Err(err) => Err(HelperEnableOutcome::Failed(format!(
            "ShellExecuteExW failed: {}",
            err.message()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;

    use super::*;
    use crate::helper_ipc::HelperPipeClient;
    use crate::uia::fixtures;
    use smb_core::status::SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA;

    #[test]
    fn disconnected_backend_blocks_invoke_and_falls_back_to_the_local_reader() {
        let ui = HelperBackedSkydiveUi::new().expect("local reader");
        assert_eq!(ui.helper_status(), HelperStatus::Disconnected);
        assert!(!ui.is_helper_connected());

        // The local read-only snapshot still works (content depends on the
        // live environment, so only its success is asserted).
        let _snapshot = ui.snapshot().expect("local snapshot");

        // No helper connected: invoke is refused without doing anything.
        for action in [
            InvokeAction::StartListening,
            InvokeAction::StopListening,
            InvokeAction::StopTask,
        ] {
            let result = ui.invoke(action);
            assert!(
                matches!(&result, Err(UiError::Blocked(message)) if message == SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA),
                "{action:?}: {result:?}"
            );
        }
        assert_eq!(ui.helper_status(), HelperStatus::Disconnected);
    }

    #[test]
    fn the_embedded_helper_command_line_reuses_this_executable() {
        assert_eq!(SELF_HELPER_FLAG, "--skydive-helper");
        assert_eq!(
            helper_command_line(
                SELF_HELPER_FLAG,
                r"\\.\pipe\SkydiveDotMicBridge-skydive-helper-x",
                1234,
                "abcd"
            ),
            r#"--skydive-helper --pipe "\\.\pipe\SkydiveDotMicBridge-skydive-helper-x" --parent-pid 1234 --token abcd"#
        );
        // The stand-alone form is kept for development and diagnostics.
        assert!(
            helper_command_line(SERVE_PIPE_SUBCOMMAND, r"\\.\pipe\y", 1, "00")
                .starts_with("serve-pipe --pipe ")
        );
    }

    #[test]
    fn a_missing_helper_executable_is_reported_as_not_found() {
        let mut ui = HelperBackedSkydiveUi::new().expect("local reader");
        let missing = std::env::temp_dir()
            .join("smb-no-such-helper-dir")
            .join(HELPER_EXE_NAME);
        let outcome = ui.enable_helper_at(&missing);
        assert_eq!(outcome, HelperEnableOutcome::NotFound);
        assert!(!outcome.is_connected());
        assert!(matches!(ui.helper_status(), HelperStatus::Error(_)));
        // disable is a harmless no-op
        ui.disable_helper();
        assert_eq!(ui.helper_status(), HelperStatus::Disconnected);
    }

    /// How many requests of each kind a fake helper has answered.
    #[derive(Default)]
    struct Served {
        pings: AtomicUsize,
        snapshots: AtomicUsize,
    }

    fn connect_fake_helper(
        ui: &HelperBackedSkydiveUi,
        snapshot_fixture: UiSnapshot,
        invoke_result: Result<(), UiError>,
    ) -> mpsc::Receiver<(HelperCall, String)> {
        connect_counting_helper(ui, snapshot_fixture, invoke_result).0
    }

    fn connect_counting_helper(
        ui: &HelperBackedSkydiveUi,
        snapshot_fixture: UiSnapshot,
        invoke_result: Result<(), UiError>,
    ) -> (mpsc::Receiver<(HelperCall, String)>, Arc<Served>) {
        let served = Arc::new(Served::default());
        let counts = Arc::clone(&served);
        let mut server = HelperPipeServer::create().expect("pipe server");
        let pipe_name = server.pipe_name().to_string();
        let token = server.token().to_string();
        let own_pid = std::process::id();
        let (seen_tx, seen_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut client =
                HelperPipeClient::connect(&pipe_name, own_pid).expect("connect fake helper");
            client
                .handshake(&token, Duration::from_secs(5))
                .expect("handshake");
            while let Ok(request) = client.next_request() {
                let response = match &request {
                    crate::helper_ipc::HelperRequest::Ping { id } => {
                        counts.pings.fetch_add(1, Ordering::SeqCst);
                        crate::helper_ipc::HelperResponse::pong(*id)
                    }
                    crate::helper_ipc::HelperRequest::Snapshot { id } => {
                        counts.snapshots.fetch_add(1, Ordering::SeqCst);
                        crate::helper_ipc::HelperResponse::snapshot(*id, snapshot_fixture.clone())
                    }
                    crate::helper_ipc::HelperRequest::Invoke { id, action } => {
                        let _ = seen_tx.send((HelperCall::Invoke(*action), format!("{action:?}")));
                        match &invoke_result {
                            Ok(()) => crate::helper_ipc::HelperResponse::invoked(*id),
                            Err(error) => {
                                crate::helper_ipc::HelperResponse::error(*id, error.clone())
                            }
                        }
                    }
                    crate::helper_ipc::HelperRequest::Shutdown { id } => {
                        let _ =
                            client.respond(&crate::helper_ipc::HelperResponse::shutting_down(*id));
                        break;
                    }
                };
                if client.respond(&response).is_err() {
                    break;
                }
            }
        });
        server
            .accept(Duration::from_secs(5), None)
            .expect("accept fake helper");
        let mut inner = ui.inner.borrow_mut();
        inner.connected = Some(ConnectedHelper {
            server,
            helper_process: None,
            pid: 4242,
        });
        inner.status = HelperStatus::Connected { pid: 4242 };
        inner.last_answer = Instant::now();
        drop(inner);
        (seen_rx, served)
    }

    #[test]
    fn waiting_polls_the_local_signal_and_asks_the_helper_for_nothing() {
        let ui = HelperBackedSkydiveUi::new().expect("local reader");
        let (_seen, served) = connect_counting_helper(&ui, fixtures::listening(), Ok(()));

        // What a waiting app does once a second: the local signal only.
        let first = ui.light_signal().expect("the local reader has a signal");
        for _ in 0..50 {
            let signal = ui.light_signal().expect("the local reader has a signal");
            // Local facts of this machine, not the helper's fixture.
            assert_eq!(signal.process_present(), first.process_present());
        }
        assert_eq!(served.snapshots.load(Ordering::SeqCst), 0);
        assert_eq!(served.pings.load(Ordering::SeqCst), 0);
        assert_eq!(ui.helper_status(), HelperStatus::Connected { pid: 4242 });

        // Only an explicit read reaches the helper, once per read.
        assert_eq!(
            ui.snapshot().expect("helper snapshot"),
            fixtures::listening()
        );
        assert_eq!(served.snapshots.load(Ordering::SeqCst), 1);
        let _ = ui.light_signal();
        assert_eq!(served.snapshots.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_silent_link_is_pinged_and_a_dead_helper_is_noticed_without_a_ui_read() {
        let mut ui = HelperBackedSkydiveUi::new().expect("local reader");
        ui.with_ping_interval(Duration::ZERO);
        let (seen, served) = connect_counting_helper(&ui, fixtures::idle(), Ok(()));

        // The link has been silent for the (zero) interval: one ping per poll.
        let _ = ui.light_signal();
        let _ = ui.light_signal();
        assert_eq!(served.pings.load(Ordering::SeqCst), 2);
        assert_eq!(served.snapshots.load(Ordering::SeqCst), 0);
        assert!(ui.is_helper_connected());

        // The helper goes away: the next poll notices it and the backend
        // falls back to the local reader. No UI read was needed for that.
        ui.inner
            .borrow_mut()
            .connected
            .as_mut()
            .expect("connected")
            .server
            .disconnect();
        let signal = ui.light_signal();
        assert!(signal.is_some());
        assert!(!ui.is_helper_connected());
        assert!(matches!(ui.helper_status(), HelperStatus::Error(_)));
        assert_eq!(served.snapshots.load(Ordering::SeqCst), 0);
        drop(seen);
    }

    #[test]
    fn a_connected_helper_serves_snapshots_and_invokes() {
        let mut ui = HelperBackedSkydiveUi::new().expect("local reader");
        let seen = connect_fake_helper(&ui, fixtures::listening(), Ok(()));
        assert_eq!(ui.helper_status(), HelperStatus::Connected { pid: 4242 });
        assert!(ui.is_helper_connected());

        let snapshot = ui.snapshot().expect("helper snapshot");
        assert_eq!(snapshot, fixtures::listening());

        ui.start_listening().expect("helper invoke");
        let (call, _) = seen
            .recv_timeout(Duration::from_secs(5))
            .expect("invoke seen");
        assert_eq!(call, HelperCall::Invoke(InvokeAction::StartListening));

        ui.disable_helper();
        assert_eq!(ui.helper_status(), HelperStatus::Disconnected);
        assert!(!ui.is_helper_connected());
        // After disconnecting, the local read-only reader is used again.
        let local = ui.snapshot().expect("local snapshot");
        assert_ne!(local, fixtures::listening());
    }

    #[test]
    fn a_helper_error_is_returned_verbatim() {
        let ui = HelperBackedSkydiveUi::new().expect("local reader");
        let error = UiError::Blocked(SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA.to_string());
        let seen = connect_fake_helper(&ui, fixtures::idle(), Err(error.clone()));
        let result = ui.stop_listening();
        assert_eq!(result, Err(error));
        let (call, _) = seen
            .recv_timeout(Duration::from_secs(5))
            .expect("invoke seen");
        assert_eq!(call, HelperCall::Invoke(InvokeAction::StopListening));
        // A remote helper error is not a connection failure.
        assert_eq!(ui.helper_status(), HelperStatus::Connected { pid: 4242 });
        drop(seen);
    }
}
