//! Integration tests for the embedded helper mode of the real `skydive-dot-mic-bridge.exe`
//! binary: `skydive-dot-mic-bridge.exe --skydive-helper --pipe <name> --parent-pid <pid> --token <token>`.
//!
//! Only the link itself is exercised, non-elevated and with no GUI: `ping`,
//! the token handshake, `shutdown` and orphan-free exit, plus the argument
//! validation. No `invoke` is ever sent (it would really press Skydive) and no
//! snapshot of the live Skydive window is requested.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use smb_skydive::helper_backend::SELF_HELPER_FLAG;
use smb_skydive::helper_ipc::{HelperCall, HelperIpcError, HelperPipeServer, HelperReply};

const APP_EXE: &str = env!("CARGO_BIN_EXE_skydive-dot-mic-bridge");

fn spawn_embedded_helper(pipe: &str, parent_pid: u32, token: &str) -> Child {
    Command::new(APP_EXE)
        .args([
            SELF_HELPER_FLAG,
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
        .expect("spawn smb-app --skydive-helper")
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
fn embedded_helper_completes_the_handshake_pings_and_exits_zero_after_shutdown() {
    let mut server = HelperPipeServer::create().expect("pipe server");
    let token = server.token().to_string();
    let mut child = spawn_embedded_helper(server.pipe_name(), std::process::id(), &token);

    server
        .accept(Duration::from_secs(20), None)
        .expect("embedded helper connects and authenticates");
    assert!(server.is_connected());
    assert_eq!(
        server
            .call(HelperCall::Ping, Duration::from_secs(10), None)
            .expect("ping"),
        HelperReply::Pong
    );
    assert_eq!(
        server
            .call(HelperCall::Shutdown, Duration::from_secs(10), None)
            .expect("shutdown"),
        HelperReply::ShuttingDown
    );
    drop(server);

    match wait_for_exit(&mut child, Duration::from_secs(10)) {
        Some(status) => assert!(
            status.success(),
            "embedded helper should exit 0 after shutdown, got {status}"
        ),
        None => {
            kill_and_reap(&mut child);
            panic!("embedded helper did not exit after shutdown (orphan risk)");
        }
    }
}

#[test]
fn embedded_helper_exits_zero_when_the_app_closes_the_pipe() {
    let mut server = HelperPipeServer::create().expect("pipe server");
    let token = server.token().to_string();
    let mut child = spawn_embedded_helper(server.pipe_name(), std::process::id(), &token);

    server
        .accept(Duration::from_secs(20), None)
        .expect("embedded helper connects and authenticates");
    // Wait until the helper has consumed the handshake ack and is idle in its
    // request loop; closing the pipe from the server side discards unread
    // bytes, so dropping right after `accept` would race with the ack read.
    assert_eq!(
        server
            .call(HelperCall::Ping, Duration::from_secs(10), None)
            .expect("ping"),
        HelperReply::Pong
    );

    // Close the pipe without a shutdown: the embedded helper must notice and exit.
    drop(server);
    match wait_for_exit(&mut child, Duration::from_secs(10)) {
        Some(status) => {
            if !status.success() {
                let mut stderr = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    use std::io::Read;
                    let _ = pipe.read_to_string(&mut stderr);
                }
                panic!("embedded helper exited with {status}: {stderr}");
            }
        }
        None => {
            kill_and_reap(&mut child);
            panic!("embedded helper did not exit after the pipe was closed (orphan risk)");
        }
    }
}

#[test]
fn embedded_helper_rejects_a_wrong_token_with_exit_code_4() {
    let mut server = HelperPipeServer::create().expect("pipe server");
    // Hand the helper a different token than the server expects.
    let wrong_token = "0".repeat(64);
    let mut child = spawn_embedded_helper(server.pipe_name(), std::process::id(), &wrong_token);

    let outcome = server.accept(Duration::from_secs(20), None);
    assert!(
        matches!(outcome, Err(HelperIpcError::Rejected(_))),
        "server accepted a wrong token: {outcome:?}"
    );
    assert!(!server.is_connected());

    match wait_for_exit(&mut child, Duration::from_secs(10)) {
        Some(status) => assert_eq!(
            status.code(),
            Some(4),
            "rejected embedded helper should exit with the permission-blocked code"
        ),
        None => {
            kill_and_reap(&mut child);
            panic!("embedded helper did not exit after the handshake was rejected");
        }
    }
}

#[test]
fn embedded_helper_refuses_a_foreign_parent_pid_with_exit_code_4() {
    let server = HelperPipeServer::create().expect("pipe server");
    let other_pid = std::process::id().wrapping_add(4242);
    let token = server.token().to_string();
    let mut child = spawn_embedded_helper(server.pipe_name(), other_pid, &token);

    match wait_for_exit(&mut child, Duration::from_secs(10)) {
        Some(status) => assert_eq!(
            status.code(),
            Some(4),
            "embedded helper with a foreign parent pid should exit with the rejected code"
        ),
        None => {
            kill_and_reap(&mut child);
            panic!("embedded helper did not exit after the parent pid check failed");
        }
    }
    assert!(!server.is_connected());
}

fn run_bad_arguments(args: &[&str]) -> i32 {
    let child = Command::new(APP_EXE)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn smb-app with bad helper arguments");
    let output = child.wait_with_output().expect("wait for smb-app");
    // Never print the token or the pipe name, only the exit code.
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("--token"),
        "the error message should not echo arguments"
    );
    output.status.code().unwrap_or(-1)
}

#[test]
fn embedded_helper_exits_with_code_2_on_unknown_missing_or_duplicate_arguments() {
    let pipe = r"\\.\pipe\SkydiveDotMicBridge-skydive-helper-argtest";
    let token = "a".repeat(64);

    // No arguments at all after the flag.
    assert_eq!(run_bad_arguments(&[SELF_HELPER_FLAG]), 2);
    // Missing --parent-pid and --token.
    assert_eq!(run_bad_arguments(&[SELF_HELPER_FLAG, "--pipe", pipe]), 2);
    // Unknown flag.
    assert_eq!(
        run_bad_arguments(&[
            SELF_HELPER_FLAG,
            "--pipe",
            pipe,
            "--parent-pid",
            "1",
            "--token",
            &token,
            "--bogus",
        ]),
        2
    );
    // Duplicate --token.
    assert_eq!(
        run_bad_arguments(&[
            SELF_HELPER_FLAG,
            "--pipe",
            pipe,
            "--parent-pid",
            "1",
            "--token",
            &token,
            "--token",
            &token,
        ]),
        2
    );
    // Pipe name outside the dedicated prefix.
    assert_eq!(
        run_bad_arguments(&[
            SELF_HELPER_FLAG,
            "--pipe",
            r"\\.\pipe\some-other-pipe",
            "--parent-pid",
            "1",
            "--token",
            &token,
        ]),
        2
    );
    // Token that is not a 64-character hex string.
    assert_eq!(
        run_bad_arguments(&[
            SELF_HELPER_FLAG,
            "--pipe",
            pipe,
            "--parent-pid",
            "1",
            "--token",
            "not-a-token",
        ]),
        2
    );
}

#[test]
fn the_helper_flag_does_not_start_the_gui_or_self_check() {
    // `--skydive-helper` must be handled before single-instance, GUI, WebView2,
    // HID and settings; an invalid invocation exits 2 immediately without
    // touching the running app.
    assert_eq!(
        run_bad_arguments(&[SELF_HELPER_FLAG, "--self-check"]),
        2,
        "the helper flag must not fall through to --self-check"
    );
}
