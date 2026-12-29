//! Integration tests: the real `smb-skydive-helper.exe` binary in `serve-pipe`
//! mode against the named-pipe server of `smb-skydive`, non-elevated.
//!
//! Only the link itself is exercised: `ping`, the identity checks, the token
//! handshake and orphan-free exit. No `invoke` is ever sent to the real helper
//! (it would really press Skydive), and no snapshot of the live Skydive window
//! is requested.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use smb_skydive::helper_ipc::{HelperCall, HelperIpcError, HelperPipeServer, HelperReply};

const HELPER_EXE: &str = env!("CARGO_BIN_EXE_smb-skydive-helper");

fn spawn_helper(pipe: &str, parent_pid: u32, token: &str) -> Child {
    Command::new(HELPER_EXE)
        .args([
            "serve-pipe",
            "--pipe",
            pipe,
            "--parent-pid",
            &parent_pid.to_string(),
            "--token",
            token,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn smb-skydive-helper serve-pipe")
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => return Some(status),
            None => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn child_helper_pings_and_exits_when_the_app_closes_the_pipe() {
    let mut server = HelperPipeServer::create().expect("pipe server");
    let token = server.token().to_string();
    let mut child = spawn_helper(server.pipe_name(), std::process::id(), &token);

    server
        .accept(Duration::from_secs(15), None)
        .expect("helper connects and authenticates");
    assert!(server.is_connected());
    assert_eq!(
        server
            .call(HelperCall::Ping, Duration::from_secs(10), None)
            .expect("ping"),
        HelperReply::Pong
    );

    // Close the pipe without a shutdown: the helper must notice and exit.
    drop(server);
    match wait_for_exit(&mut child, Duration::from_secs(10)) {
        Some(status) => assert!(status.success(), "helper exited with {status}"),
        None => {
            kill_and_reap(&mut child);
            panic!("helper child did not exit after the pipe was closed (orphan risk)");
        }
    }
}

#[test]
fn child_helper_exits_when_the_token_is_wrong() {
    let mut server = HelperPipeServer::create().expect("pipe server");
    // The helper is handed a different token than the server expects.
    let wrong_token = "0".repeat(64);
    let mut child = spawn_helper(server.pipe_name(), std::process::id(), &wrong_token);

    let outcome = server.accept(Duration::from_secs(15), None);
    assert!(
        matches!(outcome, Err(HelperIpcError::Rejected(_))),
        "server accepted a wrong token: {outcome:?}"
    );
    assert!(!server.is_connected());

    match wait_for_exit(&mut child, Duration::from_secs(10)) {
        Some(status) => assert_eq!(
            status.code(),
            Some(4),
            "rejected helper should exit with the permission-blocked code"
        ),
        None => {
            kill_and_reap(&mut child);
            panic!("helper child did not exit after the handshake was rejected");
        }
    }
}

#[test]
fn child_helper_refuses_a_parent_pid_that_does_not_own_the_pipe() {
    let server = HelperPipeServer::create().expect("pipe server");
    let other_pid = std::process::id().wrapping_add(4242);
    let token = server.token().to_string();
    let mut child = spawn_helper(server.pipe_name(), other_pid, &token);

    match wait_for_exit(&mut child, Duration::from_secs(10)) {
        Some(status) => assert_eq!(
            status.code(),
            Some(4),
            "helper with a foreign parent pid should exit with the rejected code"
        ),
        None => {
            kill_and_reap(&mut child);
            panic!("helper child did not exit after the parent pid check failed");
        }
    }
    assert!(!server.is_connected());
}
