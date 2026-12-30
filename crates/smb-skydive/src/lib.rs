//! Skydive integration for the DJI Mic Mini 2S bridge.
//!
//! The crate is split into these layers:
//!
//! * [`uia`] — the [`SkydiveUiBackend`] abstraction, a strict evidence-based
//!   state classifier, and (on Windows) a UI Automation implementation that
//!   only ever targets the recognised top-level windows of `Skydive.exe`.
//! * [`capture`] — read-only state of the capture audio session of
//!   `Skydive.exe` (is the microphone open).
//! * [`integrity`] — integrity levels of this process and of `Skydive.exe`,
//!   used to recognise when Windows UIPI hides the Skydive UI.
//! * [`shortcut`] — user-configured [`ShortcutSpec`] parsing/validation and a
//!   [`ShortcutSender`] abstraction with a Windows `SendInput` implementation.
//!   No default shortcut is ever assumed.
//! * [`app_launch`] — [`SkydiveAppLauncher`], which opens the packaged
//!   Skydive app when no `Skydive.exe` process exists at all (the launch
//!   shortcut reaches nothing then), without any error dialog.
//! * [`controller`] — [`SkydiveController`], which implements
//!   [`smb_core::target::ActionTarget`] and only acts on state-confirmed
//!   transitions, with an explicit Dry-Run mode.
//!
//! Nothing in this crate injects code into processes, uses private APIs,
//! performs unconditional coordinate clicks, mutes the Windows microphone,
//! or guesses unconfirmed shortcuts. When the UI cannot be observed the state
//! is reported as `SkydiveState::Unknown` and no operation is performed.

#![warn(missing_docs)]

pub mod app_launch;
pub mod capture;
pub mod controller;
pub mod helper_backend;
pub mod helper_ipc;
pub mod integrity;
pub mod shortcut;
pub mod uia;

pub use app_launch::{AppLaunchError, SkydiveAppLauncher, SKYDIVE_APP_USER_MODEL_ID};
pub use capture::CaptureState;
pub use controller::{
    ExecutionMode, IntentRecord, NoAppLauncher, SettlePolicy, SkydiveController, WarmUp,
    WarmUpSkip, APP_REOPEN_GUARD_MS, COLD_LAUNCH_STANDBY_GRACE_MS,
};
pub use helper_backend::{
    HelperBackedSkydiveUi, HelperEnableOutcome, HelperStatus, HELPER_EXE_NAME,
};
pub use helper_ipc::{
    HelperCall, HelperIpcError, HelperPipeClient, HelperPipeServer, HelperReply, HelperRequest,
    HelperResponse,
};
pub use integrity::IntegrityInfo;
pub use shortcut::{Modifiers, NamedKey, ShortcutError, ShortcutKey, ShortcutSender, ShortcutSpec};
pub use uia::{
    evaluate_snapshot, plan_invoke, InvokeAction, InvokePlan, LightSignal, SkydiveElement,
    SkydiveUiBackend, StateDetail, StateReport, StopVia, TitleKind, UiElementSnapshot, UiError,
    UiSnapshot, UiWindowSnapshot, WindowKind, MAX_UIA_ELEMENTS, MIC_STOP_NAMES,
    SKYDIVE_PROCESS_NAME, VOICE_SESSION_TITLES,
};

#[cfg(windows)]
pub use app_launch::WindowsSkydiveAppLauncher;
#[cfg(windows)]
pub use shortcut::WindowsShortcutSender;
#[cfg(windows)]
pub use uia::WindowsSkydiveUia;
