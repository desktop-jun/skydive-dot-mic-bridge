//! Command-line parsing for `smb-skydive-helper`.
//!
//! The helper parses its arguments by hand instead of using a CLI framework,
//! so the binary carries no dependency beyond `smb-core`, `smb-skydive`,
//! `serde` and `serde_json`.

use std::fmt;

/// Version reported by `--version` and embedded in every report.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The value accepted by `invoke mic --expect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicExpect {
    /// Press `Mic` only while Skydive is observed parked and not listening.
    Idle,
}

impl MicExpect {
    /// Spelling used on the command line and in reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
        }
    }
}

/// The value accepted by `invoke stop --expect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopExpect {
    /// Press `StopListening` only while Skydive is observed listening.
    Listening,
    /// Stop whatever is running: `StopListening` while listening, `StopTask`
    /// while a task runs; refuse every other state.
    Any,
}

impl StopExpect {
    /// Spelling used on the command line and in reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Any => "any",
        }
    }
}

/// One parsed command of the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `--help` / `-h`
    Help,
    /// `--version` / `-V`
    Version,
    /// `--self-check`
    SelfCheck,
    /// `snapshot [--json]`
    Snapshot {
        /// Print one line of JSON on stdout.
        json: bool,
    },
    /// `invoke mic [--expect idle] [--json]`
    InvokeMic {
        /// Precondition checked before anything is pressed.
        expect: MicExpect,
        /// Print one line of JSON on stdout.
        json: bool,
    },
    /// `invoke stop [--expect listening|any] [--json]`
    InvokeStop {
        /// Precondition checked before anything is pressed.
        expect: StopExpect,
        /// Print one line of JSON on stdout.
        json: bool,
    },
    /// `serve-pipe --pipe <name> --parent-pid <pid> --token <hex>`
    ///
    /// Internal: launched elevated by the app; never for manual use.
    ServePipe {
        /// Named pipe created by the app.
        pipe: String,
        /// Process id of the app that created the pipe.
        parent_pid: u32,
        /// One-use handshake token.
        token: String,
    },
}

impl Command {
    /// Whether the command asked for one-line JSON output.
    pub const fn json(&self) -> bool {
        match self {
            Self::Snapshot { json }
            | Self::InvokeMic { json, .. }
            | Self::InvokeStop { json, .. } => *json,
            _ => false,
        }
    }
}

/// A command line that could not be understood.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    message: String,
}

impl CliError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// Human-readable description of the problem.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

/// Short usage block printed after a usage error.
pub fn usage() -> &'static str {
    "usage:\n  \
     smb-skydive-helper snapshot [--json]\n  \
     smb-skydive-helper invoke mic [--expect idle] [--json]\n  \
     smb-skydive-helper invoke stop [--expect listening|any] [--json]\n  \
     smb-skydive-helper --self-check\n  \
     smb-skydive-helper serve-pipe --pipe <name> --parent-pid <pid> --token <hex>\n  \
     smb-skydive-helper --help | --version"
}

/// Full help text printed by `--help`.
pub fn help_text() -> String {
    format!(
        "smb-skydive-helper {VERSION} - single-shot helper for Skydive + Dot Mic Bridge\n\
\n\
USAGE:\n\
    smb-skydive-helper snapshot [--json]\n\
    smb-skydive-helper invoke mic [--expect idle] [--json]\n\
    smb-skydive-helper invoke stop [--expect listening|any] [--json]\n\
    smb-skydive-helper --self-check\n\
    smb-skydive-helper serve-pipe --pipe <name> --parent-pid <pid> --token <hex>\n\
    smb-skydive-helper --help | --version\n\
\n\
COMMANDS:\n\
    snapshot          Read-only. Shows integrity levels, the UIPI barrier, the WASAPI\n\
                      capture state, the state judgement and a privacy-safe element\n\
                      summary. Never presses or invokes anything.\n\
    invoke mic        One Invoke on the Mic button, only when the observed state is\n\
                      IdleNotListening (--expect idle is the only accepted value), then\n\
                      confirms the transition to Listening with SettlePolicy::production().\n\
    invoke stop       One Invoke: StopListening while Listening; with --expect any also\n\
                      StopTask while a task is running. Confirms the resulting state with\n\
                      SettlePolicy::production(). --expect defaults to listening.\n\
    --self-check      Non-elevated self-diagnosis through a fake UI backend. Never touches\n\
                      the real Skydive window and never sends an Invoke to it.\n\
    serve-pipe        Internal: connects to the named pipe created by Skydive + Dot Mic Bridge\n\
                      (same user, same parent process, one-use token), watches the parent\n\
                      process and serves only ping / snapshot / invoke / shutdown. Started\n\
                      elevated by the app; not for manual use.\n\
\n\
OPTIONS:\n\
    --json            Print exactly one line of JSON on stdout (nothing else on stdout).\n\
    --expect <value>  Precondition checked before anything is pressed.\n\
                      mic : idle\n\
                      stop: listening | any\n\
\n\
EXIT CODES:\n\
    0  confirmed / snapshot succeeded / self-check passed\n\
    1  invoked, but the expected new state was not observed (unconfirmed)\n\
    2  usage error (nothing was done)\n\
    3  rejected: a precondition was not met (nothing was pressed)\n\
    4  permission blocked: UIPI, higher integrity level or another user (nothing was pressed)\n\
    5  error: the Skydive UI could not be read (nothing was pressed)\n"
    )
}

/// Parse arguments without the program name.
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    let mut rest = args.iter().map(String::as_str);
    let Some(first) = rest.next() else {
        return Err(CliError::new("missing command (try --help)"));
    };
    match first {
        "-h" | "--help" => help_or_error(rest),
        "-V" | "--version" => Ok(Command::Version),
        "--self-check" => {
            if let Some(extra) = rest.next() {
                return Err(CliError::new(format!(
                    "unexpected argument '{extra}' after --self-check"
                )));
            }
            Ok(Command::SelfCheck)
        }
        "snapshot" => parse_snapshot(rest),
        "invoke" => parse_invoke(rest),
        "serve-pipe" => parse_serve_pipe(rest),
        other => Err(CliError::new(format!(
            "unknown command '{other}' (try --help)"
        ))),
    }
}

/// Prefix of the pipe name; must match `smb_skydive::helper_ipc::PIPE_PREFIX`.
const PIPE_PREFIX: &str = r"\\.\pipe\SkydiveDotMicBridge-skydive-helper-";

fn parse_serve_pipe<'a>(mut rest: impl Iterator<Item = &'a str>) -> Result<Command, CliError> {
    let mut pipe: Option<String> = None;
    let mut parent_pid: Option<u32> = None;
    let mut token: Option<String> = None;
    while let Some(arg) = rest.next() {
        match arg {
            "-h" | "--help" => return help_or_error(rest),
            "--pipe" => {
                let value = rest
                    .next()
                    .ok_or_else(|| CliError::new("serve-pipe: --pipe needs a value"))?;
                pipe = Some(parse_pipe_name(value)?);
            }
            "--parent-pid" => {
                let value = rest
                    .next()
                    .ok_or_else(|| CliError::new("serve-pipe: --parent-pid needs a value"))?;
                parent_pid = Some(parse_parent_pid(value)?);
            }
            "--token" => {
                let value = rest
                    .next()
                    .ok_or_else(|| CliError::new("serve-pipe: --token needs a value"))?;
                token = Some(parse_token(value)?);
            }
            other => {
                return Err(CliError::new(format!(
                    "serve-pipe: unexpected argument '{other}'"
                )));
            }
        }
    }
    Ok(Command::ServePipe {
        pipe: pipe.ok_or_else(|| CliError::new("serve-pipe: --pipe is required"))?,
        parent_pid: parent_pid
            .ok_or_else(|| CliError::new("serve-pipe: --parent-pid is required"))?,
        token: token.ok_or_else(|| CliError::new("serve-pipe: --token is required"))?,
    })
}

fn parse_pipe_name(value: &str) -> Result<String, CliError> {
    let suffix = value.strip_prefix(PIPE_PREFIX).ok_or_else(|| {
        CliError::new(format!(
            "serve-pipe: --pipe must start with '{PIPE_PREFIX}'"
        ))
    })?;
    if suffix.is_empty() || suffix.len() > 64 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CliError::new(
            "serve-pipe: --pipe suffix must be 1 to 64 hex characters",
        ));
    }
    Ok(value.to_string())
}

fn parse_parent_pid(value: &str) -> Result<u32, CliError> {
    let pid: u32 = value
        .parse()
        .map_err(|_| CliError::new("serve-pipe: --parent-pid must be a positive integer"))?;
    if pid == 0 {
        return Err(CliError::new(
            "serve-pipe: --parent-pid must be a positive integer",
        ));
    }
    Ok(pid)
}

/// The token value is never echoed in error messages.
fn parse_token(value: &str) -> Result<String, CliError> {
    if value.len() < 32 || value.len() > 128 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CliError::new(
            "serve-pipe: --token must be 32 to 128 hex characters",
        ));
    }
    Ok(value.to_string())
}

/// `--help` is only accepted on its own; anything after it is a usage error.
fn help_or_error<'a>(mut rest: impl Iterator<Item = &'a str>) -> Result<Command, CliError> {
    match rest.next() {
        Some(extra) => Err(CliError::new(format!(
            "unexpected argument '{extra}' after --help"
        ))),
        None => Ok(Command::Help),
    }
}

fn parse_snapshot<'a>(mut rest: impl Iterator<Item = &'a str>) -> Result<Command, CliError> {
    let mut json = false;
    while let Some(arg) = rest.next() {
        match arg {
            "--json" => json = true,
            "-h" | "--help" => return help_or_error(rest),
            other => {
                return Err(CliError::new(format!(
                    "unexpected argument '{other}' for 'snapshot'"
                )));
            }
        }
    }
    Ok(Command::Snapshot { json })
}

fn parse_invoke<'a>(mut rest: impl Iterator<Item = &'a str>) -> Result<Command, CliError> {
    let Some(target) = rest.next() else {
        return Err(CliError::new("'invoke' needs 'mic' or 'stop'"));
    };
    match target {
        "mic" => {
            let mut json = false;
            let mut expect = MicExpect::Idle;
            while let Some(arg) = rest.next() {
                match arg {
                    "--json" => json = true,
                    "-h" | "--help" => return help_or_error(rest),
                    "--expect" => {
                        let value = rest
                            .next()
                            .ok_or_else(|| CliError::new("--expect needs a value"))?;
                        expect = parse_mic_expect(value)?;
                    }
                    other => match other.strip_prefix("--expect=") {
                        Some(value) => expect = parse_mic_expect(value)?,
                        None => {
                            return Err(CliError::new(format!(
                                "unexpected argument '{other}' for 'invoke mic'"
                            )));
                        }
                    },
                }
            }
            Ok(Command::InvokeMic { expect, json })
        }
        "stop" => {
            let mut json = false;
            let mut expect = StopExpect::Listening;
            while let Some(arg) = rest.next() {
                match arg {
                    "--json" => json = true,
                    "-h" | "--help" => return help_or_error(rest),
                    "--expect" => {
                        let value = rest
                            .next()
                            .ok_or_else(|| CliError::new("--expect needs a value"))?;
                        expect = parse_stop_expect(value)?;
                    }
                    other => match other.strip_prefix("--expect=") {
                        Some(value) => expect = parse_stop_expect(value)?,
                        None => {
                            return Err(CliError::new(format!(
                                "unexpected argument '{other}' for 'invoke stop'"
                            )));
                        }
                    },
                }
            }
            Ok(Command::InvokeStop { expect, json })
        }
        other => Err(CliError::new(format!(
            "'invoke' expects 'mic' or 'stop', not '{other}'"
        ))),
    }
}

fn parse_mic_expect(value: &str) -> Result<MicExpect, CliError> {
    match value {
        "idle" => Ok(MicExpect::Idle),
        other => Err(CliError::new(format!(
            "'invoke mic --expect' accepts only 'idle', not '{other}'"
        ))),
    }
}

fn parse_stop_expect(value: &str) -> Result<StopExpect, CliError> {
    match value {
        "listening" => Ok(StopExpect::Listening),
        "any" => Ok(StopExpect::Any),
        other => Err(CliError::new(format!(
            "'invoke stop --expect' accepts 'listening' or 'any', not '{other}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    const GOOD_PIPE: &str =
        r"\\.\pipe\SkydiveDotMicBridge-skydive-helper-0123456789abcdef0123456789abcdef";
    const GOOD_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn parses_each_command() {
        assert_eq!(
            parse(&args(&["snapshot"])),
            Ok(Command::Snapshot { json: false })
        );
        assert_eq!(
            parse(&args(&["snapshot", "--json"])),
            Ok(Command::Snapshot { json: true })
        );
        assert_eq!(
            parse(&args(&["invoke", "mic"])),
            Ok(Command::InvokeMic {
                expect: MicExpect::Idle,
                json: false
            })
        );
        assert_eq!(
            parse(&args(&["invoke", "mic", "--expect", "idle", "--json"])),
            Ok(Command::InvokeMic {
                expect: MicExpect::Idle,
                json: true
            })
        );
        assert_eq!(
            parse(&args(&["invoke", "mic", "--expect=idle"])),
            Ok(Command::InvokeMic {
                expect: MicExpect::Idle,
                json: false
            })
        );
        assert_eq!(
            parse(&args(&["invoke", "stop"])),
            Ok(Command::InvokeStop {
                expect: StopExpect::Listening,
                json: false
            })
        );
        assert_eq!(
            parse(&args(&["invoke", "stop", "--expect", "any", "--json"])),
            Ok(Command::InvokeStop {
                expect: StopExpect::Any,
                json: true
            })
        );
        assert_eq!(
            parse(&args(&["invoke", "stop", "--expect=listening"])),
            Ok(Command::InvokeStop {
                expect: StopExpect::Listening,
                json: false
            })
        );
        assert_eq!(parse(&args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse(&args(&["-h"])), Ok(Command::Help));
        assert_eq!(parse(&args(&["--version"])), Ok(Command::Version));
        assert_eq!(parse(&args(&["-V"])), Ok(Command::Version));
        assert_eq!(parse(&args(&["--self-check"])), Ok(Command::SelfCheck));
        assert_eq!(
            parse(&args(&["invoke", "mic", "--help"])),
            Ok(Command::Help)
        );
        assert_eq!(
            parse(&args(&[
                "serve-pipe",
                "--pipe",
                GOOD_PIPE,
                "--parent-pid",
                "4321",
                "--token",
                GOOD_TOKEN,
            ])),
            Ok(Command::ServePipe {
                pipe: GOOD_PIPE.to_string(),
                parent_pid: 4321,
                token: GOOD_TOKEN.to_string(),
            })
        );
    }

    #[test]
    fn rejects_bad_command_lines() {
        let bad: &[&[&str]] = &[
            &[],
            &["frobnicate"],
            &["invoke"],
            &["invoke", "start"],
            &["invoke", "mic", "--expect", "listening"],
            &["invoke", "mic", "--expect"],
            &["invoke", "mic", "--expect", ""],
            &["invoke", "stop", "--expect", "idle"],
            &["invoke", "stop", "--expect"],
            &["snapshot", "--elevate"],
            &["snapshot", "extra"],
            &["--self-check", "--json"],
            &["--help", "extra"],
            &["serve-pipe"],
            &["serve-pipe", "--pipe", GOOD_PIPE],
            &[
                "serve-pipe",
                "--pipe",
                r"\\.\pipe\evil",
                "--parent-pid",
                "1",
                "--token",
                GOOD_TOKEN,
            ],
            &[
                "serve-pipe",
                "--pipe",
                GOOD_PIPE,
                "--parent-pid",
                "0",
                "--token",
                GOOD_TOKEN,
            ],
            &[
                "serve-pipe",
                "--pipe",
                GOOD_PIPE,
                "--parent-pid",
                "abc",
                "--token",
                GOOD_TOKEN,
            ],
            &[
                "serve-pipe",
                "--pipe",
                GOOD_PIPE,
                "--parent-pid",
                "1",
                "--token",
                "short",
            ],
            &[
                "serve-pipe",
                "--pipe",
                GOOD_PIPE,
                "--parent-pid",
                "1",
                "--token",
                GOOD_TOKEN,
                "--json",
            ],
        ];
        for case in bad {
            assert!(
                parse(&args(case)).is_err(),
                "expected an error for {case:?}"
            );
        }
    }

    #[test]
    fn json_flag_reports_the_request() {
        assert!(Command::Snapshot { json: true }.json());
        assert!(!Command::Snapshot { json: false }.json());
        assert!(Command::InvokeMic {
            expect: MicExpect::Idle,
            json: true
        }
        .json());
        assert!(!Command::Help.json());
        assert!(!Command::SelfCheck.json());
        assert!(!Command::ServePipe {
            pipe: GOOD_PIPE.to_string(),
            parent_pid: 1,
            token: GOOD_TOKEN.to_string(),
        }
        .json());
    }

    #[test]
    fn help_mentions_every_subcommand_and_exit_code() {
        let text = help_text();
        for needle in [
            "snapshot",
            "invoke mic",
            "invoke stop",
            "serve-pipe",
            "--expect",
            "--self-check",
            "--json",
            "EXIT CODES",
            "0  confirmed",
            "3  rejected",
            "4  permission blocked",
            "5  error",
        ] {
            assert!(text.contains(needle), "help is missing {needle:?}");
        }
    }
}
