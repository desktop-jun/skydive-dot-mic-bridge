//! Single-shot, on-demand helper for Skydive + Dot Mic Bridge (E2 Step 1b).
//!
//! `smb-skydive-helper` provides three one-shot commands for an elevated
//! PowerShell while `skydive-dot-mic-bridge.exe` runs non-elevated:
//!
//! - `snapshot` - read-only: integrity levels, UIPI barrier, WASAPI capture
//!   state, the [`evaluate_snapshot`](smb_skydive::evaluate_snapshot)
//!   judgement and a privacy-safe element summary.
//! - `invoke mic --expect idle` - one `Invoke` on the `Mic` button, only
//!   while Skydive is observed `IdleNotListening`, then confirm `Listening`.
//! - `invoke stop --expect listening|any` - one `Invoke` to stop listening
//!   (or to stop a running task with `--expect any`), then confirm the
//!   resulting state.
//!
//! The helper never launches `skydive-dot-mic-bridge.exe`, never sends shortcut keys, never
//! writes files and never changes Windows settings. Task title text is
//! dropped inside `smb-skydive` before this crate sees it, so neither JSON
//! nor human output can contain it.
//!
//! `--self-check` runs the whole pipeline against a fake
//! [`SkydiveUiBackend`](smb_skydive::SkydiveUiBackend), so it works without
//! elevation and without touching the real Skydive UI.
//!
//! # Exit codes
//!
//! `0` confirmed / success, `1` unconfirmed, `2` usage error, `3` rejected
//! before pressing anything, `4` permission blocked (UIPI, higher integrity
//! level or another user), `5` the Skydive UI could not be read.
#![warn(missing_docs)]

pub mod cli;
pub mod report;
pub mod run;
pub mod selfcheck;
pub mod serve_pipe;
