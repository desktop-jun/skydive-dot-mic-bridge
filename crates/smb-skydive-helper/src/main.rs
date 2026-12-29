//! Entry point of `smb-skydive-helper`.

use std::process::ExitCode;

use smb_skydive::shortcut::{ShortcutError, ShortcutSender, ShortcutSpec};
use smb_skydive::uia::WindowsSkydiveUia;
use smb_skydive::{ExecutionMode, SettlePolicy, SkydiveController};

use smb_skydive_helper::cli::{self, Command};
use smb_skydive_helper::report::{exit_codes, ErrorReport, TOOL_VERSION};
use smb_skydive_helper::run::{run_invoke, run_snapshot, InvokeRequest};
use smb_skydive_helper::selfcheck;
use smb_skydive_helper::serve_pipe;

/// Shortcut sender used by the helper.
///
/// The helper never configures a launch shortcut, so the controller never
/// calls this. It exists only to satisfy the controller's type parameter and
/// guarantees that no key is ever sent.
struct NeverSendShortcut;

impl ShortcutSender for NeverSendShortcut {
    fn send(&mut self, _spec: &ShortcutSpec) -> Result<(), ShortcutError> {
        Err(ShortcutError::Empty)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = dispatch(&args);
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

fn dispatch(args: &[String]) -> i32 {
    let command = match cli::parse(args) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("error: {error}");
            eprintln!("{}", cli::usage());
            return exit_codes::USAGE;
        }
    };

    match command {
        Command::Help => {
            print!("{}", cli::help_text());
            exit_codes::OK
        }
        Command::Version => {
            println!("smb-skydive-helper {TOOL_VERSION}");
            exit_codes::OK
        }
        Command::SelfCheck => selfcheck::run(),
        Command::Snapshot { json } => real_snapshot(json),
        Command::InvokeMic { expect, json } => real_invoke(InvokeRequest::from_mic(expect), json),
        Command::InvokeStop { expect, json } => real_invoke(InvokeRequest::from_stop(expect), json),
        Command::ServePipe {
            pipe,
            parent_pid,
            token,
        } => real_serve_pipe(&pipe, parent_pid, &token),
    }
}

/// `serve-pipe`: internal elevated server for the pipe link with the app.
///
/// Never prints the token or the pipe name. Exits 0 when the app shut the
/// link down or went away, 4 when the identity/handshake check failed, 5 on
/// a UI or I/O error.
fn real_serve_pipe(pipe: &str, parent_pid: u32, token: &str) -> i32 {
    let ui = match WindowsSkydiveUia::new() {
        Ok(ui) => ui,
        Err(_) => {
            eprintln!("serve-pipe: the Skydive UI reader could not be initialised");
            return exit_codes::ERROR;
        }
    };
    match serve_pipe::serve(pipe, parent_pid, token, &ui) {
        Ok(_report) => exit_codes::OK,
        Err(smb_skydive::HelperIpcError::Rejected(_)) => {
            eprintln!("serve-pipe: identity or handshake check failed; closing");
            exit_codes::PERMISSION_BLOCKED
        }
        Err(_) => {
            eprintln!("serve-pipe: the link with the app could not be established");
            exit_codes::ERROR
        }
    }
}

/// `snapshot`: read the real Skydive UI once (read-only).
fn real_snapshot(json: bool) -> i32 {
    let ui = match WindowsSkydiveUia::new() {
        Ok(ui) => ui,
        Err(error) => return snapshot_failed(json, &error.to_string()),
    };
    match run_snapshot(&ui) {
        Ok(report) => {
            if json {
                println!("{}", report.to_json_line());
            } else {
                println!("{}", report.to_human());
            }
            exit_codes::OK
        }
        Err(error) => snapshot_failed(json, &error.to_string()),
    }
}

fn snapshot_failed(json: bool, message: &str) -> i32 {
    if json {
        println!("{}", ErrorReport::new("snapshot", message).to_json_line());
    } else {
        eprintln!("snapshot failed: {message}");
    }
    exit_codes::ERROR
}

/// `invoke mic` / `invoke stop`: observe, check the precondition, dispatch at
/// most one controller action and confirm the resulting state.
fn real_invoke(request: InvokeRequest, json: bool) -> i32 {
    let ui = match WindowsSkydiveUia::new() {
        Ok(ui) => ui,
        Err(error) => return invoke_failed(request, json, &error.to_string()),
    };
    let mut controller = SkydiveController::new(ui, NeverSendShortcut, ExecutionMode::Live)
        .with_settle_policy(SettlePolicy::production());
    let report = run_invoke(&mut controller, request);
    if json {
        println!("{}", report.to_json_line());
    } else {
        println!("{}", report.to_human());
    }
    report.outcome.exit_code()
}

fn invoke_failed(request: InvokeRequest, json: bool, message: &str) -> i32 {
    if json {
        println!("{}", ErrorReport::new("invoke", message).to_json_line());
    } else {
        eprintln!(
            "invoke {} failed before reading the UI: {message}",
            request.action()
        );
    }
    exit_codes::ERROR
}
