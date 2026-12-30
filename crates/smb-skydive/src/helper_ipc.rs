//! Safe one-shot IPC between the medium-integrity app and the elevated helper.
//!
//! The medium app is the **pipe server**: it creates a single-instance named
//! pipe whose DACL grants only the current user SID, generates a one-use random
//! token, and launches `smb-skydive-helper.exe serve-pipe --pipe <name>
//! --parent-pid <pid> --token <hex>` with `ShellExecuteExW(runas)`.
//!
//! The elevated helper is the **pipe client**. It verifies that the pipe server
//! is its parent process and runs as the same user, proves the token in the
//! first line, watches the parent process handle, and then serves only four
//! verbs:
//!
//! * `ping` — liveness check,
//! * `snapshot` — the read-only [`UiSnapshot`] (already privacy-filtered: the
//!   task title text never enters a snapshot),
//! * `invoke(action)` — one of [`InvokeAction`]; the helper re-reads the live
//!   UI and applies [`crate::uia::plan_invoke`] itself before acting,
//! * `shutdown` — reply and exit.
//!
//! Window handles, screen coordinates and element names are never accepted, and
//! the task title text is never transmitted because it does not exist in the
//! snapshot model in the first place.

use std::ffi::c_void;
use std::fmt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL,
    PSID, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::Security::{
    GetLengthSid, GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetProcessId, OpenProcess,
    OpenProcessToken, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::uia::{InvokeAction, UiError, UiSnapshot};

/// Prefix shared by every helper pipe name.
pub const PIPE_PREFIX: &str = r"\\.\pipe\SkydiveDotMicBridge-skydive-helper-";

/// Upper bound for a single protocol line (protects against a broken peer).
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Buffer sizes for the pipe instance.
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;

/// Default timeout for a single request/response round trip.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Default timeout for the helper to connect and complete the handshake.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// `SDDL_REVISION_1` (security descriptor definition language version).
const SDDL_REVISION: u32 = 1;

/// Anything that can go wrong on the helper IPC link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperIpcError {
    /// A Win32 call failed.
    Io(String),
    /// The other side did not answer in time.
    Timeout,
    /// The pipe broke or the peer exited.
    Disconnected(String),
    /// The peer failed an identity or handshake check (wrong user, wrong
    /// parent, wrong token).
    Rejected(String),
    /// The parent process exited; the helper must stop immediately.
    ParentExited,
    /// The wire message could not be understood.
    Protocol(String),
    /// The helper answered a request with an error.
    Remote(UiError),
}

impl fmt::Display for HelperIpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "helper IPC I/O error: {message}"),
            Self::Timeout => write!(f, "helper IPC timed out"),
            Self::Disconnected(message) => write!(f, "helper IPC disconnected: {message}"),
            Self::Rejected(message) => write!(f, "helper IPC rejected: {message}"),
            Self::ParentExited => write!(f, "the parent process exited"),
            Self::Protocol(message) => write!(f, "helper IPC protocol error: {message}"),
            Self::Remote(error) => write!(f, "helper reported: {error}"),
        }
    }
}

impl std::error::Error for HelperIpcError {}

/// The verbs the helper is allowed to serve. Nothing else can be requested:
/// no window handles, no coordinates, no element names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperCall {
    /// Liveness check.
    Ping,
    /// Read-only UI and capture snapshot, evaluated on the elevated side.
    Snapshot,
    /// One invocation of `Skydive` UI; the helper re-reads the live UI first.
    Invoke(InvokeAction),
    /// Ask the helper to exit; the connection is closed afterwards.
    Shutdown,
}

/// What the helper answered for a [`HelperCall`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperReply {
    /// Answer to [`HelperCall::Ping`].
    Pong,
    /// Answer to [`HelperCall::Snapshot`].
    Snapshot(UiSnapshot),
    /// Answer to [`HelperCall::Invoke`].
    Invoked,
    /// Answer to [`HelperCall::Shutdown`].
    ShuttingDown,
}

/// One request line sent by the app (pipe server) to the helper (pipe client).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum HelperRequest {
    /// Liveness check.
    Ping {
        /// Request identifier echoed in the response.
        id: u64,
    },
    /// Read-only snapshot request.
    Snapshot {
        /// Request identifier echoed in the response.
        id: u64,
    },
    /// Invoke one action.
    Invoke {
        /// Request identifier echoed in the response.
        id: u64,
        /// The action the helper applies after re-reading the live UI.
        action: InvokeAction,
    },
    /// Ask the helper to exit.
    Shutdown {
        /// Request identifier echoed in the response.
        id: u64,
    },
}

/// One response line sent by the helper to the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperResponse {
    /// Request identifier this response belongs to.
    pub id: u64,
    /// True when the request succeeded.
    pub ok: bool,
    /// The snapshot, for a successful `snapshot` request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<UiSnapshot>,
    /// The error, for a failed request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<UiError>,
}

impl HelperResponse {
    /// Successful ping answer.
    pub fn pong(id: u64) -> Self {
        Self {
            id,
            ok: true,
            snapshot: None,
            error: None,
        }
    }

    /// Successful snapshot answer.
    pub fn snapshot(id: u64, snapshot: UiSnapshot) -> Self {
        Self {
            id,
            ok: true,
            snapshot: Some(snapshot),
            error: None,
        }
    }

    /// Successful invoke answer.
    pub fn invoked(id: u64) -> Self {
        Self {
            id,
            ok: true,
            snapshot: None,
            error: None,
        }
    }

    /// Successful shutdown answer.
    pub fn shutting_down(id: u64) -> Self {
        Self {
            id,
            ok: true,
            snapshot: None,
            error: None,
        }
    }

    /// Failed answer carrying a [`UiError`].
    pub fn error(id: u64, error: UiError) -> Self {
        Self {
            id,
            ok: false,
            snapshot: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Hello {
    token: String,
    pid: u32,
}

#[derive(Debug, Serialize, Deserialize)]
struct HelloAck {
    ok: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitTarget {
    /// Wait for I/O completion only.
    None,
    /// Wait for I/O completion or the helper process exiting (server side).
    Helper(HANDLE),
    /// Wait for I/O completion or the parent process exiting (helper side).
    Parent(HANDLE),
}

/// Generates a fresh random pipe name (`\\.\pipe\SkydiveDotMicBridge-skydive-helper-<32 hex>`).
pub fn new_pipe_name() -> Result<String, HelperIpcError> {
    Ok(format!("{PIPE_PREFIX}{}", hex(&random_bytes(16)?)))
}

/// Generates a fresh random one-use token (64 hex characters = 32 bytes).
pub fn new_token() -> Result<String, HelperIpcError> {
    Ok(hex(&random_bytes(32)?))
}

/// Constant-shape comparison of two handshake tokens.
fn tokens_match(expected: &str, got: &str) -> bool {
    let expected = expected.as_bytes();
    let got = got.as_bytes();
    if expected.len() != got.len() || expected.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in expected.iter().zip(got) {
        diff |= a ^ b;
    }
    diff == 0
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn random_bytes(count: usize) -> Result<Vec<u8>, HelperIpcError> {
    let mut buffer = vec![0u8; count];
    let status = unsafe { BCryptGenRandom(None, &mut buffer, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.0 != 0 {
        return Err(HelperIpcError::Io(format!(
            "BCryptGenRandom failed (status 0x{:08X})",
            status.0 as u32
        )));
    }
    Ok(buffer)
}

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn owned_from_handle(handle: HANDLE) -> OwnedHandle {
    // SAFETY: the handle was just returned by a Win32 call and is owned by us.
    unsafe { OwnedHandle::from_raw_handle(handle.0 as *mut c_void as RawHandle) }
}

fn raw_handle(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle() as isize)
}

fn map_win_error(err: &windows::core::Error) -> HelperIpcError {
    let code = err.code();
    for break_code in [ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_NO_DATA] {
        if code == break_code.to_hresult() {
            return HelperIpcError::Disconnected(err.message());
        }
    }
    HelperIpcError::Io(err.message())
}

/// Current user SID bytes (from the process token).
fn current_user_sid() -> Result<Vec<u8>, HelperIpcError> {
    // SAFETY: `GetCurrentProcess()` is a pseudo handle that must not be closed.
    unsafe { token_user_sid(GetCurrentProcess()) }
}

/// User SID bytes of another process.
fn process_user_sid(pid: u32) -> Result<Vec<u8>, HelperIpcError> {
    // SAFETY: the process handle is opened with query-only rights and closed
    // before returning.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .map_err(|err| HelperIpcError::Io(err.message()))?;
        let result = token_user_sid(process);
        let _ = CloseHandle(process);
        result
    }
}

/// Whether `pid` runs as the same user as this process.
fn is_same_user(pid: u32) -> Result<bool, HelperIpcError> {
    let own = current_user_sid()?;
    let other = process_user_sid(pid)?;
    Ok(own == other)
}

/// SAFETY: `process` must be a valid process handle with `TOKEN_QUERY` rights.
unsafe fn token_user_sid(process: HANDLE) -> Result<Vec<u8>, HelperIpcError> {
    let mut token = HANDLE::default();
    OpenProcessToken(process, TOKEN_QUERY, &mut token)
        .map_err(|err| HelperIpcError::Io(err.message()))?;
    let result = (|| {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            return Err(HelperIpcError::Io(
                "GetTokenInformation returned no size".to_string(),
            ));
        }
        let mut buffer = vec![0u8; needed as usize];
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        )
        .map_err(|err| HelperIpcError::Io(err.message()))?;
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let sid = user.User.Sid;
        let length = GetLengthSid(sid) as usize;
        if length == 0 {
            return Err(HelperIpcError::Io("token user has no SID".to_string()));
        }
        Ok(std::slice::from_raw_parts(sid.0 as *const u8, length).to_vec())
    })();
    let _ = CloseHandle(token);
    result
}

/// Formats the current user SID as an SDDL SID string (`S-1-5-21-...`).
fn current_user_sid_string() -> Result<String, HelperIpcError> {
    let sid_bytes = current_user_sid()?;
    // SAFETY: `sid_bytes` is a valid binary SID from the process token and
    // stays alive for the duration of the call; the returned string is freed.
    unsafe {
        let mut raw = PWSTR::null();
        ConvertSidToStringSidW(PSID(sid_bytes.as_ptr() as *mut c_void), &mut raw)
            .map_err(|err| HelperIpcError::Io(err.message()))?;
        let text = raw
            .to_string()
            .map_err(|err| HelperIpcError::Io(err.to_string()));
        let _ = LocalFree(HLOCAL(raw.0 as *mut c_void));
        text
    }
}

/// Resets `event` and prepares a fresh `OVERLAPPED` bound to it.
fn fresh_overlapped(event: HANDLE) -> OVERLAPPED {
    // SAFETY: `ResetEvent` on our own manual-reset event.
    unsafe {
        let _ = windows::Win32::System::Threading::ResetEvent(event);
    }
    OVERLAPPED {
        hEvent: event,
        ..Default::default()
    }
}

/// Waits for the overlapped operation started by the caller: `res` is the
/// result of the initiating Win32 call (`ReadFile`, `WriteFile`,
/// `ConnectNamedPipe`). Returns the number of transferred bytes.
///
/// `deadline` of `None` waits without a timeout. `target` lets the wait end
/// early when the watched process exits.
fn wait_and_finish(
    pipe: HANDLE,
    event: HANDLE,
    overlapped: &OVERLAPPED,
    res: windows::core::Result<()>,
    deadline: Option<Instant>,
    target: WaitTarget,
) -> Result<u32, HelperIpcError> {
    // SAFETY: all handles are owned by the caller; `overlapped` outlives the
    // operation and is cancelled (and drained) before returning on timeout or
    // on a watched-process exit.
    unsafe {
        if let Err(err) = res {
            if err.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(map_win_error(&err));
            }
            let wait_ms = match deadline {
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        let _ = CancelIoEx(pipe, Some(overlapped as *const _));
                        let _ = WaitForSingleObject(event, 2000);
                        let _ = windows::Win32::System::Threading::ResetEvent(event);
                        return Err(HelperIpcError::Timeout);
                    }
                    remaining.as_millis().min(INFINITE as u128) as u32
                }
                None => INFINITE,
            };
            let wait = match target {
                WaitTarget::None => WaitForSingleObject(event, wait_ms),
                WaitTarget::Helper(helper) | WaitTarget::Parent(helper) => {
                    WaitForMultipleObjects(&[event, helper], false, wait_ms)
                }
            };
            if wait != WAIT_OBJECT_0 {
                let _ = CancelIoEx(pipe, Some(overlapped as *const _));
                let _ = WaitForSingleObject(event, 2000);
                let _ = windows::Win32::System::Threading::ResetEvent(event);
                if wait == WAIT_TIMEOUT {
                    return Err(HelperIpcError::Timeout);
                }
                if wait.0 == WAIT_OBJECT_0.0 + 1 {
                    return match target {
                        WaitTarget::Parent(_) => Err(HelperIpcError::ParentExited),
                        _ => Err(HelperIpcError::Disconnected(
                            "the helper process exited".to_string(),
                        )),
                    };
                }
                return Err(HelperIpcError::Io(format!("wait failed: {}", wait.0)));
            }
        }
        let mut transferred = 0u32;
        GetOverlappedResult(pipe, overlapped, &mut transferred, true)
            .map_err(|err| map_win_error(&err))?;
        Ok(transferred)
    }
}

/// Writes all of `data` to the pipe (overlapped, bounded by `deadline`).
fn write_all(
    pipe: HANDLE,
    event: HANDLE,
    data: &[u8],
    deadline: Option<Instant>,
    target: WaitTarget,
) -> Result<(), HelperIpcError> {
    let mut written = 0usize;
    while written < data.len() {
        let mut overlapped = fresh_overlapped(event);
        // SAFETY: the pipe handle is open and owned by the caller.
        let res = unsafe { WriteFile(pipe, Some(&data[written..]), None, Some(&mut overlapped)) };
        let count = wait_and_finish(pipe, event, &overlapped, res, deadline, target)?;
        if count == 0 {
            return Err(HelperIpcError::Disconnected(
                "write transferred zero bytes".to_string(),
            ));
        }
        written += count as usize;
    }
    Ok(())
}

/// Reads once from the pipe (overlapped, bounded by `deadline`).
fn read_once(
    pipe: HANDLE,
    event: HANDLE,
    buffer: &mut [u8],
    deadline: Option<Instant>,
    target: WaitTarget,
) -> Result<usize, HelperIpcError> {
    let mut overlapped = fresh_overlapped(event);
    // SAFETY: `buffer` outlives the operation: we wait for completion (or
    // cancel and drain it) before returning.
    let res = unsafe { ReadFile(pipe, Some(buffer), None, Some(&mut overlapped)) };
    let count = wait_and_finish(pipe, event, &overlapped, res, deadline, target)?;
    Ok(count as usize)
}

/// Takes the first `\n`-terminated line out of `pending`, if it holds one.
///
/// `searched` is how many leading bytes of `pending` are already known to
/// hold no line end. Only the bytes after it are looked at, and it is moved
/// to the end of `pending` when no line end is found, so a line that arrives
/// in many pieces is searched once in total, not once per piece.
fn take_line(pending: &mut Vec<u8>, searched: &mut usize) -> Option<String> {
    let from = (*searched).min(pending.len());
    match pending[from..].iter().position(|&byte| byte == b'\n') {
        Some(offset) => {
            let position = from + offset;
            let line: Vec<u8> = pending.drain(..=position).collect();
            *searched = 0;
            Some(
                String::from_utf8_lossy(&line[..line.len() - 1])
                    .trim_end_matches('\r')
                    .to_string(),
            )
        }
        None => {
            *searched = pending.len();
            None
        }
    }
}

/// Reads one `\n`-terminated line using `pending` as the carry-over buffer.
fn read_line(
    pipe: HANDLE,
    event: HANDLE,
    pending: &mut Vec<u8>,
    deadline: Option<Instant>,
    target: WaitTarget,
) -> Result<String, HelperIpcError> {
    // Bytes carried over from the previous call have not been searched yet.
    let mut searched = 0usize;
    let mut chunk = vec![0u8; PIPE_BUFFER_BYTES as usize];
    loop {
        if let Some(line) = take_line(pending, &mut searched) {
            return Ok(line);
        }
        if pending.len() > MAX_LINE_BYTES {
            return Err(HelperIpcError::Protocol(format!(
                "message exceeds {MAX_LINE_BYTES} bytes"
            )));
        }
        let count = read_once(pipe, event, &mut chunk, deadline, target)?;
        if count == 0 {
            return Err(HelperIpcError::Disconnected("pipe closed".to_string()));
        }
        pending.extend_from_slice(&chunk[..count]);
    }
}

/// The app side of the link: a single-use named pipe server.
pub struct HelperPipeServer {
    pipe: OwnedHandle,
    event: OwnedHandle,
    pipe_name: String,
    token: String,
    connected: bool,
    next_id: u64,
    pending: Vec<u8>,
}

impl HelperPipeServer {
    /// Creates a single-instance named pipe restricted to the current user SID
    /// (`FILE_FLAG_FIRST_PIPE_INSTANCE`, remote clients rejected) and generates
    /// the one-use handshake token.
    pub fn create() -> Result<Self, HelperIpcError> {
        let pipe_name = new_pipe_name()?;
        let token = new_token()?;
        let sid = current_user_sid_string()?;
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})\0").encode_utf16().collect();

        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated and valid for the duration of the
        // call; the descriptor is freed with `LocalFree` after the pipe
        // instance has copied it.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION,
                &mut descriptor,
                None,
            )
            .map_err(|err| HelperIpcError::Io(err.message()))?;
        }
        let security = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let name_wide = wide_null(&pipe_name);
        // SAFETY: `name_wide` and `security` outlive the call.
        let raw = unsafe {
            CreateNamedPipeW(
                PCWSTR(name_wide.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER_BYTES,
                PIPE_BUFFER_BYTES,
                0,
                Some(&security),
            )
        };
        // SAFETY: frees the converted security descriptor.
        unsafe {
            let _ = LocalFree(HLOCAL(descriptor.0));
        }
        if raw == windows::Win32::Foundation::INVALID_HANDLE_VALUE {
            let code = unsafe { windows::Win32::Foundation::GetLastError() };
            return Err(HelperIpcError::Io(format!(
                "CreateNamedPipeW failed (error {})",
                code.0
            )));
        }
        // SAFETY: `raw` is a fresh valid handle owned by us.
        let event = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|err| HelperIpcError::Io(err.message()))?;
        Ok(Self {
            pipe: owned_from_handle(raw),
            event: owned_from_handle(event),
            pipe_name,
            token,
            connected: false,
            next_id: 0,
            pending: Vec::new(),
        })
    }

    /// The pipe name to pass to `serve-pipe --pipe`.
    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    /// The one-use token to pass to `serve-pipe --token`.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Whether a helper is currently connected and authenticated.
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// Waits up to `timeout` for the helper to connect, checks that the client
    /// runs as the current user, and completes the token handshake.
    ///
    /// `watch` is the helper process handle: if it exits before connecting the
    /// wait ends immediately.
    pub fn accept(
        &mut self,
        timeout: Duration,
        watch: Option<&OwnedHandle>,
    ) -> Result<(), HelperIpcError> {
        if self.connected {
            return Err(HelperIpcError::Io(
                "a helper is already connected".to_string(),
            ));
        }
        let deadline = Instant::now() + timeout;
        let pipe = raw_handle(&self.pipe);
        let event = raw_handle(&self.event);
        let target = match watch {
            Some(handle) => WaitTarget::Helper(raw_handle(handle)),
            None => WaitTarget::None,
        };

        let mut overlapped = fresh_overlapped(event);
        // SAFETY: the pipe handle is a listening overlapped pipe instance.
        let res = unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) };
        match res {
            // ERROR_PIPE_CONNECTED: a client connected before ConnectNamedPipe.
            Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            other => {
                wait_and_finish(pipe, event, &overlapped, other, Some(deadline), target)?;
            }
        }

        let mut client_pid = 0u32;
        // SAFETY: the pipe is connected; the out-pointer is valid.
        unsafe { GetNamedPipeClientProcessId(pipe, &mut client_pid) }.map_err(|err| {
            self.disconnect();
            HelperIpcError::Io(err.message())
        })?;
        // When the app launched the helper itself, only that process may
        // connect: any other same-user process racing for the pipe is refused.
        if let Some(handle) = watch {
            // SAFETY: `handle` is a valid process handle owned by the caller.
            let expected_pid = unsafe { GetProcessId(raw_handle(handle)) };
            if expected_pid != 0 && client_pid != expected_pid {
                self.disconnect();
                return Err(HelperIpcError::Rejected(format!(
                    "the connecting process ({client_pid}) is not the helper launched by the app ({expected_pid})"
                )));
            }
        }
        let same_user = match is_same_user(client_pid) {
            Ok(same) => same,
            Err(err) => {
                self.disconnect();
                return Err(err);
            }
        };
        if !same_user {
            self.disconnect();
            return Err(HelperIpcError::Rejected(
                "the connecting process runs as a different user".to_string(),
            ));
        }

        let line = match read_line(pipe, event, &mut self.pending, Some(deadline), target) {
            Ok(line) => line,
            Err(err) => {
                self.disconnect();
                return Err(err);
            }
        };
        let hello: Hello = match serde_json::from_str(&line) {
            Ok(hello) => hello,
            Err(_) => {
                self.disconnect();
                return Err(HelperIpcError::Rejected(
                    "malformed handshake message".to_string(),
                ));
            }
        };
        let accepted = tokens_match(&self.token, &hello.token) && hello.pid == client_pid;
        let ack = HelloAck { ok: accepted };
        let ack_line =
            serde_json::to_string(&ack).map_err(|err| HelperIpcError::Io(err.to_string()))?;
        let write_result = write_all(
            pipe,
            event,
            format!("{ack_line}\n").as_bytes(),
            Some(deadline),
            target,
        );
        if let Err(err) = write_result {
            self.disconnect();
            return Err(err);
        }
        if !accepted {
            self.disconnect();
            return Err(HelperIpcError::Rejected(
                "handshake token or process id did not match".to_string(),
            ));
        }
        self.connected = true;
        Ok(())
    }

    /// Sends one request and waits for its answer.
    pub fn call(
        &mut self,
        call: HelperCall,
        timeout: Duration,
        watch: Option<&OwnedHandle>,
    ) -> Result<HelperReply, HelperIpcError> {
        if !self.connected {
            return Err(HelperIpcError::Io("no helper is connected".to_string()));
        }
        self.next_id += 1;
        let id = self.next_id;
        let request = match call {
            HelperCall::Ping => HelperRequest::Ping { id },
            HelperCall::Snapshot => HelperRequest::Snapshot { id },
            HelperCall::Invoke(action) => HelperRequest::Invoke { id, action },
            HelperCall::Shutdown => HelperRequest::Shutdown { id },
        };
        let line = serde_json::to_string(&request)
            .map_err(|err| HelperIpcError::Protocol(err.to_string()))?;
        let pipe = raw_handle(&self.pipe);
        let event = raw_handle(&self.event);
        let target = match watch {
            Some(handle) => WaitTarget::Helper(raw_handle(handle)),
            None => WaitTarget::None,
        };
        let deadline = Instant::now() + timeout;
        write_all(
            pipe,
            event,
            format!("{line}\n").as_bytes(),
            Some(deadline),
            target,
        )?;
        let reply_line = read_line(pipe, event, &mut self.pending, Some(deadline), target)?;
        let response: HelperResponse = serde_json::from_str(&reply_line)
            .map_err(|err| HelperIpcError::Protocol(err.to_string()))?;
        if response.id != id {
            return Err(HelperIpcError::Protocol(format!(
                "response id {} does not match request id {id}",
                response.id
            )));
        }
        if !response.ok {
            return Err(HelperIpcError::Remote(response.error.unwrap_or_else(
                || UiError::Automation("the helper reported an error without details".to_string()),
            )));
        }
        match call {
            HelperCall::Ping => Ok(HelperReply::Pong),
            HelperCall::Snapshot => response.snapshot.map(HelperReply::Snapshot).ok_or_else(|| {
                HelperIpcError::Protocol("snapshot response carried no snapshot".to_string())
            }),
            HelperCall::Invoke(_) => Ok(HelperReply::Invoked),
            HelperCall::Shutdown => {
                self.connected = false;
                Ok(HelperReply::ShuttingDown)
            }
        }
    }

    /// Disconnects the current client (the pipe instance stays reusable only
    /// for closing; a new connection needs a new server).
    pub fn disconnect(&mut self) {
        if self.connected {
            // SAFETY: disconnecting our own connected pipe instance.
            unsafe {
                let _ = DisconnectNamedPipe(raw_handle(&self.pipe));
            }
        }
        self.connected = false;
    }
}

impl Drop for HelperPipeServer {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// The helper side of the link: a pipe client that already verified the server.
pub struct HelperPipeClient {
    pipe: OwnedHandle,
    event: OwnedHandle,
    parent: OwnedHandle,
    pending: Vec<u8>,
}

impl HelperPipeClient {
    /// Opens the pipe created by the parent, verifies that the pipe server is
    /// `expected_parent_pid` and runs as the current user, and takes a handle
    /// on the parent process to watch for its exit.
    pub fn connect(pipe_name: &str, expected_parent_pid: u32) -> Result<Self, HelperIpcError> {
        Self::connect_with_parent_watch(pipe_name, expected_parent_pid, None)
    }

    /// Same as [`Self::connect`], but `parent_watch` overrides the handle used
    /// to watch for the parent's exit (test seam; `None` watches
    /// `expected_parent_pid` itself).
    #[doc(hidden)]
    pub fn connect_with_parent_watch(
        pipe_name: &str,
        expected_parent_pid: u32,
        parent_watch: Option<OwnedHandle>,
    ) -> Result<Self, HelperIpcError> {
        if !pipe_name.starts_with(PIPE_PREFIX) {
            return Err(HelperIpcError::Rejected(format!(
                "unexpected pipe name (must start with {PIPE_PREFIX})"
            )));
        }
        if expected_parent_pid == 0 {
            return Err(HelperIpcError::Rejected(
                "invalid parent process id".to_string(),
            ));
        }
        let wide = wide_null(pipe_name);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let raw = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                HANDLE::default(),
            )
        }
        .map_err(|err| HelperIpcError::Io(err.message()))?;
        let pipe = owned_from_handle(raw);

        let mut server_pid = 0u32;
        // SAFETY: `pipe` is a connected pipe handle; the out-pointer is valid.
        unsafe { GetNamedPipeServerProcessId(raw_handle(&pipe), &mut server_pid) }
            .map_err(|err| HelperIpcError::Io(err.message()))?;
        if server_pid != expected_parent_pid {
            return Err(HelperIpcError::Rejected(format!(
                "pipe server pid {server_pid} does not match parent pid {expected_parent_pid}"
            )));
        }
        if !is_same_user(server_pid)? {
            return Err(HelperIpcError::Rejected(
                "pipe server runs as a different user".to_string(),
            ));
        }
        let parent = match parent_watch {
            Some(handle) => handle,
            None => {
                // SAFETY: we only synchronise on and query the parent.
                let handle = unsafe {
                    OpenProcess(
                        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                        false,
                        expected_parent_pid,
                    )
                }
                .map_err(|err| HelperIpcError::Io(err.message()))?;
                owned_from_handle(handle)
            }
        };
        // SAFETY: a fresh manual-reset event owned by us.
        let event = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|err| HelperIpcError::Io(err.message()))?;
        Ok(Self {
            pipe,
            event: owned_from_handle(event),
            parent,
            pending: Vec::new(),
        })
    }

    /// Sends the first line (own pid + token) and verifies the server accepted.
    pub fn handshake(&mut self, token: &str, timeout: Duration) -> Result<(), HelperIpcError> {
        let hello = Hello {
            token: token.to_string(),
            // SAFETY: no arguments, cannot fail.
            pid: unsafe { GetCurrentProcessId() },
        };
        let line = serde_json::to_string(&hello)
            .map_err(|err| HelperIpcError::Protocol(err.to_string()))?;
        let deadline = Some(Instant::now() + timeout);
        let pipe = raw_handle(&self.pipe);
        let event = raw_handle(&self.event);
        let target = WaitTarget::Parent(raw_handle(&self.parent));
        write_all(
            pipe,
            event,
            format!("{line}\n").as_bytes(),
            deadline,
            target,
        )?;
        let reply = read_line(pipe, event, &mut self.pending, deadline, target)?;
        let ack: HelloAck = serde_json::from_str(&reply)
            .map_err(|err| HelperIpcError::Protocol(err.to_string()))?;
        if !ack.ok {
            return Err(HelperIpcError::Rejected(
                "the app rejected the handshake".to_string(),
            ));
        }
        Ok(())
    }

    /// Blocks until the app sends the next request, or the parent exits.
    ///
    /// The parent process handle is watched while waiting, so the helper
    /// stops promptly when the app dies or disconnects (no orphans).
    pub fn next_request(&mut self) -> Result<HelperRequest, HelperIpcError> {
        let pipe = raw_handle(&self.pipe);
        let event = raw_handle(&self.event);
        let target = WaitTarget::Parent(raw_handle(&self.parent));
        let line = read_line(pipe, event, &mut self.pending, None, target)?;
        serde_json::from_str(&line).map_err(|err| HelperIpcError::Protocol(err.to_string()))
    }

    /// Sends one response line to the app.
    pub fn respond(&mut self, response: &HelperResponse) -> Result<(), HelperIpcError> {
        let line = serde_json::to_string(response)
            .map_err(|err| HelperIpcError::Protocol(err.to_string()))?;
        let pipe = raw_handle(&self.pipe);
        let event = raw_handle(&self.event);
        let target = WaitTarget::Parent(raw_handle(&self.parent));
        write_all(
            pipe,
            event,
            format!("{line}\n").as_bytes(),
            Some(Instant::now() + DEFAULT_REQUEST_TIMEOUT),
            target,
        )
    }
}

/// The verbs the helper answers while serving.
pub fn execute_request(
    request: &HelperRequest,
    snapshot: &mut dyn FnMut() -> Result<UiSnapshot, UiError>,
    invoke: &mut dyn FnMut(InvokeAction) -> Result<(), UiError>,
) -> (HelperResponse, bool) {
    match request {
        HelperRequest::Ping { id } => (HelperResponse::pong(*id), false),
        HelperRequest::Snapshot { id } => match snapshot() {
            Ok(snapshot) => (HelperResponse::snapshot(*id, snapshot), false),
            Err(error) => (HelperResponse::error(*id, error), false),
        },
        HelperRequest::Invoke { id, action } => match invoke(*action) {
            Ok(()) => (HelperResponse::invoked(*id), false),
            Err(error) => (HelperResponse::error(*id, error), false),
        },
        HelperRequest::Shutdown { id } => (HelperResponse::shutting_down(*id), true),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;
    use crate::uia::fixtures;

    #[test]
    fn a_line_arriving_in_pieces_is_searched_once_not_once_per_piece() {
        let mut pending = Vec::new();
        let mut searched = 0usize;
        let mut looked_at = 0usize;
        // 200 pieces of 4 KiB without a line end, then the end of the line.
        for piece in 0..200usize {
            pending.extend_from_slice(&[b'a'; 4096]);
            looked_at += pending.len() - searched;
            assert_eq!(take_line(&mut pending, &mut searched), None);
            assert_eq!(searched, (piece + 1) * 4096);
        }
        pending.extend_from_slice(b"tail\r\nnext");
        looked_at += pending.len() - searched;
        let line = take_line(&mut pending, &mut searched).expect("complete line");
        assert_eq!(line.len(), 200 * 4096 + 4);
        assert!(line.ends_with("aatail"));
        // Every byte was looked at exactly once (searching from the start on
        // every piece would have looked at about 100 times as many).
        assert_eq!(looked_at, 200 * 4096 + "tail\r\nnext".len());
        // What follows the line stays for the next call, unsearched.
        assert_eq!(pending, b"next");
        assert_eq!(searched, 0);
    }

    #[test]
    fn lines_already_in_the_buffer_are_taken_one_at_a_time() {
        let mut pending = b"{\"a\":1}\n{\"b\":2}\r\n\npartial".to_vec();
        let mut searched = 0usize;
        assert_eq!(
            take_line(&mut pending, &mut searched).as_deref(),
            Some("{\"a\":1}")
        );
        assert_eq!(
            take_line(&mut pending, &mut searched).as_deref(),
            Some("{\"b\":2}")
        );
        assert_eq!(take_line(&mut pending, &mut searched).as_deref(), Some(""));
        assert_eq!(take_line(&mut pending, &mut searched), None);
        assert_eq!(pending, b"partial");
        // A stale offset beyond the buffer is harmless.
        let mut searched = 1_000usize;
        let mut pending = b"x\n".to_vec();
        assert_eq!(take_line(&mut pending, &mut searched), None);
        assert_eq!(searched, 2);
    }

    fn spawn_helper_script(
        pipe_name: String,
        token: String,
        parent_pid: u32,
    ) -> (
        thread::JoinHandle<Vec<HelperRequest>>,
        mpsc::Receiver<Result<(), HelperIpcError>>,
    ) {
        let (ready_tx, ready_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut client = match HelperPipeClient::connect(&pipe_name, parent_pid) {
                Ok(client) => client,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return Vec::new();
                }
            };
            if let Err(err) = client.handshake(&token, Duration::from_secs(5)) {
                let _ = ready_tx.send(Err(err));
                return Vec::new();
            }
            let _ = ready_tx.send(Ok(()));
            let mut seen = Vec::new();
            while let Ok(request) = client.next_request() {
                seen.push(request.clone());
                let (response, stop) =
                    execute_request(&request, &mut || Ok(fixtures::listening()), &mut |_| Ok(()));
                if client.respond(&response).is_err() {
                    break;
                }
                if stop {
                    break;
                }
            }
            seen
        });
        (handle, ready_rx)
    }

    #[test]
    fn pipe_round_trip_ping_snapshot_invoke_shutdown() {
        let mut server = HelperPipeServer::create().expect("pipe server");
        assert!(server.pipe_name().starts_with(PIPE_PREFIX));
        assert_eq!(server.token().len(), 64);
        let (handle, ready) = spawn_helper_script(
            server.pipe_name().to_string(),
            server.token().to_string(),
            std::process::id(),
        );
        server
            .accept(Duration::from_secs(5), None)
            .expect("accept + handshake");
        assert!(server.is_connected());
        ready
            .recv()
            .expect("helper ready")
            .expect("helper handshake");

        assert_eq!(
            server
                .call(HelperCall::Ping, Duration::from_secs(5), None)
                .expect("ping"),
            HelperReply::Pong
        );
        assert_eq!(
            server
                .call(HelperCall::Snapshot, Duration::from_secs(5), None)
                .expect("snapshot"),
            HelperReply::Snapshot(fixtures::listening())
        );
        assert_eq!(
            server
                .call(
                    HelperCall::Invoke(InvokeAction::StopListening),
                    Duration::from_secs(5),
                    None,
                )
                .expect("invoke"),
            HelperReply::Invoked
        );
        assert_eq!(
            server
                .call(HelperCall::Shutdown, Duration::from_secs(5), None)
                .expect("shutdown"),
            HelperReply::ShuttingDown
        );
        assert!(!server.is_connected());

        let seen = handle.join().expect("helper thread");
        assert_eq!(
            seen,
            vec![
                HelperRequest::Ping { id: 1 },
                HelperRequest::Snapshot { id: 2 },
                HelperRequest::Invoke {
                    id: 3,
                    action: InvokeAction::StopListening,
                },
                HelperRequest::Shutdown { id: 4 },
            ]
        );
    }

    #[test]
    fn wrong_token_is_rejected_by_the_server() {
        let mut server = HelperPipeServer::create().expect("pipe server");
        let (handle, ready) = spawn_helper_script(
            server.pipe_name().to_string(),
            "0".repeat(64),
            std::process::id(),
        );
        let outcome = server.accept(Duration::from_secs(5), None);
        assert!(
            matches!(outcome, Err(HelperIpcError::Rejected(_))),
            "{outcome:?}"
        );
        assert!(!server.is_connected());
        let helper_result = ready.recv().expect("helper result");
        assert!(
            matches!(helper_result, Err(HelperIpcError::Rejected(_))),
            "{helper_result:?}"
        );
        let _ = handle.join();
    }

    #[test]
    fn accept_with_watch_refuses_a_client_that_is_not_the_launched_helper() {
        // A dummy process stands in for the helper the app claims it launched.
        let mut dummy = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn dummy helper");
        // SAFETY: open the dummy process with query/synchronise rights.
        let dummy_raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                dummy.id(),
            )
            .expect("open dummy helper")
        };
        let dummy_handle = owned_from_handle(dummy_raw);

        let mut server = HelperPipeServer::create().expect("pipe server");
        let (handle, ready) = spawn_helper_script(
            server.pipe_name().to_string(),
            server.token().to_string(),
            std::process::id(),
        );
        let outcome = server.accept(Duration::from_secs(5), Some(&dummy_handle));
        assert!(
            matches!(outcome, Err(HelperIpcError::Rejected(_))),
            "{outcome:?}"
        );
        assert!(!server.is_connected());
        let helper_result = ready.recv().expect("helper result");
        assert!(helper_result.is_err(), "{helper_result:?}");
        let _ = handle.join();
        let _ = dummy.kill();
        let _ = dummy.wait();
    }

    #[test]
    fn helper_refuses_a_foreign_parent_pid() {
        let server = HelperPipeServer::create().expect("pipe server");
        let other_pid = std::process::id().wrapping_add(12345);
        let outcome = HelperPipeClient::connect(server.pipe_name(), other_pid);
        assert!(
            matches!(outcome, Err(HelperIpcError::Rejected(_))),
            "unexpected: {:?}",
            outcome.err()
        );
    }

    #[test]
    fn helper_rejects_malformed_pipe_names() {
        let outcome = HelperPipeClient::connect(r"\\.\pipe\something-else", std::process::id());
        assert!(matches!(outcome, Err(HelperIpcError::Rejected(_))));
    }

    #[test]
    fn parent_exit_ends_the_helper_wait() {
        // A dummy process stands in for the parent and is killed mid-wait.
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn dummy parent");
        // SAFETY: open the child's handle as a waitable object we own.
        let parent_handle = unsafe {
            OpenProcess(PROCESS_SYNCHRONIZE, false, child.id()).expect("open dummy parent")
        };
        let parent_watch = owned_from_handle(parent_handle);

        let mut server = HelperPipeServer::create().expect("pipe server");
        let pipe_name = server.pipe_name().to_string();
        let token = server.token().to_string();
        let own_pid = std::process::id();
        let (ready_tx, ready_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut client = match HelperPipeClient::connect_with_parent_watch(
                &pipe_name,
                own_pid,
                Some(parent_watch),
            ) {
                Ok(client) => client,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return Err(HelperIpcError::Io("connect failed".to_string()));
                }
            };
            client
                .handshake(&token, Duration::from_secs(5))
                .expect("handshake");
            let _ = ready_tx.send(Ok(()));
            client.next_request()
        });
        server.accept(Duration::from_secs(5), None).expect("accept");
        ready_rx.recv().expect("ready").expect("client connected");
        let _ = child.kill();
        let _ = child.wait();
        let outcome = handle.join().expect("client thread");
        assert_eq!(outcome, Err(HelperIpcError::ParentExited));
    }

    #[test]
    fn protocol_lines_round_trip_through_serde() {
        let requests = [
            HelperRequest::Ping { id: 7 },
            HelperRequest::Snapshot { id: 8 },
            HelperRequest::Invoke {
                id: 9,
                action: InvokeAction::StartListening,
            },
            HelperRequest::Shutdown { id: 10 },
        ];
        for request in requests {
            let line = serde_json::to_string(&request).expect("serialize request");
            assert!(!line.contains('\n'));
            let back: HelperRequest = serde_json::from_str(&line).expect("parse request");
            assert_eq!(back, request);
        }
        let response = HelperResponse::snapshot(3, fixtures::idle());
        let line = serde_json::to_string(&response).expect("serialize response");
        assert!(!line.contains('\n'));
        let back: HelperResponse = serde_json::from_str(&line).expect("parse response");
        assert_eq!(back, response);

        let failure = HelperResponse::error(
            5,
            UiError::Blocked("Skydive UI is out of reach".to_string()),
        );
        let line = serde_json::to_string(&failure).expect("serialize failure");
        let back: HelperResponse = serde_json::from_str(&line).expect("parse failure");
        assert_eq!(back, failure);

        let pong = serde_json::to_string(&HelperResponse::pong(1)).expect("serialize pong");
        assert_eq!(pong, r#"{"id":1,"ok":true}"#);
    }
}
