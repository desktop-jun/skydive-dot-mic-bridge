//! UI Automation abstraction and strict, evidence-based Skydive state
//! classification.
//!
//! # What the rules are based on
//!
//! The rules come from elevated read-only captures of a real `Skydive.exe`
//! (2026-12-26). Elements are recognised by `FrameworkId = "XAML"` plus their
//! `AutomationId`, **inside one top-level window at a time**:
//!
//! * the composer window, title `"Skydive"`: `Mic`, `Rest`, `Orb`;
//! * the task pill window, title `"Skydive task"`: `Stop`, `Expand`, `Title`.
//!
//! The same `AutomationId` exists in several Skydive XAML files, so an element
//! is never searched for across windows.
//!
//! # Three independent sources
//!
//! 1. the XAML elements (readable only from an equal or higher integrity
//!    level than `Skydive.exe`, which runs at High with UIAccess);
//! 2. the capture audio session of `Skydive.exe` ([`CaptureState`], readable
//!    from any integrity level);
//! 3. the integrity levels themselves ([`IntegrityInfo`]).
//!
//! When the XAML tree is hidden by the integrity barrier the state stays
//! [`SkydiveState::Unknown`] (fail closed) and [`StateDetail::uipi_blocked`]
//! says why.
//!
//! # Privacy
//!
//! Skydive shows the user's task title in the pill. Element text is therefore
//! dropped **when it is read**: a name is kept only when it is one of the
//! fixed interface strings in [`is_known_ui_string`]; anything else becomes
//! [`NameKind::Redacted`] with an empty string. Nothing in a [`UiSnapshot`],
//! a [`StateReport`] or their `Debug`/`Display` output can carry task text.

use std::fmt;

use serde::{Deserialize, Serialize};
use smb_core::target::SkydiveState;

use crate::capture::CaptureState;
use crate::integrity::{integrity_name, IntegrityInfo};

/// Executable name of the Skydive process.
pub const SKYDIVE_PROCESS_NAME: &str = "Skydive.exe";

/// Window class of Skydive's XAML windows.
pub const SKYDIVE_UI_WINDOW_CLASS: &str = "WinUIDesktopWin32WindowClass";
/// Title of the composer window (holds `Mic`).
pub const MAIN_WINDOW_TITLE: &str = "Skydive";
/// Title of the task pill window (holds `Stop` and `Title`).
pub const TASK_WINDOW_TITLE: &str = "Skydive task";
/// `FrameworkId` of elements served by Skydive's XAML provider.
pub const XAML_FRAMEWORK_ID: &str = "XAML";

/// Pill title while Skydive is listening (recorded on a real machine).
pub const TITLE_LISTENING: &str = "Listening";

/// Names the `Mic` button has while Skydive is idle and ready to listen.
///
/// `"Speak to Skydive"` was recorded from the running app; the longer form is
/// the static value in `Skydive.xaml`.
pub const MIC_IDLE_NAMES: [&str; 2] = ["Speak to Skydive", "Speak to Skydive, Share your screen"];

/// Voice status strings found in the Skydive binary next to `"Listening"`.
///
/// None of them has been observed in the pill yet, so a pill showing one is
/// classified [`SkydiveState::Unknown`]: it is neither confirmed listening
/// nor a task title.
pub const VOICE_STATUS_STRINGS: [&str; 9] = [
    "Starting voice…",
    "Voice paused",
    "Microphone muted",
    "Voice unavailable",
    "Cancel voice connection",
    "Mute microphone",
    "Unmute microphone",
    "Stop Voice",
    "Speak to Skydive",
];

/// Fixed names that identify the composer's `Mic` button as a stop control.
pub const MIC_STOP_NAMES: [&str; 3] = ["Stop Voice", "Cancel voice connection", "Stop Skydive"];

/// Whether a composer element with the `Stop` id is named as a stop control:
/// its name is one of the fixed [`MIC_STOP_NAMES`] (`"Stop Skydive"` is the
/// one recorded for `Stop`; the two voice names are the other stop names in
/// the Skydive binary).
fn is_composer_stop_name(element: &UiElementSnapshot) -> bool {
    element.name_kind == NameKind::Known && MIC_STOP_NAMES.contains(&element.name.as_str())
}
const COMPOSER_CLOSE_NAME: &str = "Stop and hide composer";
const PILL_WORK_LABEL: &str = "Reasoning";

/// Pill titles of a voice session that is on without (yet, or any longer)
/// showing `"Listening"`.
pub const VOICE_SESSION_TITLES: [&str; 3] = ["Starting voice…", "Voice paused", "Microphone muted"];

/// Other fixed interface strings that are safe to keep as element names.
const OTHER_UI_STRINGS: [&str; 9] = [
    "Skydive",
    "Skydive task",
    "WinUI Desktop",
    "Control computer",
    "Stop Skydive",
    COMPOSER_CLOSE_NAME,
    "Expand voice input",
    PILL_WORK_LABEL,
    "Show Skydive",
];

/// Whether `text` is one of the fixed Skydive interface strings.
///
/// Only such strings are ever stored as an element name; see the module
/// documentation on privacy.
pub fn is_known_ui_string(text: &str) -> bool {
    text == TITLE_LISTENING
        || MIC_IDLE_NAMES.contains(&text)
        || VOICE_STATUS_STRINGS.contains(&text)
        || OTHER_UI_STRINGS.contains(&text)
}

/// Skydive XAML elements this crate recognises, by `AutomationId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SkydiveElement {
    /// `Mic` button in the `"Skydive"` window. Named `"Speak to Skydive"`
    /// while idle; invoking it starts listening.
    Mic,
    /// `Stop` button in the `"Skydive task"` window (`"Stop Skydive"`).
    Stop,
    /// `Title` text in the `"Skydive task"` window: `"Listening"` while
    /// listening, otherwise possibly the user's task title (never stored).
    Title,
    /// `Expand` button in the `"Skydive task"` window.
    Expand,
    /// `Orb` button in the `"Skydive"` window while the pill is collapsed.
    Orb,
    /// `Rest` button in the `"Skydive"` window (`"Control computer"`). This
    /// crate never invokes it.
    Rest,
    /// `Close` button (`"Stop and hide composer"`) in the composer.
    Close,
}

impl SkydiveElement {
    /// Every recognised element.
    pub const ALL: [SkydiveElement; 7] = [
        Self::Mic,
        Self::Stop,
        Self::Title,
        Self::Expand,
        Self::Orb,
        Self::Rest,
        Self::Close,
    ];

    /// The element's `AutomationId` (its `x:Name` in the Skydive XAML).
    pub const fn automation_id(self) -> &'static str {
        match self {
            Self::Mic => "Mic",
            Self::Stop => "Stop",
            Self::Title => "Title",
            Self::Expand => "Expand",
            Self::Orb => "Orb",
            Self::Rest => "Rest",
            Self::Close => "Close",
        }
    }

    /// Short label for messages, for example `Mic button`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Mic => "Mic button",
            Self::Stop => "Stop button",
            Self::Title => "pill title",
            Self::Expand => "Expand button",
            Self::Orb => "Orb button",
            Self::Rest => "Rest button",
            Self::Close => "Close button",
        }
    }

    /// The element with this exact `AutomationId`, if it is a recognised one.
    pub fn from_automation_id(automation_id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|element| element.automation_id() == automation_id)
    }
}

/// What happened to an element's text when it was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum NameKind {
    /// The element has no name.
    #[default]
    Empty,
    /// The name is a fixed interface string and is stored as is.
    Known,
    /// The name was something else (possibly user text) and was dropped.
    Redacted,
}

/// Classification of the pill's `Title` text. The text itself is not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TitleKind {
    /// Exactly `"Listening"`.
    Listening,
    /// One of [`VOICE_STATUS_STRINGS`] (not yet observed in the pill).
    VoiceStatus,
    /// Any other text: taken to be a task title.
    OtherTask,
    /// No text.
    Empty,
}

impl fmt::Display for TitleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Listening => "listening",
            Self::VoiceStatus => "voice-status",
            Self::OtherTask => "other-task",
            Self::Empty => "empty",
        })
    }
}

/// Element properties exactly as UI Automation returned them.
///
/// This is the only place raw element text exists; it must be turned into a
/// [`UiElementSnapshot`] with [`UiElementSnapshot::from_raw`] immediately and
/// never logged.
#[derive(Clone, Default)]
pub struct RawElement {
    /// `CurrentName`, unfiltered.
    pub name: String,
    /// `CurrentAutomationId`, unfiltered.
    pub automation_id: String,
    /// `CurrentClassName`, unfiltered.
    pub class_name: String,
    /// `CurrentFrameworkId`, unfiltered.
    pub framework_id: String,
    /// `CurrentControlType`.
    pub control_type: i32,
    /// `CurrentIsEnabled`.
    pub is_enabled: Option<bool>,
    /// `CurrentIsOffscreen`.
    pub is_offscreen: Option<bool>,
    /// The `IsInvokePatternAvailable` property (a property read; no pattern
    /// object is requested).
    pub is_invokable: Option<bool>,
}

/// Keep an identifier-like value (`AutomationId`, class or framework name);
/// drop anything that could be free text.
fn sanitize_identifier(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let plain = !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    plain.then(|| trimmed.to_string())
}

/// Semantic, privacy-filtered snapshot of one UI Automation element.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UiElementSnapshot {
    /// Automation name, kept only when it is a fixed interface string
    /// ([`is_known_ui_string`]); empty otherwise.
    pub name: String,
    /// What happened to the name when it was read.
    pub name_kind: NameKind,
    /// `AutomationId`, kept only when it looks like an identifier.
    pub automation_id: Option<String>,
    /// Class name, kept only when it looks like an identifier.
    pub class_name: Option<String>,
    /// Framework id (`"XAML"` for Skydive's own elements, `"Win32"` for the
    /// window shells every client can see).
    pub framework_id: Option<String>,
    /// UI Automation control type id.
    pub control_type: i32,
    /// Whether the element is enabled.
    pub is_enabled: Option<bool>,
    /// Whether the element is offscreen.
    pub is_offscreen: Option<bool>,
    /// Whether the element offers the Invoke pattern.
    pub is_invokable: Option<bool>,
}

impl UiElementSnapshot {
    /// Filter raw UI Automation properties into a snapshot. Text that is not
    /// a fixed interface string is dropped here and nowhere stored.
    pub fn from_raw(raw: RawElement) -> Self {
        let trimmed = raw.name.trim();
        let (name, name_kind) = if trimmed.is_empty() {
            (String::new(), NameKind::Empty)
        } else if is_known_ui_string(trimmed) {
            (trimmed.to_string(), NameKind::Known)
        } else {
            (String::new(), NameKind::Redacted)
        };
        Self {
            name,
            name_kind,
            automation_id: sanitize_identifier(&raw.automation_id),
            class_name: sanitize_identifier(&raw.class_name),
            framework_id: sanitize_identifier(&raw.framework_id),
            control_type: raw.control_type,
            is_enabled: raw.is_enabled,
            is_offscreen: raw.is_offscreen,
            is_invokable: raw.is_invokable,
        }
    }

    /// True for elements served by Skydive's XAML provider.
    pub fn is_xaml(&self) -> bool {
        self.framework_id.as_deref() == Some(XAML_FRAMEWORK_ID)
    }

    /// The recognised Skydive element this is: a XAML element whose
    /// `AutomationId` is a known one.
    pub fn known_element(&self) -> Option<SkydiveElement> {
        if !self.is_xaml() {
            return None;
        }
        self.automation_id
            .as_deref()
            .and_then(SkydiveElement::from_automation_id)
    }

    /// Visible evidence: the element is not known to be offscreen.
    pub fn visible_in_tree(&self) -> bool {
        self.is_offscreen != Some(true)
    }

    /// Safe to invoke: visible, confirmed enabled and confirmed invokable.
    pub fn invoke_ready(&self) -> bool {
        self.visible_in_tree() && self.is_enabled == Some(true) && self.is_invokable == Some(true)
    }

    /// Classification of this element's text as a pill title.
    pub fn title_kind(&self) -> TitleKind {
        match self.name_kind {
            NameKind::Empty => TitleKind::Empty,
            NameKind::Redacted => TitleKind::OtherTask,
            NameKind::Known if self.name == TITLE_LISTENING => TitleKind::Listening,
            NameKind::Known if VOICE_STATUS_STRINGS.contains(&self.name.as_str()) => {
                TitleKind::VoiceStatus
            }
            // Any other fixed interface string is not a voice status.
            NameKind::Known => TitleKind::OtherTask,
        }
    }

    fn describe(&self) -> String {
        let name = match self.name_kind {
            NameKind::Empty => "name empty".to_string(),
            NameKind::Known => format!("name '{}'", self.name),
            NameKind::Redacted => "name withheld".to_string(),
        };
        format!(
            "{name}, enabled={}, offscreen={}, invokable={}",
            tri_state(self.is_enabled),
            tri_state(self.is_offscreen),
            tri_state(self.is_invokable)
        )
    }
}

fn tri_state(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    }
}

/// Which Skydive window a top-level window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowKind {
    /// The composer window, title `"Skydive"`.
    Main,
    /// The task pill window, title `"Skydive task"`.
    Task,
}

impl WindowKind {
    /// The window title this kind is recognised by.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Main => MAIN_WINDOW_TITLE,
            Self::Task => TASK_WINDOW_TITLE,
        }
    }
}

/// Recognise a visible top-level Skydive window by class and exact title.
/// Anything else (overlays, unknown dialogs) is `None` and is not read.
pub fn classify_window(class_name: &str, title: &str) -> Option<WindowKind> {
    if class_name != SKYDIVE_UI_WINDOW_CLASS {
        return None;
    }
    match title {
        MAIN_WINDOW_TITLE => Some(WindowKind::Main),
        TASK_WINDOW_TITLE => Some(WindowKind::Task),
        _ => None,
    }
}

/// The elements read from one recognised top-level window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiWindowSnapshot {
    /// Which Skydive window this is.
    pub kind: WindowKind,
    /// Elements of this window only, in tree order.
    pub elements: Vec<UiElementSnapshot>,
}

impl UiWindowSnapshot {
    /// Visible XAML elements of this window that are the given element.
    fn find(&self, wanted: SkydiveElement) -> Vec<(usize, &UiElementSnapshot)> {
        self.elements
            .iter()
            .enumerate()
            .filter(|(_, element)| {
                element.visible_in_tree() && element.known_element() == Some(wanted)
            })
            .collect()
    }
}

/// Snapshot of the Skydive UI and its side signals at one point in time.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UiSnapshot {
    /// Whether a process named `Skydive.exe` is running.
    pub process_present: bool,
    /// Process IDs of `Skydive.exe` instances.
    pub process_ids: Vec<u32>,
    /// The recognised, visible Skydive windows that were read.
    pub windows: Vec<UiWindowSnapshot>,
    /// Visible Skydive windows that are neither recognised nor auxiliary
    /// (for example an overlay). They are counted, not read.
    pub unrecognised_windows: usize,
    /// Visible Skydive windows skipped because they are auxiliary (taskbar
    /// helper or minimized), not an on-screen UI window.
    pub auxiliary_windows_skipped: usize,
    /// True only when every recognised window was walked completely.
    pub complete: bool,
    /// Errors encountered while reading the UI (system messages only).
    pub errors: Vec<String>,
    /// Capture audio session state of `Skydive.exe`.
    pub capture: CaptureState,
    /// Integrity of this process and of `Skydive.exe`.
    pub integrity: IntegrityInfo,
}

impl UiSnapshot {
    /// Snapshot representing "Skydive is not running".
    pub fn not_running() -> Self {
        Self::default()
    }

    /// Number of recognised windows whose UI tree was read.
    pub fn windows_inspected(&self) -> usize {
        self.windows.len()
    }

    /// Number of elements served by Skydive's XAML provider, in all windows.
    pub fn xaml_element_count(&self) -> usize {
        self.windows
            .iter()
            .flat_map(|window| window.elements.iter())
            .filter(|element| element.is_xaml())
            .count()
    }

    /// True when `Skydive.exe` runs at a higher integrity level than this
    /// process and not a single XAML element could be read: Windows UIPI is
    /// hiding the UI. This is a statement about access, not about Skydive.
    pub fn uipi_blocked(&self) -> bool {
        self.process_present && self.integrity.target_is_higher() && self.xaml_element_count() == 0
    }

    /// True when `Skydive.exe` shows no on-screen window at all: only
    /// auxiliary windows are visible and nothing failed while reading.
    fn background_standby(&self) -> bool {
        self.process_present
            && self.errors.is_empty()
            && self.windows.is_empty()
            && self.unrecognised_windows == 0
            && self.auxiliary_windows_skipped > 0
    }

    fn windows_of(&self, kind: WindowKind) -> Vec<(usize, &UiWindowSnapshot)> {
        self.windows
            .iter()
            .enumerate()
            .filter(|(_, window)| window.kind == kind)
            .collect()
    }
}

/// Upper bound of elements kept from one window.
///
/// The recorded Skydive windows hold four to six control-view elements. A
/// window with more than this is not one the classifier knows: the read is
/// marked incomplete and the state stays `Unknown`.
pub const MAX_UIA_ELEMENTS: usize = 200;

/// How many of `found` elements are kept, and whether the rest was cut off.
#[cfg_attr(not(windows), allow(dead_code))]
fn kept_elements(found: usize) -> (usize, bool) {
    (found.min(MAX_UIA_ELEMENTS), found > MAX_UIA_ELEMENTS)
}

/// Cheap facts about `Skydive.exe` that are read without ever calling into
/// it: the process list, the list of its top-level windows and its capture
/// audio session.
///
/// Reading the UI itself goes through the UI thread of `Skydive.exe`, the
/// same thread that serves its global input hook, so it must not be done on
/// a timer. A caller polls this signal instead and reads the UI
/// ([`SkydiveUiBackend::snapshot`]) only when the signal changed, when the
/// user pressed a button, or when a helper has just been connected.
///
/// Every transition the classifier knows changes this signal: starting or
/// stopping listening opens or closes the capture stream and the task pill
/// window, a task starting or ending shows or hides the pill, and
/// `Skydive.exe` starting or exiting changes the process list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LightSignal {
    /// Process ids of `Skydive.exe`, sorted.
    pub process_ids: Vec<u32>,
    /// Number of visible `"Skydive"` windows.
    pub main_windows: usize,
    /// Number of visible `"Skydive task"` windows.
    pub task_windows: usize,
    /// Number of visible Skydive windows that are not recognised.
    pub unrecognised_windows: usize,
    /// Number of visible auxiliary Skydive windows (taskbar helper,
    /// minimized).
    pub auxiliary_windows: usize,
    /// Capture audio session state of `Skydive.exe`.
    pub capture: CaptureState,
}

impl LightSignal {
    /// The signal a reader of `snapshot` would have seen at the same moment.
    pub fn from_snapshot(snapshot: &UiSnapshot) -> Self {
        let mut process_ids = snapshot.process_ids.clone();
        process_ids.sort_unstable();
        Self {
            process_ids,
            main_windows: snapshot.windows_of(WindowKind::Main).len(),
            task_windows: snapshot.windows_of(WindowKind::Task).len(),
            unrecognised_windows: snapshot.unrecognised_windows,
            auxiliary_windows: snapshot.auxiliary_windows_skipped,
            capture: snapshot.capture,
        }
    }

    /// Whether a `Skydive.exe` process exists.
    pub fn process_present(&self) -> bool {
        !self.process_ids.is_empty()
    }

    /// Whether a visible `"Skydive"` window exists.
    pub fn has_main_window(&self) -> bool {
        self.main_windows > 0
    }

    /// Whether a visible `"Skydive task"` window exists.
    pub fn has_task_window(&self) -> bool {
        self.task_windows > 0
    }

    /// `Some(true)` while `Skydive.exe` has the microphone open,
    /// `Some(false)` when confirmed closed, `None` when unreadable.
    pub fn capture_active(&self) -> Option<bool> {
        self.capture.active()
    }
}

/// Class-name prefix of Skydive's taskbar helper window (followed by a GUID).
const TASKBAR_HELPER_CLASS_PREFIX: &str = "OpenAI.Skydive.Taskbar.";

/// Windows parks minimized windows at this coordinate.
const MINIMIZED_COORDINATE: i32 = -32000;

/// Whether a visible top-level Skydive window is auxiliary, that is, not an
/// on-screen UI window.
pub fn is_auxiliary_window(class_name: &str, is_minimized: bool, left: i32, top: i32) -> bool {
    class_name.starts_with(TASKBAR_HELPER_CLASS_PREFIX)
        || is_minimized
        || (left <= MINIMIZED_COORDINATE && top <= MINIMIZED_COORDINATE)
}

/// Which element ends the voice session or stops work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopVia {
    /// `Stop` in the `"Skydive task"` pill (the recorded layout).
    PillStop,
    /// `Stop` in the `"Skydive"` composer window.
    ComposerStop,
    /// `Close` with its known stop name in the composer.
    ComposerClose,
    /// The composer's `Mic` button while it carries one of
    /// [`MIC_STOP_NAMES`].
    ComposerMic,
}

impl StopVia {
    /// The window the element is in.
    pub const fn window(self) -> WindowKind {
        match self {
            Self::PillStop => WindowKind::Task,
            Self::ComposerStop | Self::ComposerClose | Self::ComposerMic => WindowKind::Main,
        }
    }

    /// The element that is invoked.
    pub const fn element(self) -> SkydiveElement {
        match self {
            Self::PillStop | Self::ComposerStop => SkydiveElement::Stop,
            Self::ComposerClose => SkydiveElement::Close,
            Self::ComposerMic => SkydiveElement::Mic,
        }
    }
}

/// Structured facts behind a [`StateReport`], for callers that need more
/// than the state (for example to tell "blocked" from "no marker").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StateDetail {
    /// A `Skydive.exe` process exists. It tells the two kinds of
    /// [`SkydiveState::NotRunning`] apart: with a process Skydive is waiting
    /// in the background and only its window is missing; without one nothing
    /// of Skydive is running at all. A report that could not be read
    /// ([`StateReport::unreadable`]) leaves this `false` without knowing, so
    /// it only means something together with the state.
    pub process_present: bool,
    /// `Skydive.exe` is at a higher integrity level and no XAML element was
    /// readable: the state cannot be read from this process.
    pub uipi_blocked: bool,
    /// Capture audio session state of `Skydive.exe`.
    pub capture: CaptureState,
    /// `Some(true)` while `Skydive.exe` has the microphone open,
    /// `Some(false)` when confirmed closed, `None` when unreadable.
    pub wasapi_capture_active: Option<bool>,
    /// A visible `"Skydive task"` window exists (visible from any integrity
    /// level).
    pub has_task_window: bool,
    /// Classification of the pill title or the redacted task label.
    pub task_title: Option<TitleKind>,
    /// Number of XAML elements that were readable.
    pub xaml_elements: usize,
    /// The state was decided by a rule that has not been confirmed on a real
    /// machine yet.
    pub unverified_rule: bool,
    /// The element that stops the voice session or work, when identified.
    pub stop_via: Option<StopVia>,
    /// Integrity of this process and of `Skydive.exe`.
    pub integrity: IntegrityInfo,
}

/// Outcome of classifying a [`UiSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateReport {
    /// The classified state.
    pub state: SkydiveState,
    /// Human-readable evidence items used for the decision.
    pub evidence: Vec<String>,
    /// Short explanation of the decision (especially for `Unknown`).
    pub reason: String,
    /// Structured facts behind the decision.
    pub detail: StateDetail,
}

impl StateReport {
    /// A report for a state that could not be read at all.
    pub fn unreadable(reason: impl Into<String>) -> Self {
        Self {
            state: SkydiveState::Unknown,
            evidence: Vec::new(),
            reason: reason.into(),
            detail: StateDetail::default(),
        }
    }

    /// True when `Skydive.exe` is running without any on-screen window: it
    /// waits in the background, where its own launch shortcut brings it up.
    pub fn is_background_standby(&self) -> bool {
        self.state == SkydiveState::NotRunning && self.detail.process_present
    }

    /// True when no `Skydive.exe` process exists at all. Its launch shortcut
    /// does nothing then: nothing is there to receive it.
    pub fn is_process_absent(&self) -> bool {
        self.state == SkydiveState::NotRunning && !self.detail.process_present
    }

    /// True when this report classified [`SkydiveState::TaskRunning`] solely
    /// from a usable stop control while capture is not active, with no
    /// explicit task title or work label (`None` or `Some(TitleKind::Empty)`).
    ///
    /// During launch (`NotRunning` -> launch shortcut), Skydive can briefly
    /// render a composer or untitled pill stop control before WASAPI capture
    /// opens. Explicit running tasks carry [`TitleKind::OtherTask`] (redacted
    /// XAML label, known work status, non-voice title, or pill work indicator)
    /// and always return `false`.
    pub fn is_stop_only_task(&self) -> bool {
        self.state == SkydiveState::TaskRunning
            && self.detail.stop_via.is_some()
            && !self.detail.capture.is_active()
            && matches!(self.detail.task_title, None | Some(TitleKind::Empty))
    }
}

struct ReportBuilder {
    evidence: Vec<String>,
    detail: StateDetail,
}

impl ReportBuilder {
    fn finish(self, state: SkydiveState, reason: impl Into<String>) -> StateReport {
        StateReport {
            state,
            evidence: self.evidence,
            reason: reason.into(),
            detail: self.detail,
        }
    }

    fn unknown(self, reason: impl Into<String>) -> StateReport {
        self.finish(SkydiveState::Unknown, reason)
    }

    /// A voice session that is on and can be ended through `via`, decided by
    /// a rule that has not been recorded on a real machine.
    ///
    /// Not being able to stop a session that is on is the worse error: it
    /// leaves the microphone open. So wherever one unambiguous, usable stop
    /// element is shown together with a sign of a voice session, the state is
    /// `Listening` and a press may invoke exactly that element. The result
    /// is still confirmed by reading the UI again afterwards.
    fn voice_session(mut self, via: StopVia, why: impl Into<String>) -> StateReport {
        let why = why.into();
        self.detail.unverified_rule = true;
        self.detail.stop_via = Some(via);
        self.evidence.push(format!(
            "rule not yet confirmed on a real machine: {why}; it can be ended with the {} of the '{}' window",
            via.element().name(),
            via.window().title()
        ));
        self.finish(
            SkydiveState::Listening,
            format!(
                "{why}: a voice session is taken to be on, and the {} ends it (rule not yet confirmed on a real machine)",
                via.element().name()
            ),
        )
    }

    fn session_with_stop(
        mut self,
        via: StopVia,
        capture: CaptureState,
        why: impl Into<String>,
    ) -> StateReport {
        if capture.is_active() {
            return self.voice_session(via, why);
        }
        self.detail.unverified_rule = true;
        self.detail.stop_via = Some(via);
        self.finish(SkydiveState::TaskRunning, why)
    }
}

/// The one element of `wanted` kind in `window`, when it is unique.
fn unique(
    window: &UiWindowSnapshot,
    wanted: SkydiveElement,
) -> Result<(usize, &UiElementSnapshot), String> {
    let found = window.find(wanted);
    match found.len() {
        1 => Ok(found[0]),
        0 => Err(format!(
            "no visible {} in the '{}' window",
            wanted.name(),
            window.kind.title()
        )),
        count => Err(format!(
            "{count} visible {} elements in the '{}' window; refusing to guess",
            wanted.name(),
            window.kind.title()
        )),
    }
}

/// Classify a snapshot into a [`StateReport`].
///
/// Rules, in order. Anything not listed is [`SkydiveState::Unknown`].
///
/// 1. No `Skydive.exe` process → `NotRunning`.
/// 2. `Skydive.exe` is at a higher integrity level and no XAML element is
///    readable → `Unknown` with [`StateDetail::uipi_blocked`]. This comes
///    before everything else, so a blocked reader never claims `NotRunning`.
/// 3. Only auxiliary windows, no read error, capture not active →
///    `NotRunning` (background standby). With capture active → `Unknown`.
/// 4. Incomplete walk, a read error, more than one `"Skydive"` window or more
///    than one `"Skydive task"` window → `Unknown`.
/// 5. A task pill with a single usable `Stop` takes precedence. It must
///    have at most one visible `Title`:
///    * `Title` is `"Listening"`, the `"Skydive"` window shows no `Mic`, and
///      capture is active → `Listening` (the recorded layout);
///    * `Title` is `"Listening"` or another voice status, and either capture
///      is active or the title is one of [`VOICE_SESSION_TITLES`] /
///      `"Listening"` → `Listening`, flagged unverified: a voice session is
///      on and that `Stop` ends it;
///    * `Title` is some other, non voice-status text → `TaskRunning`
///      (**not yet observed on a real machine**, flagged in the detail);
///    * an empty title → `Listening` with active capture, or `TaskRunning`
///      otherwise. Both rules are flagged unverified;
///    * no `Title` and a visible redacted XAML label or a known work label
///      without a known automation ID → `TaskRunning`;
///    * no `Title` or work label → `Listening` with active capture, or
///      `TaskRunning` otherwise. Both rules are flagged unverified;
///    * anything else → `Unknown`.
/// 6. One usable composer `Stop` is used when the pill has no visible
///    `Stop` or there is no pill, even if the idle `Mic` is ready.
///    With no pill or composer `Stop`, a usable `Close` with its stop name,
///    or `Mic` with a stop name, is used if there is no ready idle `Mic`.
///    A composer stop yields `Listening` with active capture or
///    `TaskRunning` otherwise, flagged unverified.
/// 7. No `"Skydive task"` window. The `"Skydive"` window holds exactly one
///    usable `Mic` whose name is an idle name, and capture is not active →
///    `IdleNotListening`. With capture active → `Unknown`.
///
/// For every `Listening` report [`StateDetail::stop_via`] names the element
/// that ends the session. A state is never guessed in the direction of
/// starting something: `IdleNotListening` keeps its strict rule.
pub fn evaluate_snapshot(snapshot: &UiSnapshot) -> StateReport {
    let mains = snapshot.windows_of(WindowKind::Main);
    let tasks = snapshot.windows_of(WindowKind::Task);
    let mut builder = ReportBuilder {
        evidence: Vec::new(),
        detail: StateDetail {
            process_present: snapshot.process_present,
            uipi_blocked: snapshot.uipi_blocked(),
            capture: snapshot.capture,
            wasapi_capture_active: snapshot.capture.active(),
            has_task_window: !tasks.is_empty(),
            task_title: None,
            xaml_elements: snapshot.xaml_element_count(),
            unverified_rule: false,
            stop_via: None,
            integrity: snapshot.integrity,
        },
    };

    if !snapshot.process_present {
        builder
            .evidence
            .push(format!("{SKYDIVE_PROCESS_NAME} process not found"));
        return builder.finish(
            SkydiveState::NotRunning,
            format!("{SKYDIVE_PROCESS_NAME} is not running"),
        );
    }

    builder
        .evidence
        .push(format!("capture session: {}", snapshot.capture));
    builder.evidence.push(format!(
        "windows read: {} '{}', {} '{}'; {} XAML element(s)",
        mains.len(),
        MAIN_WINDOW_TITLE,
        tasks.len(),
        TASK_WINDOW_TITLE,
        builder.detail.xaml_elements
    ));
    for error in &snapshot.errors {
        builder.evidence.push(format!("uia error: {error}"));
    }

    if builder.detail.uipi_blocked {
        let own = snapshot.integrity.own_rid.map_or("unknown", integrity_name);
        let target = snapshot
            .integrity
            .target_rid
            .map_or("unknown", integrity_name);
        builder
            .evidence
            .push(format!("integrity: {}", snapshot.integrity));
        return builder.unknown(format!(
            "{SKYDIVE_PROCESS_NAME} runs at {target} integrity and this process at {own}: Windows hides its UI from lower-integrity processes (UIPI), so its state cannot be read here; the capture session is {}",
            snapshot.capture
        ));
    }

    if snapshot.background_standby() {
        builder.evidence.push(format!(
            "auxiliary Skydive window(s) skipped: {}",
            snapshot.auxiliary_windows_skipped
        ));
        if snapshot.capture.is_active() {
            return builder.unknown(
                "Skydive.exe shows no on-screen window but its capture session is active; the two signals contradict each other",
            );
        }
        return builder.finish(
            SkydiveState::NotRunning,
            "Skydive.exe is in background standby: no on-screen Skydive window",
        );
    }

    if !snapshot.complete || !snapshot.errors.is_empty() || snapshot.windows.is_empty() {
        return builder.unknown(format!(
            "{SKYDIVE_PROCESS_NAME} is running but its UI could not be read completely ({} recognised window(s) read, {} unrecognised, {} error(s))",
            snapshot.windows_inspected(),
            snapshot.unrecognised_windows,
            snapshot.errors.len()
        ));
    }
    if mains.len() > 1 || tasks.len() > 1 {
        return builder.unknown(format!(
            "ambiguous: {} '{}' windows and {} '{}' windows are visible",
            mains.len(),
            MAIN_WINDOW_TITLE,
            tasks.len(),
            TASK_WINDOW_TITLE
        ));
    }

    let main_mics = mains
        .first()
        .map(|(_, window)| window.find(SkydiveElement::Mic))
        .unwrap_or_default();

    let mut pill_indicates_task = false;
    let pill_stop = match tasks.first() {
        Some((_, task)) => match task.find(SkydiveElement::Stop).as_slice() {
            [(_, stop)] if stop.invoke_ready() => Some((*task, *stop)),
            [] => {
                match task.find(SkydiveElement::Title).as_slice() {
                    [(_, title)] => {
                        let kind = title.title_kind();
                        let session_title = title.name_kind == NameKind::Known
                            && VOICE_SESSION_TITLES.contains(&title.name.as_str());
                        match kind {
                            TitleKind::OtherTask => pill_indicates_task = true,
                            TitleKind::VoiceStatus
                                if !session_title && !snapshot.capture.is_active() =>
                            {
                                return builder.unknown(
                                    "the task pill shows a non-session voice status without a Stop button",
                                );
                            }
                            _ => (),
                        }
                    }
                    [] => {
                        let mut labels = task.elements.iter().filter(|element| {
                            element.visible_in_tree()
                                && element.is_xaml()
                                && element.known_element().is_none()
                        });
                        if labels.any(|element| {
                            element.name_kind == NameKind::Redacted
                                || (element.name_kind == NameKind::Known
                                    && element.name == PILL_WORK_LABEL)
                        }) {
                            pill_indicates_task = true;
                        }
                    }
                    many => {
                        return builder.unknown(format!(
                            "{} visible pill title elements in the '{TASK_WINDOW_TITLE}' window; refusing to guess",
                            many.len()
                        ));
                    }
                }
                None
            }
            _ => return builder.unknown("the task pill Stop button is ambiguous or unusable"),
        },
        None => None,
    };
    if let Some((task, stop)) = pill_stop {
        builder
            .evidence
            .push(format!("task window Stop button: {}", stop.describe()));
        let titles = task.find(SkydiveElement::Title);
        let (title, session_title) = match titles.as_slice() {
            [(_, title)] => (
                title.title_kind(),
                title.name_kind == NameKind::Known
                    && VOICE_SESSION_TITLES.contains(&title.name.as_str()),
            ),
            [] => {
                let mut labels = task.elements.iter().filter(|element| {
                    element.visible_in_tree()
                        && element.is_xaml()
                        && element.known_element().is_none()
                });
                let has_known_work_label = labels.clone().any(|element| {
                    element.name_kind == NameKind::Known && element.name == PILL_WORK_LABEL
                });
                let has_redacted_label =
                    labels.any(|element| element.name_kind == NameKind::Redacted);
                if has_redacted_label {
                    builder.detail.task_title = Some(TitleKind::OtherTask);
                    builder.detail.stop_via = Some(StopVia::PillStop);
                    return builder.finish(
                        SkydiveState::TaskRunning,
                        "the task pill shows a Stop button and a redacted XAML label without a Title element",
                    );
                }
                if has_known_work_label {
                    builder.detail.task_title = Some(TitleKind::OtherTask);
                    builder.detail.stop_via = Some(StopVia::PillStop);
                    builder.detail.unverified_rule = true;
                    return builder.finish(
                        SkydiveState::TaskRunning,
                        "the task pill shows a Stop button and a known work status without a Title element",
                    );
                }
                return builder.session_with_stop(
                    StopVia::PillStop,
                    snapshot.capture,
                    "the task pill shows a usable Stop button before its title appears",
                );
            }
            many => {
                return builder.unknown(format!(
                    "{} visible pill title elements in the '{TASK_WINDOW_TITLE}' window; refusing to guess",
                    many.len()
                ));
            }
        };
        builder.detail.task_title = Some(title);
        builder
            .evidence
            .push(format!("task window title kind: {title}"));
        return match title {
            TitleKind::Listening => {
                if !main_mics.is_empty() {
                    return builder.voice_session(
                        StopVia::PillStop,
                        "the pill says 'Listening' with a Stop button while the Mic button is still shown",
                    );
                }
                if !snapshot.capture.is_active() {
                    return builder.voice_session(
                        StopVia::PillStop,
                        format!(
                            "the pill says 'Listening' with a Stop button while the capture session is {}",
                            snapshot.capture
                        ),
                    );
                }
                builder.detail.stop_via = Some(StopVia::PillStop);
                builder.finish(
                    SkydiveState::Listening,
                    "the task pill shows 'Listening' with a Stop button and Skydive.exe has the microphone open",
                )
            }
            TitleKind::OtherTask => {
                builder.detail.unverified_rule = true;
                builder.detail.stop_via = Some(StopVia::PillStop);
                builder.evidence.push(
                    "rule not yet confirmed on a real machine: a pill with a Stop button and a non-voice title is taken to be a running task"
                        .to_string(),
                );
                builder.finish(
                    SkydiveState::TaskRunning,
                    "the task pill shows a Stop button and a title that is not a voice status: a Skydive task is taken to be running (rule not yet confirmed on a real machine)",
                )
            }
            TitleKind::VoiceStatus if session_title || snapshot.capture.is_active() => builder
                .voice_session(
                    StopVia::PillStop,
                    format!(
                        "the task pill shows a voice status other than 'Listening' with a Stop button (capture session {})",
                        snapshot.capture
                    ),
                ),
            TitleKind::VoiceStatus => builder.unknown(
                "the task pill shows a voice status that is not a voice session and the capture session is not active; nothing is assumed",
            ),
            TitleKind::Empty => builder.session_with_stop(
                StopVia::PillStop,
                snapshot.capture,
                "the task pill shows a usable Stop button with an empty title",
            ),
        };
    }

    let Some((_, main)) = mains.first() else {
        if !tasks.is_empty() {
            return builder.unknown("the task pill does not show a Stop button yet");
        }
        return builder.unknown(format!(
            "no '{MAIN_WINDOW_TITLE}' or '{TASK_WINDOW_TITLE}' window was recognised"
        ));
    };
    match main.find(SkydiveElement::Stop).as_slice() {
        // The composer window is also where anything else Skydive shows in
        // a window titled "Skydive" would be read. An element that only
        // shares the `Stop` id is not taken to be the stop control: it must
        // also carry one of the fixed stop names.
        [(_, stop)] if stop.invoke_ready() && !is_composer_stop_name(stop) => {
            builder
                .evidence
                .push(format!("composer Stop button: {}", stop.describe()));
            return builder.unknown(
                "the composer shows a Stop element that does not carry a known stop name; nothing is assumed",
            );
        }
        [(_, stop)] if stop.invoke_ready() => {
            builder
                .evidence
                .push(format!("composer Stop button: {}", stop.describe()));
            if pill_indicates_task {
                builder.detail.task_title = Some(TitleKind::OtherTask);
                builder.detail.stop_via = Some(StopVia::ComposerStop);
                builder.detail.unverified_rule = true;
                return builder.finish(
                    SkydiveState::TaskRunning,
                    "the task pill indicates a running task before its Stop appears, and the composer shows one usable Stop button",
                );
            }
            return builder.session_with_stop(
                StopVia::ComposerStop,
                snapshot.capture,
                "the composer shows one usable Stop button",
            );
        }
        [] => (),
        _ => return builder.unknown("the composer Stop button is ambiguous or unusable"),
    }
    if !tasks.is_empty() {
        return builder.unknown("neither the task pill nor the composer shows a Stop button yet");
    }
    let is_idle_mic = |mic: &UiElementSnapshot| {
        mic.name_kind == NameKind::Known && MIC_IDLE_NAMES.contains(&mic.name.as_str())
    };
    let idle_mic_ready = main_mics
        .iter()
        .any(|(_, mic)| is_idle_mic(mic) && mic.invoke_ready());
    if !idle_mic_ready {
        match main.find(SkydiveElement::Close).as_slice() {
            [(_, close)]
                if close.name_kind == NameKind::Known && close.name == COMPOSER_CLOSE_NAME =>
            {
                if !close.invoke_ready() {
                    return builder.unknown("the composer Close button is not ready");
                }
                return builder.session_with_stop(
                    StopVia::ComposerClose,
                    snapshot.capture,
                    "the composer shows one usable 'Stop and hide composer' button",
                );
            }
            [_, _, ..] => return builder.unknown("the composer Close button is ambiguous"),
            _ => (),
        }
    }
    let mic = match unique(main, SkydiveElement::Mic) {
        Ok((_, mic)) => mic,
        Err(why) => return builder.unknown(why),
    };
    builder
        .evidence
        .push(format!("Mic button: {}", mic.describe()));
    if !mic.invoke_ready() {
        return builder.unknown("the Mic button is not confirmed enabled and invokable");
    }
    if !is_idle_mic(mic) {
        let stop_name =
            mic.name_kind == NameKind::Known && MIC_STOP_NAMES.contains(&mic.name.as_str());
        if stop_name {
            // "Stop Voice" / "Cancel voice connection" explicitly name a voice
            // session (including while connecting before WASAPI capture opens),
            // never a computer-use task.
            if matches!(mic.name.as_str(), "Stop Voice" | "Cancel voice connection") {
                return builder.voice_session(
                    StopVia::ComposerMic,
                    format!("the Mic button is named '{}'", mic.name),
                );
            }
            return builder.session_with_stop(
                StopVia::ComposerMic,
                snapshot.capture,
                format!("the Mic button is named '{}'", mic.name),
            );
        }
        return builder.unknown(format!(
            "the Mic button does not carry its idle name ({}; capture session {}); Skydive is in a voice state that is not handled",
            match mic.name_kind {
                NameKind::Known => format!("it is named '{}'", mic.name),
                NameKind::Redacted => "its name is not a known interface string".to_string(),
                NameKind::Empty => "it has no name".to_string(),
            },
            snapshot.capture
        ));
    }
    if snapshot.capture.is_active() {
        return builder.unknown(
            "the Mic button looks idle but the capture session is active; the two signals disagree",
        );
    }
    builder.finish(
        SkydiveState::IdleNotListening,
        "the Mic button is shown with its idle name, there is no task pill, and the capture session is not active",
    )
}

/// An element activation a backend may perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InvokeAction {
    /// Invoke `Mic` in the `"Skydive"` window. Only from `IdleNotListening`.
    StartListening,
    /// End the voice session. Only from `Listening`: invokes `Stop` in the
    /// `"Skydive task"` window, or in the composer whatever
    /// [`StateDetail::stop_via`] names.
    StopListening,
    /// Invoke the task pill's `Stop` or the stop target selected for a
    /// running task in the composer.
    StopTask,
    /// Stop at the same composer button across a capture-state transition.
    /// Only used for a smart single press that already identified that stop.
    StopComposer,
}

impl InvokeAction {
    /// The element this action activates.
    pub const fn element(self) -> SkydiveElement {
        match self {
            Self::StartListening => SkydiveElement::Mic,
            Self::StopListening | Self::StopTask | Self::StopComposer => SkydiveElement::Stop,
        }
    }

    /// The window the element must be in.
    pub const fn window(self) -> WindowKind {
        match self {
            Self::StartListening | Self::StopComposer => WindowKind::Main,
            Self::StopListening | Self::StopTask => WindowKind::Task,
        }
    }

    /// Short name for messages.
    pub const fn label(self) -> &'static str {
        match self {
            Self::StartListening => "start listening",
            Self::StopListening => "stop listening",
            Self::StopTask => "stop task",
            Self::StopComposer => "stop at the composer button",
        }
    }
}

/// Which element of which window to invoke, as indices into the snapshot the
/// plan was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvokePlan {
    /// The action being carried out.
    pub action: InvokeAction,
    /// Index into [`UiSnapshot::windows`].
    pub window_index: usize,
    /// Index into that window's [`UiWindowSnapshot::elements`].
    pub element_index: usize,
    /// Which element that is.
    pub element: SkydiveElement,
}

/// Decide, from one snapshot, exactly which element `action` may invoke.
///
/// This is the whole precondition check, kept pure so it can be tested
/// without a UI. A backend must build the snapshot and the live element
/// handles in **one** walk, call this, and invoke the handle at the returned
/// indices; it must not search again.
///
/// * `StartListening` requires the snapshot to classify as
///   `IdleNotListening`;
/// * `StopListening` requires `Listening` and invokes the element named by
///   [`StateDetail::stop_via`] (the pill's `Stop`, or in the composer its
///   `Stop` or its `Mic` while that is named as a stop);
/// * `StopTask` requires a complete, unblocked snapshot with one usable task
///   pill `Stop`, or a composer stop selected for `TaskRunning`.
pub fn plan_invoke(snapshot: &UiSnapshot, action: InvokeAction) -> Result<InvokePlan, UiError> {
    if !snapshot.process_present {
        return Err(UiError::NotRunning);
    }
    let report = evaluate_snapshot(snapshot);
    if report.detail.uipi_blocked {
        return Err(UiError::Blocked(report.reason));
    }
    if snapshot.integrity.different_user() {
        return Err(UiError::Blocked(format!(
            "{SKYDIVE_PROCESS_NAME} runs as a different user than this process"
        )));
    }
    let refuse = |why: String| UiError::PreconditionFailed { action, why };
    // The classifier can select a stop control in another window.
    let mut target = (action.window(), action.element());
    match action {
        InvokeAction::StartListening => {
            if report.state != SkydiveState::IdleNotListening {
                return Err(refuse(format!(
                    "the observed state is {} ({})",
                    report.state, report.reason
                )));
            }
        }
        InvokeAction::StopListening => {
            if report.state != SkydiveState::Listening {
                return Err(refuse(format!(
                    "the observed state is {} ({})",
                    report.state, report.reason
                )));
            }
            let Some(via) = report.detail.stop_via else {
                return Err(refuse(
                    "no element that ends the voice session was identified".to_string(),
                ));
            };
            target = (via.window(), via.element());
        }
        InvokeAction::StopTask => {
            if !snapshot.complete || !snapshot.errors.is_empty() {
                return Err(refuse(
                    "the Skydive UI could not be read completely".to_string(),
                ));
            }
            if report.state == SkydiveState::TaskRunning {
                if let Some(via) = report.detail.stop_via {
                    target = (via.window(), via.element());
                }
            }
        }
        InvokeAction::StopComposer => {
            if report.detail.stop_via != Some(StopVia::ComposerStop) {
                return Err(refuse(
                    "the same composer Stop is no longer available".to_string(),
                ));
            }
        }
    }
    let (target_window, target_element) = target;
    let windows = snapshot.windows_of(target_window);
    let (window_index, window) = match windows.as_slice() {
        [only] => *only,
        [] => {
            return Err(UiError::ElementMissing {
                element: target_element,
                why: format!("no visible '{}' window", target_window.title()),
            })
        }
        many => {
            return Err(UiError::ElementAmbiguous {
                element: target_element,
                matches: many.len(),
            })
        }
    };
    let found = window.find(target_element);
    let (element_index, element) = match found.as_slice() {
        [only] => *only,
        [] => {
            return Err(UiError::ElementMissing {
                element: target_element,
                why: format!("not present in the '{}' window", window.kind.title()),
            })
        }
        many => {
            return Err(UiError::ElementAmbiguous {
                element: target_element,
                matches: many.len(),
            })
        }
    };
    if !element.invoke_ready() {
        return Err(UiError::NotInvokable {
            element: target_element,
            why: element.describe(),
        });
    }
    Ok(InvokePlan {
        action,
        window_index,
        element_index,
        element: target_element,
    })
}

/// Error returned by a [`SkydiveUiBackend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiError {
    /// COM or UI Automation could not be initialized.
    AutomationUnavailable(String),
    /// `Skydive.exe` is not running.
    NotRunning,
    /// The Skydive UI is out of reach for this process (integrity barrier or
    /// a different user). Nothing was looked up or invoked.
    Blocked(String),
    /// The state required for the action was not observed immediately before
    /// invoking. Nothing was invoked.
    PreconditionFailed {
        /// Action that was refused.
        action: InvokeAction,
        /// What was observed instead.
        why: String,
    },
    /// The expected element was not found.
    ElementMissing {
        /// Element that was expected.
        element: SkydiveElement,
        /// Why the element was not usable.
        why: String,
    },
    /// More than one element matched; refusing to guess.
    ElementAmbiguous {
        /// Element that was searched for.
        element: SkydiveElement,
        /// Number of matching elements.
        matches: usize,
    },
    /// The element exists but is not enabled, visible and invokable.
    NotInvokable {
        /// Element that was found.
        element: SkydiveElement,
        /// Why it could not be invoked.
        why: String,
    },
    /// A UI Automation call failed.
    Automation(String),
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AutomationUnavailable(detail) => {
                write!(f, "UI Automation unavailable: {detail}")
            }
            Self::NotRunning => write!(f, "{SKYDIVE_PROCESS_NAME} is not running"),
            Self::Blocked(detail) => write!(f, "Skydive UI is out of reach: {detail}"),
            Self::PreconditionFailed { action, why } => {
                write!(f, "refused to {}: {why}", action.label())
            }
            Self::ElementMissing { element, why } => {
                write!(f, "{} not found: {why}", element.name())
            }
            Self::ElementAmbiguous { element, matches } => write!(
                f,
                "{} is ambiguous: {matches} matches; refusing to guess",
                element.name()
            ),
            Self::NotInvokable { element, why } => {
                write!(f, "{} is not invokable: {why}", element.name())
            }
            Self::Automation(detail) => write!(f, "UI Automation call failed: {detail}"),
        }
    }
}

impl std::error::Error for UiError {}

/// Testable abstraction over the Skydive UI.
///
/// Implementations must only read or invoke UI elements of Skydive itself.
/// Action methods must re-read the UI, check the action's
/// precondition with [`plan_invoke`] and activate exactly the planned element
/// (never a guessed click or a synthetic key press).
pub trait SkydiveUiBackend {
    /// Read the current Skydive UI snapshot. Must never send input.
    ///
    /// This may call into the UI thread of `Skydive.exe`; do not call it on
    /// a timer. See [`LightSignal`].
    fn snapshot(&self) -> Result<UiSnapshot, UiError>;

    /// The cheap local facts a caller may poll instead of
    /// [`SkydiveUiBackend::snapshot`]. An implementation must not call into
    /// `Skydive.exe` here.
    ///
    /// `None` (the default) means the backend has no such signal; a caller
    /// then has nothing but `snapshot` to poll.
    fn light_signal(&self) -> Option<LightSignal> {
        None
    }

    /// Invoke `Mic` in the `"Skydive"` window (start listening).
    fn start_listening(&self) -> Result<(), UiError>;

    /// Invoke `Stop` in the `"Skydive task"` window while it shows
    /// `"Listening"` (stop listening).
    fn stop_listening(&self) -> Result<(), UiError>;

    /// Invoke `Stop` in the `"Skydive task"` window (stop the running task).
    fn stop_task(&self) -> Result<(), UiError>;

    /// Invoke only the still-usable composer Stop, regardless of capture.
    fn stop_composer(&self) -> Result<(), UiError>;
}

/// Snapshots recorded from a real machine, for tests and mock backends.
///
/// Every element goes through [`UiElementSnapshot::from_raw`], exactly like
/// elements read from the live UI.
pub mod fixtures {
    use super::{
        RawElement, UiElementSnapshot, UiSnapshot, UiWindowSnapshot, WindowKind,
        SKYDIVE_UI_WINDOW_CLASS,
    };
    use crate::capture::CaptureState;
    use crate::integrity::{IntegrityInfo, INTEGRITY_HIGH, INTEGRITY_MEDIUM};

    const CONTROL_TYPE_BUTTON: i32 = 50000;
    const CONTROL_TYPE_TEXT: i32 = 50020;
    const CONTROL_TYPE_WINDOW: i32 = 50032;
    const CONTROL_TYPE_PANE: i32 = 50033;

    /// Process id used by the fixtures.
    pub const FIXTURE_PROCESS_ID: u32 = 48060;

    fn shell(name: &str, class_name: &str, control_type: i32) -> UiElementSnapshot {
        UiElementSnapshot::from_raw(RawElement {
            name: name.to_string(),
            class_name: class_name.to_string(),
            framework_id: "Win32".to_string(),
            control_type,
            is_enabled: Some(true),
            is_offscreen: Some(false),
            is_invokable: Some(false),
            ..RawElement::default()
        })
    }

    /// The window element every client sees, whatever its integrity level.
    fn window_shell(kind: WindowKind) -> UiElementSnapshot {
        shell(kind.title(), SKYDIVE_UI_WINDOW_CLASS, CONTROL_TYPE_WINDOW)
    }

    /// Window, site bridge and XAML root, as an elevated reader sees them.
    fn xaml_host(kind: WindowKind) -> Vec<UiElementSnapshot> {
        vec![
            window_shell(kind),
            shell(
                "",
                "Microsoft.UI.Content.DesktopChildSiteBridge",
                CONTROL_TYPE_PANE,
            ),
            UiElementSnapshot::from_raw(RawElement {
                class_name: "InputSiteWindowClass".to_string(),
                framework_id: "XAML".to_string(),
                control_type: CONTROL_TYPE_PANE,
                is_enabled: Some(true),
                is_offscreen: Some(false),
                is_invokable: Some(false),
                ..RawElement::default()
            }),
        ]
    }

    /// A visible, enabled, invokable XAML button.
    pub fn button(automation_id: &str, name: &str) -> UiElementSnapshot {
        UiElementSnapshot::from_raw(RawElement {
            name: name.to_string(),
            automation_id: automation_id.to_string(),
            class_name: "Button".to_string(),
            framework_id: "XAML".to_string(),
            control_type: CONTROL_TYPE_BUTTON,
            is_enabled: Some(true),
            is_offscreen: Some(false),
            is_invokable: Some(true),
        })
    }

    /// A visible XAML text element. `text` is filtered like live text.
    pub fn text(automation_id: &str, text: &str) -> UiElementSnapshot {
        UiElementSnapshot::from_raw(RawElement {
            name: text.to_string(),
            automation_id: automation_id.to_string(),
            class_name: "TextBlock".to_string(),
            framework_id: "XAML".to_string(),
            control_type: CONTROL_TYPE_TEXT,
            is_enabled: Some(true),
            is_offscreen: Some(false),
            is_invokable: Some(false),
        })
    }

    fn running(windows: Vec<UiWindowSnapshot>, capture: CaptureState, own_rid: u32) -> UiSnapshot {
        UiSnapshot {
            process_present: true,
            process_ids: vec![FIXTURE_PROCESS_ID],
            windows,
            unrecognised_windows: 1,
            auxiliary_windows_skipped: 1,
            complete: true,
            errors: Vec::new(),
            capture,
            integrity: IntegrityInfo {
                own_rid: Some(own_rid),
                target_rid: Some(INTEGRITY_HIGH),
                target_ui_access: Some(true),
                same_user: Some(true),
            },
        }
    }

    fn main_window(extra: Vec<UiElementSnapshot>) -> UiWindowSnapshot {
        let mut elements = xaml_host(WindowKind::Main);
        elements.extend(extra);
        UiWindowSnapshot {
            kind: WindowKind::Main,
            elements,
        }
    }

    fn task_window(extra: Vec<UiElementSnapshot>) -> UiWindowSnapshot {
        let mut elements = xaml_host(WindowKind::Task);
        elements.extend(extra);
        UiWindowSnapshot {
            kind: WindowKind::Task,
            elements,
        }
    }

    /// Idle, read elevated. From the team lead's excerpt of the elevated
    /// capture taken while Skydive was idle (the capture file itself was
    /// overwritten before it could be re-read): the `"Skydive"` window holds
    /// `Rest` ("Control computer") and `Mic` ("Speak to Skydive"), there is
    /// no task window, and the capture session is inactive.
    pub fn idle() -> UiSnapshot {
        running(
            vec![main_window(vec![
                button("Rest", "Control computer"),
                button("Mic", "Speak to Skydive"),
            ])],
            CaptureState::Inactive,
            INTEGRITY_HIGH,
        )
    }

    /// Listening, read elevated (`e1-elevated.txt`, control view): the
    /// `"Skydive"` window holds only `Orb`; a `"Skydive task"` window holds
    /// `Expand`, `Stop` ("Stop Skydive") and `Title` ("Listening"); the
    /// capture session is active.
    pub fn listening() -> UiSnapshot {
        running(
            vec![
                main_window(vec![button("Orb", "Expand voice input")]),
                task_window(vec![
                    button("Expand", "Expand voice input"),
                    button("Stop", "Stop Skydive"),
                    text("Title", "Listening"),
                ]),
            ],
            CaptureState::Active,
            INTEGRITY_HIGH,
        )
    }

    /// A voice session shown in the composer itself, with no pill. **Not
    /// recorded**: reconstructed from an app log of 2026-12-27 in which, after
    /// `Mic` was invoked, the `"Skydive"` window kept a `Mic` button that no
    /// longer carried its idle name and there was no task window. The name
    /// the button really had was not logged; `mic_name` stands for it.
    pub fn composer_voice(mic_name: &str, capture: CaptureState) -> UiSnapshot {
        running(
            vec![main_window(vec![
                button("Rest", "Control computer"),
                button("Mic", mic_name),
            ])],
            capture,
            INTEGRITY_HIGH,
        )
    }

    /// Model the reported work-start composer before the task pill appears.
    pub fn composer_work_starting() -> UiSnapshot {
        running(
            vec![main_window(vec![
                text("", "Talk or type"),
                button("Mic", "Speak to Skydive"),
                button("Stop", "Stop Skydive"),
            ])],
            CaptureState::Inactive,
            INTEGRITY_HIGH,
        )
    }

    /// A running task. **Not recorded**: the listening layout with a pill
    /// title that is not a voice status. `title` stands for the user's task
    /// title and is dropped by the same filter as live text.
    pub fn task_running(title: &str) -> UiSnapshot {
        running(
            vec![
                main_window(vec![button("Orb", "Expand voice input")]),
                task_window(vec![
                    button("Expand", "Expand voice input"),
                    button("Stop", "Stop Skydive"),
                    text("Title", title),
                ]),
            ],
            CaptureState::Inactive,
            INTEGRITY_HIGH,
        )
    }

    /// Recreate the work pill observed by the elevated reader on 2026-12-29.
    /// Its visible label has no recognised AutomationId, so the snapshot
    /// retains only the redaction marker.
    pub fn task_running_without_title(task_label: &str) -> UiSnapshot {
        running(
            vec![
                main_window(vec![button("Orb", "Expand voice input")]),
                task_window(vec![
                    button("Expand", "Expand voice input"),
                    button("Stop", "Stop Skydive"),
                    text("", task_label),
                ]),
            ],
            CaptureState::Active,
            INTEGRITY_HIGH,
        )
    }

    /// What a medium-integrity reader gets (`e1-medium.txt`,
    /// `e1-listening-med.txt`): each window is one bare Win32 element, no
    /// XAML element at all; the capture session is still readable.
    pub fn blocked_by_integrity(task_window_visible: bool, capture: CaptureState) -> UiSnapshot {
        let mut windows = vec![UiWindowSnapshot {
            kind: WindowKind::Main,
            elements: vec![window_shell(WindowKind::Main)],
        }];
        if task_window_visible {
            windows.push(UiWindowSnapshot {
                kind: WindowKind::Task,
                elements: vec![window_shell(WindowKind::Task)],
            });
        }
        running(windows, capture, INTEGRITY_MEDIUM)
    }

    /// What the Windows reader returns from behind the integrity barrier: UI
    /// Automation is not attempted, so each visible window is recorded
    /// without any element; the capture session is still readable.
    pub fn blocked_without_uia(task_window_visible: bool, capture: CaptureState) -> UiSnapshot {
        let mut snapshot = blocked_by_integrity(task_window_visible, capture);
        for window in &mut snapshot.windows {
            window.elements.clear();
        }
        snapshot
    }

    /// `Skydive.exe` in the background: only auxiliary windows are visible.
    pub fn standby() -> UiSnapshot {
        UiSnapshot {
            process_present: true,
            process_ids: vec![FIXTURE_PROCESS_ID],
            auxiliary_windows_skipped: 1,
            complete: true,
            capture: CaptureState::Inactive,
            integrity: IntegrityInfo {
                own_rid: Some(INTEGRITY_HIGH),
                target_rid: Some(INTEGRITY_HIGH),
                target_ui_access: Some(true),
                same_user: Some(true),
            },
            ..UiSnapshot::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Windows UI Automation implementation
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod windows_impl {
    use std::mem::size_of;

    use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::Accessibility::{
        AutomationElementMode, AutomationElementMode_Full, AutomationElementMode_None,
        CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
        IUIAutomationElement, IUIAutomationInvokePattern, TreeScope_Element, TreeScope_Subtree,
        UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId,
        UIA_FrameworkIdPropertyId, UIA_InvokePatternId, UIA_IsControlElementPropertyId,
        UIA_IsEnabledPropertyId, UIA_IsInvokePatternAvailablePropertyId, UIA_IsOffscreenPropertyId,
        UIA_NamePropertyId, UIA_PROPERTY_ID,
    };
    use windows::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
        IsIconic, IsWindowVisible,
    };

    use super::{
        classify_window, is_auxiliary_window, kept_elements, plan_invoke, InvokeAction,
        LightSignal, RawElement, SkydiveUiBackend, UiElementSnapshot, UiError, UiSnapshot,
        UiWindowSnapshot, WindowKind, SKYDIVE_PROCESS_NAME,
    };
    use crate::capture::CaptureReader;
    use crate::integrity::{uia_out_of_reach, IntegrityCache};

    /// Every property a [`UiElementSnapshot`] is built from. They are fetched
    /// for a whole window in one cross-process call.
    const CACHED_PROPERTIES: [UIA_PROPERTY_ID; 8] = [
        UIA_NamePropertyId,
        UIA_AutomationIdPropertyId,
        UIA_ClassNamePropertyId,
        UIA_FrameworkIdPropertyId,
        UIA_ControlTypePropertyId,
        UIA_IsEnabledPropertyId,
        UIA_IsOffscreenPropertyId,
        UIA_IsInvokePatternAvailablePropertyId,
    ];

    /// Makes the calling thread Per-Monitor-V2 DPI aware until it is dropped,
    /// then puts back what the thread had before.
    ///
    /// Every read and every invoke runs inside one of these. In a thread that
    /// is not per-monitor DPI aware, Windows converts window coordinates for
    /// it, and UI Automation asks for that conversion whenever it steps from a
    /// top-level window to its children (`win32u!NtUserTransformRect`). On the
    /// machine this was measured on, each such step then waited about 4 s
    /// inside the window manager, whatever window was read, and while it
    /// waited the windows of every other process answered about 40 times
    /// slower. Per-monitor aware, the same step takes a few milliseconds.
    /// `smb-skydive-helper.exe` has no DPI manifest, so without this every
    /// read it serves would stall like that.
    ///
    /// It also makes the window coordinates used to recognise parked
    /// (minimized) windows the real ones instead of scaled ones.
    struct PerMonitorDpiScope(Option<DPI_AWARENESS_CONTEXT>);

    impl PerMonitorDpiScope {
        fn enter() -> Self {
            // SAFETY: changes the DPI awareness of the calling thread only.
            let previous =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            // Zero: not supported on this Windows; nothing was changed.
            Self((previous.0 != 0).then_some(previous))
        }
    }

    impl Drop for PerMonitorDpiScope {
        fn drop(&mut self) {
            if let Some(previous) = self.0.take() {
                // SAFETY: restores the value this thread had before `enter`.
                unsafe {
                    SetThreadDpiAwarenessContext(previous);
                }
            }
        }
    }

    /// The UI Automation client and the requests it reads with.
    struct UiaClient {
        automation: IUIAutomation,
        /// Elements of the control view (what the classifier was recorded on).
        control_view: IUIAutomationCondition,
        /// Properties only: the returned elements hold no reference to the
        /// live UI, so nothing stays allocated in `Skydive.exe` after a read.
        read_request: IUIAutomationCacheRequest,
        /// Properties plus a live reference, for the one element that is
        /// invoked right after the read.
        invoke_request: IUIAutomationCacheRequest,
    }

    impl UiaClient {
        unsafe fn create() -> Result<Self, String> {
            // The UI Automation client finishes setting itself up during the
            // first call made on it. Two clients doing that at the same
            // moment in one process fail with E_FAIL (seen with parallel
            // threads), so creation is done by one thread at a time.
            static CREATING: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one_at_a_time = CREATING
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                    .map_err(|error| format!("CUIAutomation: {error}"))?;
            // The control view, stated as a property condition of its own:
            // an element is in it when `IsControlElement` is true.
            let control_view = automation
                .CreatePropertyCondition(
                    UIA_IsControlElementPropertyId,
                    &windows::core::VARIANT::from(true),
                )
                .map_err(|error| format!("CreatePropertyCondition: {error}"))?;
            let read_request = cache_request(&automation, AutomationElementMode_None)?;
            let invoke_request = cache_request(&automation, AutomationElementMode_Full)?;
            Ok(Self {
                automation,
                control_view,
                read_request,
                invoke_request,
            })
        }
    }

    unsafe fn cache_request(
        automation: &IUIAutomation,
        mode: AutomationElementMode,
    ) -> Result<IUIAutomationCacheRequest, String> {
        let request = automation
            .CreateCacheRequest()
            .map_err(|error| format!("CreateCacheRequest: {error}"))?;
        for property in CACHED_PROPERTIES {
            request
                .AddProperty(property)
                .map_err(|error| format!("AddProperty({}): {error}", property.0))?;
        }
        // Each found element caches its own properties only; the search
        // itself covers the subtree.
        request
            .SetTreeScope(TreeScope_Element)
            .map_err(|error| format!("SetTreeScope: {error}"))?;
        request
            .SetAutomationElementMode(mode)
            .map_err(|error| format!("SetAutomationElementMode: {error}"))?;
        Ok(request)
    }

    /// Real Windows UI Automation backend that targets only the recognised
    /// top-level windows owned by `Skydive.exe` processes.
    ///
    /// The instance must be created and used on the same thread (COM
    /// apartment affinity). Reading uses element properties only: no pattern
    /// object is requested, nothing is focused, no input is sent. The only
    /// mutation is `IUIAutomationInvokePattern::Invoke` on the one element
    /// [`plan_invoke`] selected from the read made immediately before.
    ///
    /// # Cost of a read
    ///
    /// * The process list, the window list, the capture session and the
    ///   integrity levels are local reads that never reach the UI thread of
    ///   `Skydive.exe` ([`SkydiveUiBackend::light_signal`] is exactly these).
    /// * When `Skydive.exe` is out of reach behind the integrity barrier, UI
    ///   Automation is not attempted at all.
    /// * Otherwise each recognised window costs two cross-process calls:
    ///   `ElementFromHandle` and one `FindAllBuildCache` that returns every
    ///   control-view element with all its properties.
    /// * All of it runs with the calling thread per-monitor DPI aware
    ///   (`PerMonitorDpiScope`), whatever the process itself declares.
    pub struct WindowsSkydiveUia {
        // `Option` so that Drop releases the interface pointers before COM is
        // uninitialized on this thread.
        client: Option<UiaClient>,
        capture: CaptureReader,
        integrity: IntegrityCache,
        did_init_com: bool,
    }

    /// Why the UI is read.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ReadPurpose {
        /// Facts only; no reference to a live element is kept.
        Snapshot,
        /// Facts plus the live elements, to invoke one of them.
        Invoke,
    }

    /// One read of the UI: the filtered snapshot plus, when read for an
    /// invoke, the live element each snapshot element was read from (same
    /// indices).
    struct LiveRead {
        snapshot: UiSnapshot,
        handles: Vec<Vec<IUIAutomationElement>>,
    }

    impl WindowsSkydiveUia {
        /// Initialize COM and create the UI Automation client.
        pub fn new() -> Result<Self, UiError> {
            // SAFETY: COM is initialized on this thread and balanced in Drop
            // (or right here when the client cannot be created).
            unsafe {
                let did_init_com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                match UiaClient::create() {
                    Ok(client) => Ok(Self {
                        client: Some(client),
                        capture: CaptureReader::new(),
                        integrity: IntegrityCache::new(),
                        did_init_com,
                    }),
                    Err(error) => {
                        if did_init_com {
                            CoUninitialize();
                        }
                        Err(UiError::AutomationUnavailable(error))
                    }
                }
            }
        }

        /// The local facts only. Never calls into `Skydive.exe`.
        fn read_light_signal(&self) -> LightSignal {
            let _dpi = PerMonitorDpiScope::enter();
            // SAFETY: read-only process and window enumeration.
            let mut process_ids = unsafe { list_target_process_ids() };
            if process_ids.is_empty() {
                return LightSignal::default();
            }
            // SAFETY: as above.
            let found = unsafe { list_target_windows(&process_ids) };
            let capture = self.capture.read(&process_ids);
            process_ids.sort_unstable();
            let count = |wanted: WindowKind| {
                found
                    .recognised
                    .iter()
                    .filter(|(_, kind)| *kind == wanted)
                    .count()
            };
            LightSignal {
                main_windows: count(WindowKind::Main),
                task_windows: count(WindowKind::Task),
                unrecognised_windows: found.unrecognised,
                auxiliary_windows: found.auxiliary,
                capture,
                process_ids,
            }
        }

        fn read_live(&self, purpose: ReadPurpose) -> LiveRead {
            let _dpi = PerMonitorDpiScope::enter();
            // SAFETY: read-only process enumeration.
            let process_ids = unsafe { list_target_process_ids() };
            if process_ids.is_empty() {
                return LiveRead {
                    snapshot: UiSnapshot::not_running(),
                    handles: Vec::new(),
                };
            }
            let mut snapshot = UiSnapshot {
                process_present: true,
                complete: true,
                capture: self.capture.read(&process_ids),
                integrity: self.integrity.read(&process_ids),
                process_ids,
                ..UiSnapshot::default()
            };
            let mut handles = Vec::new();
            // SAFETY: read-only window enumeration.
            let found = unsafe { list_target_windows(&snapshot.process_ids) };
            snapshot.auxiliary_windows_skipped = found.auxiliary;
            snapshot.unrecognised_windows = found.unrecognised;
            if found.recognised.is_empty() {
                // Background standby, or only windows this crate does not
                // read. Neither is a read failure; the classifier decides.
                return LiveRead { snapshot, handles };
            }
            if uia_out_of_reach(&snapshot.integrity, self.integrity.own_ui_access()) {
                // Behind the integrity barrier no element can be read, and
                // asking only makes UI Automation wait for time-outs. The
                // windows are recorded (they are visible to every process)
                // without any element; the classifier reports the barrier.
                for (_, kind) in found.recognised {
                    snapshot.windows.push(UiWindowSnapshot {
                        kind,
                        elements: Vec::new(),
                    });
                    handles.push(Vec::new());
                }
                return LiveRead { snapshot, handles };
            }
            let Some(client) = self.client.as_ref() else {
                snapshot.complete = false;
                snapshot
                    .errors
                    .push("UI Automation client is not available".to_string());
                return LiveRead { snapshot, handles };
            };
            for (hwnd, kind) in found.recognised {
                // SAFETY: `hwnd` came from the enumeration just above; the
                // calls only read properties.
                let window = match unsafe { read_window(client, hwnd, purpose) } {
                    Ok(window) => window,
                    Err(error) => {
                        snapshot.complete = false;
                        snapshot.errors.push(error);
                        continue;
                    }
                };
                if window.truncated {
                    snapshot.complete = false;
                    snapshot
                        .errors
                        .push("UI Automation tree walk was truncated".to_string());
                }
                snapshot.windows.push(UiWindowSnapshot {
                    kind,
                    elements: window.elements,
                });
                handles.push(window.handles);
            }
            LiveRead { snapshot, handles }
        }

        fn invoke(&self, action: InvokeAction) -> Result<(), UiError> {
            let _dpi = PerMonitorDpiScope::enter();
            // One read gives both the facts and the live elements; the
            // element that is invoked is the one the decision was made on.
            let live = self.read_live(ReadPurpose::Invoke);
            let plan = plan_invoke(&live.snapshot, action)?;
            let element = live
                .handles
                .get(plan.window_index)
                .and_then(|window| window.get(plan.element_index))
                .ok_or_else(|| {
                    UiError::Automation("planned element is not in the live read".to_string())
                })?;
            // SAFETY: `element` is a live element of the read just made.
            let pattern = unsafe {
                element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            }
            .map_err(|error| UiError::NotInvokable {
                element: plan.element,
                why: format!("InvokePattern unavailable: {error}"),
            })?;
            // SAFETY: the pattern belongs to the planned element.
            unsafe { pattern.Invoke() }.map_err(|error| {
                UiError::Automation(format!(
                    "Invoke on the {} failed: {error}",
                    plan.element.name()
                ))
            })
        }
    }

    impl Drop for WindowsSkydiveUia {
        fn drop(&mut self) {
            // Release every COM interface pointer BEFORE uninitializing COM on
            // this thread. Releasing one afterwards would run on an
            // uninitialized apartment and could crash the process.
            self.client = None;
            self.capture.release();
            if self.did_init_com {
                // SAFETY: balanced with the CoInitializeEx in `new`.
                unsafe { CoUninitialize() };
            }
        }
    }

    impl SkydiveUiBackend for WindowsSkydiveUia {
        fn snapshot(&self) -> Result<UiSnapshot, UiError> {
            Ok(self.read_live(ReadPurpose::Snapshot).snapshot)
        }

        fn light_signal(&self) -> Option<LightSignal> {
            Some(self.read_light_signal())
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

    fn utf16z(units: &[u16]) -> String {
        let end = units
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(units.len());
        String::from_utf16_lossy(&units[..end])
    }

    unsafe fn list_target_process_ids() -> Vec<u32> {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };
        let mut process_ids = Vec::new();
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let name = utf16z(&entry.szExeFile);
                if name.eq_ignore_ascii_case(SKYDIVE_PROCESS_NAME) {
                    process_ids.push(entry.th32ProcessID);
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
        process_ids
    }

    #[derive(Default)]
    struct FoundWindows {
        process_ids: Vec<u32>,
        recognised: Vec<(HWND, WindowKind)>,
        unrecognised: usize,
        auxiliary: usize,
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let found = &mut *(lparam.0 as *mut FoundWindows);
        let mut process_id = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut process_id));
        if !found.process_ids.contains(&process_id) || !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut class = [0u16; 256];
        let length = GetClassNameW(hwnd, &mut class).max(0) as usize;
        let class_name = String::from_utf16_lossy(&class[..length]);
        let mut rect = Default::default();
        // A failed query leaves (0, 0): treated as on-screen.
        let _ = GetWindowRect(hwnd, &mut rect);
        if is_auxiliary_window(&class_name, IsIconic(hwnd).as_bool(), rect.left, rect.top) {
            found.auxiliary += 1;
            return BOOL(1);
        }
        // The title is compared with two fixed strings and then dropped. For
        // a window of another process this reads the caption the window
        // manager holds; no message is sent to the window.
        let mut title = [0u16; 128];
        let length = GetWindowTextW(hwnd, &mut title).max(0) as usize;
        let title = String::from_utf16_lossy(&title[..length]);
        match classify_window(&class_name, &title) {
            Some(kind) => found.recognised.push((hwnd, kind)),
            None => found.unrecognised += 1,
        }
        BOOL(1)
    }

    /// Visible windows of the given processes, sorted into recognised,
    /// unrecognised and auxiliary.
    unsafe fn list_target_windows(process_ids: &[u32]) -> FoundWindows {
        let mut found = FoundWindows {
            process_ids: process_ids.to_vec(),
            ..FoundWindows::default()
        };
        let pointer = &mut found as *mut FoundWindows as isize;
        let _ = EnumWindows(Some(enum_windows_proc), LPARAM(pointer));
        found
    }

    /// Build one element from the properties that came back with it, and
    /// filter it at once. No call leaves this process.
    unsafe fn read_cached(element: &IUIAutomationElement) -> UiElementSnapshot {
        let text = |value: windows::core::Result<windows::core::BSTR>| {
            value.map(|value| value.to_string()).unwrap_or_default()
        };
        let is_invokable = element
            .GetCachedPropertyValue(UIA_IsInvokePatternAvailablePropertyId)
            .ok()
            .and_then(|value| bool::try_from(&value).ok());
        UiElementSnapshot::from_raw(RawElement {
            name: text(element.CachedName()),
            automation_id: text(element.CachedAutomationId()),
            class_name: text(element.CachedClassName()),
            framework_id: text(element.CachedFrameworkId()),
            control_type: element
                .CachedControlType()
                .map(|value| value.0)
                .unwrap_or(0),
            is_enabled: element.CachedIsEnabled().ok().map(|value| value.as_bool()),
            is_offscreen: element
                .CachedIsOffscreen()
                .ok()
                .map(|value| value.as_bool()),
            is_invokable,
        })
    }

    #[derive(Default)]
    struct WindowRead {
        elements: Vec<UiElementSnapshot>,
        handles: Vec<IUIAutomationElement>,
        truncated: bool,
    }

    /// Read every control-view element of one window with two cross-process
    /// calls. Errors carry system messages only.
    unsafe fn read_window(
        client: &UiaClient,
        hwnd: HWND,
        purpose: ReadPurpose,
    ) -> Result<WindowRead, String> {
        let request = match purpose {
            ReadPurpose::Snapshot => &client.read_request,
            ReadPurpose::Invoke => &client.invoke_request,
        };
        let root = client
            .automation
            .ElementFromHandle(hwnd)
            .map_err(|error| format!("ElementFromHandle failed: {error}"))?;
        let found = root
            .FindAllBuildCache(TreeScope_Subtree, &client.control_view, request)
            .map_err(|error| format!("FindAllBuildCache failed: {error}"))?;
        let length = found
            .Length()
            .map_err(|error| format!("element count unreadable: {error}"))?;
        let (kept, truncated) = kept_elements(usize::try_from(length).unwrap_or(0));
        let mut window = WindowRead {
            truncated,
            ..WindowRead::default()
        };
        for index in 0..kept {
            let element = found
                .GetElement(index as i32)
                .map_err(|error| format!("element {index} unreadable: {error}"))?;
            window.elements.push(read_cached(&element));
            if purpose == ReadPurpose::Invoke {
                window.handles.push(element);
            }
        }
        Ok(window)
    }

    #[cfg(test)]
    mod tests {
        use std::sync::mpsc;
        use std::time::Instant;

        use windows::core::w;
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, PostThreadMessageW,
            TranslateMessage, MSG, WINDOW_EX_STYLE, WM_QUIT, WS_POPUP,
        };

        use super::*;
        use crate::uia::NameKind;

        /// A hidden push button owned by a thread that pumps messages, so
        /// another thread can read it through UI Automation. Its caption is
        /// the fixed interface string `"Skydive"`.
        struct TestWindow {
            hwnd: HWND,
            thread_id: u32,
            thread: Option<std::thread::JoinHandle<()>>,
        }

        impl TestWindow {
            fn create() -> Self {
                let (ready_tx, ready_rx) = mpsc::channel();
                let thread = std::thread::spawn(move || {
                    // SAFETY: a private window created, pumped and destroyed
                    // on this thread only.
                    unsafe {
                        let hwnd = CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            w!("BUTTON"),
                            w!("Skydive"),
                            WS_POPUP,
                            0,
                            0,
                            120,
                            40,
                            None,
                            None,
                            None,
                            None,
                        );
                        ready_tx
                            .send((hwnd.0, GetCurrentThreadId()))
                            .expect("report window");
                        let mut message = MSG::default();
                        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                            let _ = TranslateMessage(&message);
                            DispatchMessageW(&message);
                        }
                        let _ = DestroyWindow(hwnd);
                    }
                });
                let (hwnd, thread_id) = ready_rx.recv().expect("window created");
                assert_ne!(hwnd, 0, "test window was not created");
                Self {
                    hwnd: HWND(hwnd),
                    thread_id,
                    thread: Some(thread),
                }
            }
        }

        impl Drop for TestWindow {
            fn drop(&mut self) {
                // SAFETY: asks the window's own thread to leave its loop.
                unsafe {
                    let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
                if let Some(thread) = self.thread.take() {
                    let _ = thread.join();
                }
            }
        }

        #[test]
        fn one_batched_read_returns_every_property_and_keeps_no_live_element() {
            let window = TestWindow::create();
            let uia = WindowsSkydiveUia::new().expect("UI Automation client");
            let client = uia.client.as_ref().expect("client");
            // What `read_live` and `invoke` do around every read. A test
            // binary has no DPI manifest either, so without it each read
            // below can stall for seconds (see `PerMonitorDpiScope`).
            let _dpi = PerMonitorDpiScope::enter();

            // SAFETY: the window lives until the end of the test.
            let read = unsafe { read_window(client, window.hwnd, ReadPurpose::Snapshot) }
                .expect("batched read");
            assert!(!read.truncated);
            assert!(!read.elements.is_empty());
            // A snapshot keeps no reference to a live element.
            assert!(read.handles.is_empty());
            let button = &read.elements[0];
            assert_eq!(button.name, "Skydive");
            assert_eq!(button.name_kind, NameKind::Known);
            assert_eq!(button.class_name.as_deref(), Some("Button"));
            assert_eq!(button.framework_id.as_deref(), Some("Win32"));
            assert_eq!(button.control_type, 50000);
            assert_eq!(button.is_enabled, Some(true));
            assert_eq!(button.is_invokable, Some(true));
            assert!(button.is_offscreen.is_some());

            // The same read for an invoke: the same facts, plus the live
            // element of every snapshot element at the same index.
            // SAFETY: as above.
            let invoke = unsafe { read_window(client, window.hwnd, ReadPurpose::Invoke) }
                .expect("batched read for invoke");
            assert_eq!(invoke.elements, read.elements);
            assert_eq!(invoke.handles.len(), invoke.elements.len());
            // SAFETY: a live element of the read just made; a property read.
            let live_class = unsafe { invoke.handles[0].CurrentClassName() }
                .expect("live element")
                .to_string();
            assert_eq!(live_class, "Button");

            // Repeated reads stay cheap: 50 reads together take less than one
            // read used to (about 4 s on the machine this was measured on).
            let started = Instant::now();
            for _ in 0..50 {
                // SAFETY: as above.
                let again = unsafe { read_window(client, window.hwnd, ReadPurpose::Snapshot) }
                    .expect("repeated read");
                assert_eq!(again.elements, read.elements);
            }
            let per_read = started.elapsed() / 50;
            println!("batched read of one window: {per_read:?} per read");
            assert!(per_read.as_millis() < 200, "{per_read:?}");
        }

        #[test]
        fn ui_work_runs_per_monitor_dpi_aware_and_the_thread_gets_its_setting_back() {
            use windows::Win32::UI::HiDpi::{
                GetAwarenessFromDpiAwarenessContext, GetThreadDpiAwarenessContext,
                DPI_AWARENESS_CONTEXT_UNAWARE, DPI_AWARENESS_PER_MONITOR_AWARE,
                DPI_AWARENESS_UNAWARE,
            };
            // SAFETY: thread DPI awareness of this test thread only.
            let awareness =
                || unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) };
            // Start from what a process without a DPI manifest has.
            // SAFETY: as above.
            unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE);
            }
            assert_eq!(awareness(), DPI_AWARENESS_UNAWARE);
            {
                let _dpi = PerMonitorDpiScope::enter();
                assert_eq!(awareness(), DPI_AWARENESS_PER_MONITOR_AWARE);
                {
                    // Nested (invoke reads inside its own scope): unchanged.
                    let _inner = PerMonitorDpiScope::enter();
                    assert_eq!(awareness(), DPI_AWARENESS_PER_MONITOR_AWARE);
                }
                assert_eq!(awareness(), DPI_AWARENESS_PER_MONITOR_AWARE);
            }
            assert_eq!(awareness(), DPI_AWARENESS_UNAWARE);
        }

        #[test]
        fn an_offline_snapshot_has_no_light_signal() {
            let snapshot = super::UiSnapshot::not_running();
            assert_eq!(
                LightSignal::from_snapshot(&snapshot),
                LightSignal::default()
            );
        }
    }
}

#[cfg(windows)]
pub use windows_impl::WindowsSkydiveUia;

// ---------------------------------------------------------------------------
// Tests (pure classifier; no Windows UI required)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::fixtures::{self, button, text};
    use super::*;
    use crate::integrity::{INTEGRITY_HIGH, INTEGRITY_MEDIUM};

    const SECRET_TITLE: &str = "Kimura payroll Q3 zebra";

    fn state_of(snapshot: &UiSnapshot) -> SkydiveState {
        evaluate_snapshot(snapshot).state
    }

    fn window_mut(snapshot: &mut UiSnapshot, kind: WindowKind) -> &mut UiWindowSnapshot {
        snapshot
            .windows
            .iter_mut()
            .find(|window| window.kind == kind)
            .expect("window present in fixture")
    }

    fn element_mut(
        snapshot: &mut UiSnapshot,
        kind: WindowKind,
        wanted: SkydiveElement,
    ) -> &mut UiElementSnapshot {
        window_mut(snapshot, kind)
            .elements
            .iter_mut()
            .find(|element| element.known_element() == Some(wanted))
            .expect("element present in fixture")
    }

    // --- recorded states ---------------------------------------------------

    #[test]
    fn recorded_idle_snapshot_is_idle() {
        let report = evaluate_snapshot(&fixtures::idle());
        assert_eq!(report.state, SkydiveState::IdleNotListening);
        assert!(!report.detail.uipi_blocked);
        assert!(!report.detail.has_task_window);
        assert_eq!(report.detail.wasapi_capture_active, Some(false));
        assert!(!report.detail.unverified_rule);
    }

    #[test]
    fn recorded_listening_snapshot_is_listening_not_task_running() {
        let report = evaluate_snapshot(&fixtures::listening());
        assert_eq!(report.state, SkydiveState::Listening);
        assert!(report.detail.has_task_window);
        assert_eq!(report.detail.task_title, Some(TitleKind::Listening));
        assert_eq!(report.detail.wasapi_capture_active, Some(true));
        assert!(!report.detail.unverified_rule);
    }

    #[test]
    fn the_same_name_in_two_windows_is_not_an_ambiguity() {
        // "Expand voice input" is on Orb (main) and Expand (task) at once.
        let snapshot = fixtures::listening();
        let names: usize = snapshot
            .windows
            .iter()
            .flat_map(|window| window.elements.iter())
            .filter(|element| element.name == "Expand voice input")
            .count();
        assert_eq!(names, 2);
        assert_eq!(state_of(&snapshot), SkydiveState::Listening);
    }

    #[test]
    fn a_pill_with_a_task_title_is_task_running_and_flagged_unverified() {
        let report = evaluate_snapshot(&fixtures::task_running(SECRET_TITLE));
        assert_eq!(report.state, SkydiveState::TaskRunning);
        assert_eq!(report.detail.task_title, Some(TitleKind::OtherTask));
        assert!(report.detail.unverified_rule);
        assert!(
            report.reason.contains("not yet confirmed"),
            "{}",
            report.reason
        );
    }

    #[test]
    fn recorded_work_pill_is_task_running_and_targets_stop_skydive() {
        let snapshot = fixtures::task_running_without_title(SECRET_TITLE);
        let report = evaluate_snapshot(&snapshot);
        assert_eq!(report.state, SkydiveState::TaskRunning);
        assert_eq!(report.detail.task_title, Some(TitleKind::OtherTask));
        assert!(!report.detail.unverified_rule);
        assert_eq!(report.detail.stop_via, Some(StopVia::PillStop));
        assert!(!serde_json::to_string(&snapshot)
            .unwrap()
            .contains(SECRET_TITLE));
        assert!(!format!("{report:?}").contains(SECRET_TITLE));

        let plan = plan_invoke(&snapshot, InvokeAction::StopTask).unwrap();
        let task = &snapshot.windows[plan.window_index];
        assert_eq!(task.kind, WindowKind::Task);
        assert_eq!(task.elements[plan.element_index].name, "Stop Skydive");
        assert!(matches!(
            plan_invoke(&snapshot, InvokeAction::StopListening),
            Err(UiError::PreconditionFailed { .. })
        ));
    }

    #[test]
    fn a_pill_stop_remains_usable_before_the_title_appears() {
        let mut snapshot = fixtures::task_running_without_title(SECRET_TITLE);
        let task = window_mut(&mut snapshot, WindowKind::Task);
        let label = task
            .elements
            .iter_mut()
            .find(|element| element.name_kind == NameKind::Redacted)
            .unwrap();
        label.is_offscreen = Some(true);
        let mut win32 = text("", SECRET_TITLE);
        win32.framework_id = Some("Win32".into());
        task.elements.push(win32);

        assert_stoppable(
            &snapshot,
            StopVia::PillStop,
            "missing title, capture active",
        );
        snapshot.capture = CaptureState::Inactive;
        let report = evaluate_snapshot(&snapshot);
        assert_eq!(report.state, SkydiveState::TaskRunning);
        assert_eq!(report.detail.task_title, None);
        assert_eq!(report.detail.stop_via, Some(StopVia::PillStop));
        assert_eq!(
            planned_element(&snapshot, InvokeAction::StopTask),
            SkydiveElement::Stop
        );
    }

    #[test]
    fn a_titleless_pill_accepts_a_known_work_label_but_not_voice_text() {
        let work = fixtures::task_running_without_title(PILL_WORK_LABEL);
        let report = evaluate_snapshot(&work);
        assert_eq!(report.state, SkydiveState::TaskRunning);
        assert!(report.detail.unverified_rule);
        assert_eq!(report.detail.task_title, Some(TitleKind::OtherTask));
        assert_eq!(
            state_of(&fixtures::task_running_without_title("Listening")),
            SkydiveState::Listening
        );
    }

    #[test]
    fn task_running_does_not_depend_on_the_capture_session() {
        for capture in [
            CaptureState::Active,
            CaptureState::Inactive,
            CaptureState::NoSession,
            CaptureState::Unknown,
        ] {
            let mut snapshot = fixtures::task_running(SECRET_TITLE);
            snapshot.capture = capture;
            assert_eq!(state_of(&snapshot), SkydiveState::TaskRunning, "{capture}");
        }
    }

    // --- integrity barrier -------------------------------------------------

    #[test]
    fn medium_reader_is_blocked_and_unknown_but_still_reports_side_signals() {
        let idle_like = fixtures::blocked_by_integrity(false, CaptureState::Inactive);
        let report = evaluate_snapshot(&idle_like);
        assert_eq!(report.state, SkydiveState::Unknown);
        assert!(report.detail.uipi_blocked);
        assert_eq!(report.detail.xaml_elements, 0);
        assert!(!report.detail.has_task_window);
        assert_eq!(report.detail.wasapi_capture_active, Some(false));
        assert!(report.reason.contains("UIPI"), "{}", report.reason);
        assert!(report.reason.contains("High"), "{}", report.reason);
        assert!(report.reason.contains("Medium"), "{}", report.reason);

        let listening_like = fixtures::blocked_by_integrity(true, CaptureState::Active);
        let report = evaluate_snapshot(&listening_like);
        assert_eq!(report.state, SkydiveState::Unknown);
        assert!(report.detail.uipi_blocked);
        assert!(report.detail.has_task_window);
        assert_eq!(report.detail.wasapi_capture_active, Some(true));
    }

    #[test]
    fn a_blocked_reader_never_claims_not_running_for_a_background_skydive() {
        // Medium reader, Skydive in the background (auxiliary windows only):
        // "not running" would let the caller send a launch shortcut it could
        // not follow up on, so this stays Unknown and blocked.
        let mut snapshot = fixtures::standby();
        snapshot.integrity.own_rid = Some(INTEGRITY_MEDIUM);
        let report = evaluate_snapshot(&snapshot);
        assert_eq!(report.state, SkydiveState::Unknown);
        assert!(report.detail.uipi_blocked);
    }

    #[test]
    fn no_xaml_at_equal_integrity_is_unknown_without_the_blocked_flag() {
        let mut snapshot = fixtures::blocked_by_integrity(false, CaptureState::Inactive);
        snapshot.integrity.own_rid = Some(INTEGRITY_HIGH);
        let report = evaluate_snapshot(&snapshot);
        assert_eq!(report.state, SkydiveState::Unknown);
        assert!(!report.detail.uipi_blocked);
    }

    #[test]
    fn unreadable_integrity_is_not_reported_as_blocked() {
        let mut snapshot = fixtures::blocked_by_integrity(false, CaptureState::Inactive);
        snapshot.integrity.target_rid = None;
        let report = evaluate_snapshot(&snapshot);
        assert_eq!(report.state, SkydiveState::Unknown);
        assert!(!report.detail.uipi_blocked);
    }

    // --- not running / standby ----------------------------------------------

    #[test]
    fn missing_process_is_not_running() {
        let report = evaluate_snapshot(&UiSnapshot::not_running());
        assert_eq!(report.state, SkydiveState::NotRunning);
        assert!(!report.detail.uipi_blocked);
    }

    #[test]
    fn not_running_says_whether_a_process_exists() {
        // No process at all.
        let absent = evaluate_snapshot(&UiSnapshot::not_running());
        assert_eq!(absent.state, SkydiveState::NotRunning);
        assert!(!absent.detail.process_present);
        assert!(absent.is_process_absent() && !absent.is_background_standby());
        // A process without any on-screen window.
        let standby = evaluate_snapshot(&fixtures::standby());
        assert_eq!(standby.state, SkydiveState::NotRunning);
        assert!(standby.detail.process_present);
        assert!(standby.is_background_standby() && !standby.is_process_absent());
        // Every other state has a process and is neither of the two.
        for snapshot in [
            fixtures::idle(),
            fixtures::listening(),
            fixtures::task_running("Drafting"),
            fixtures::blocked_by_integrity(false, CaptureState::Inactive),
        ] {
            let report = evaluate_snapshot(&snapshot);
            assert!(report.detail.process_present, "{}", report.reason);
            assert!(!report.is_process_absent() && !report.is_background_standby());
        }
        // A state that could not be read is not "no process".
        let unreadable = StateReport::unreadable("the read failed");
        assert_eq!(unreadable.state, SkydiveState::Unknown);
        assert!(!unreadable.is_process_absent() && !unreadable.is_background_standby());
    }

    #[test]
    fn process_with_only_auxiliary_windows_is_not_running() {
        let report = evaluate_snapshot(&fixtures::standby());
        assert_eq!(report.state, SkydiveState::NotRunning);
        assert!(report.reason.contains("background standby"));
    }

    #[test]
    fn standby_with_an_active_capture_session_is_unknown() {
        let mut snapshot = fixtures::standby();
        snapshot.capture = CaptureState::Active;
        assert_eq!(state_of(&snapshot), SkydiveState::Unknown);
    }

    #[test]
    fn standby_with_a_read_error_or_an_unrecognised_window_is_unknown() {
        let mut with_error = fixtures::standby();
        with_error.errors.push("boom".to_string());
        assert_eq!(state_of(&with_error), SkydiveState::Unknown);

        let mut with_window = fixtures::standby();
        with_window.unrecognised_windows = 1;
        assert_eq!(state_of(&with_window), SkydiveState::Unknown);
    }

    #[test]
    fn auxiliary_window_classification() {
        let taskbar = "OpenAI.Skydive.Taskbar.5B19A19B-6A62-4677-8308-10BF15DB657A";
        let main = SKYDIVE_UI_WINDOW_CLASS;
        assert!(is_auxiliary_window(taskbar, false, -32000, -32000));
        assert!(is_auxiliary_window(taskbar, false, 0, 0));
        assert!(is_auxiliary_window(main, true, 0, 0));
        assert!(is_auxiliary_window(main, false, -32000, -32000));
        assert!(!is_auxiliary_window(main, false, 100, 100));
        assert!(!is_auxiliary_window(main, false, -1920, 0));
        assert!(!is_auxiliary_window("OpenAI.Skydive.Overlay", false, 0, 0));
        assert!(!is_auxiliary_window("", false, 0, 0));
    }

    #[test]
    fn only_the_two_recorded_window_titles_are_recognised() {
        let class = SKYDIVE_UI_WINDOW_CLASS;
        assert_eq!(classify_window(class, "Skydive"), Some(WindowKind::Main));
        assert_eq!(
            classify_window(class, "Skydive task"),
            Some(WindowKind::Task)
        );
        assert_eq!(classify_window(class, "WinUI Desktop"), None);
        assert_eq!(classify_window(class, "skydive"), None);
        assert_eq!(classify_window(class, ""), None);
        assert_eq!(classify_window("OpenAI.Skydive.Overlay", "Skydive"), None);
    }

    // --- incomplete or ambiguous reads ---------------------------------------

    #[test]
    fn incomplete_or_failed_reads_are_unknown() {
        let mut truncated = fixtures::idle();
        truncated.complete = false;
        assert_eq!(state_of(&truncated), SkydiveState::Unknown);

        let mut failed = fixtures::listening();
        failed.errors.push("ElementFromHandle failed".to_string());
        assert_eq!(state_of(&failed), SkydiveState::Unknown);

        let mut nothing = fixtures::idle();
        nothing.windows.clear();
        assert_eq!(state_of(&nothing), SkydiveState::Unknown);
    }

    #[test]
    fn duplicate_windows_are_unknown() {
        let mut two_mains = fixtures::idle();
        let copy = two_mains.windows[0].clone();
        two_mains.windows.push(copy);
        assert_eq!(state_of(&two_mains), SkydiveState::Unknown);

        let mut two_tasks = fixtures::listening();
        let copy = two_tasks.windows[1].clone();
        two_tasks.windows.push(copy);
        assert_eq!(state_of(&two_tasks), SkydiveState::Unknown);
    }

    // --- idle preconditions ---------------------------------------------------

    #[test]
    fn both_recorded_idle_names_of_the_mic_are_accepted() {
        for name in MIC_IDLE_NAMES {
            let mut snapshot = fixtures::idle();
            *element_mut(&mut snapshot, WindowKind::Main, SkydiveElement::Mic) =
                button("Mic", name);
            assert_eq!(
                state_of(&snapshot),
                SkydiveState::IdleNotListening,
                "{name}"
            );
        }
    }

    #[test]
    fn a_mic_with_a_voice_status_or_unrecognised_name_is_not_idle() {
        for name in [
            "Starting voice…",
            "Voice unavailable",
            "Unmute microphone",
            "Speak to Skydive (Ctrl+D)",
            "",
        ] {
            let mut snapshot = fixtures::idle();
            *element_mut(&mut snapshot, WindowKind::Main, SkydiveElement::Mic) =
                button("Mic", name);
            assert_eq!(state_of(&snapshot), SkydiveState::Unknown, "{name:?}");
        }
    }

    #[test]
    fn a_mic_that_is_disabled_offscreen_or_not_invokable_is_not_idle() {
        let mut disabled = fixtures::idle();
        element_mut(&mut disabled, WindowKind::Main, SkydiveElement::Mic).is_enabled = Some(false);
        assert_eq!(state_of(&disabled), SkydiveState::Unknown);

        let mut unknown_enabled = fixtures::idle();
        element_mut(&mut unknown_enabled, WindowKind::Main, SkydiveElement::Mic).is_enabled = None;
        assert_eq!(state_of(&unknown_enabled), SkydiveState::Unknown);

        let mut not_invokable = fixtures::idle();
        element_mut(&mut not_invokable, WindowKind::Main, SkydiveElement::Mic).is_invokable =
            Some(false);
        assert_eq!(state_of(&not_invokable), SkydiveState::Unknown);

        let mut offscreen = fixtures::idle();
        element_mut(&mut offscreen, WindowKind::Main, SkydiveElement::Mic).is_offscreen =
            Some(true);
        assert_eq!(state_of(&offscreen), SkydiveState::Unknown);
    }

    #[test]
    fn two_mic_buttons_in_the_main_window_are_unknown() {
        let mut snapshot = fixtures::idle();
        window_mut(&mut snapshot, WindowKind::Main)
            .elements
            .push(button("Mic", "Speak to Skydive"));
        assert_eq!(state_of(&snapshot), SkydiveState::Unknown);
    }

    #[test]
    fn an_idle_looking_ui_with_an_active_capture_session_is_unknown() {
        let mut snapshot = fixtures::idle();
        snapshot.capture = CaptureState::Active;
        let report = evaluate_snapshot(&snapshot);
        assert_eq!(report.state, SkydiveState::Unknown);
        assert!(report.reason.contains("disagree"), "{}", report.reason);
    }

    #[test]
    fn idle_only_requires_that_capture_is_not_active() {
        for capture in [
            CaptureState::Inactive,
            CaptureState::NoSession,
            CaptureState::Unknown,
        ] {
            let mut snapshot = fixtures::idle();
            snapshot.capture = capture;
            assert_eq!(
                state_of(&snapshot),
                SkydiveState::IdleNotListening,
                "{capture}"
            );
        }
    }

    #[test]
    fn a_mic_that_is_not_served_by_xaml_is_not_recognised() {
        let mut snapshot = fixtures::idle();
        element_mut(&mut snapshot, WindowKind::Main, SkydiveElement::Mic).framework_id =
            Some("Win32".to_string());
        assert_eq!(state_of(&snapshot), SkydiveState::Unknown);
    }

    // --- listening preconditions ------------------------------------------------

    /// A voice session that can be stopped, decided by a rule that was not
    /// recorded: `Listening`, flagged, with the element that ends it.
    fn assert_stoppable(snapshot: &UiSnapshot, via: StopVia, context: &str) {
        let report = evaluate_snapshot(snapshot);
        assert_eq!(report.state, SkydiveState::Listening, "{context}");
        assert!(report.detail.unverified_rule, "{context}");
        assert_eq!(report.detail.stop_via, Some(via), "{context}");
        assert!(report.reason.contains("not yet confirmed"), "{context}");
        let plan = plan_invoke(snapshot, InvokeAction::StopListening).expect(context);
        assert_eq!(snapshot.windows[plan.window_index].kind, via.window());
        assert_eq!(plan.element, via.element());
        assert_eq!(
            snapshot.windows[plan.window_index].elements[plan.element_index].known_element(),
            Some(via.element())
        );
        // Never the other direction: nothing is started from such a state.
        assert!(matches!(
            plan_invoke(snapshot, InvokeAction::StartListening),
            Err(UiError::PreconditionFailed { .. })
        ));
    }

    #[test]
    fn the_recorded_listening_layout_is_the_only_one_not_flagged_unverified() {
        let report = evaluate_snapshot(&fixtures::listening());
        assert_eq!(report.state, SkydiveState::Listening);
        assert!(!report.detail.unverified_rule);
        assert_eq!(report.detail.stop_via, Some(StopVia::PillStop));
        // An idle, blocked or unavailable target names no stop element.
        for other in [
            fixtures::idle(),
            fixtures::standby(),
            UiSnapshot::not_running(),
            fixtures::blocked_by_integrity(true, CaptureState::Active),
        ] {
            assert_eq!(evaluate_snapshot(&other).detail.stop_via, None);
        }
    }

    #[test]
    fn a_listening_pill_can_be_stopped_whatever_the_capture_session_says() {
        for capture in [
            CaptureState::Inactive,
            CaptureState::NoSession,
            CaptureState::Unknown,
        ] {
            let mut snapshot = fixtures::listening();
            snapshot.capture = capture;
            assert_stoppable(&snapshot, StopVia::PillStop, &capture.to_string());
            assert_eq!(
                evaluate_snapshot(&snapshot).detail.task_title,
                Some(TitleKind::Listening)
            );
        }
    }

    #[test]
    fn a_listening_pill_with_the_mic_still_shown_can_be_stopped() {
        let mut snapshot = fixtures::listening();
        window_mut(&mut snapshot, WindowKind::Main)
            .elements
            .push(button("Mic", "Speak to Skydive"));
        assert_stoppable(&snapshot, StopVia::PillStop, "mic still shown");
    }

    #[test]
    fn a_pill_in_another_voice_state_can_be_stopped_instead_of_locking_the_button_out() {
        // With the microphone open, any voice status next to a Stop button.
        for status in VOICE_STATUS_STRINGS {
            let mut snapshot = fixtures::listening();
            *element_mut(&mut snapshot, WindowKind::Task, SkydiveElement::Title) =
                text("Title", status);
            assert_stoppable(&snapshot, StopVia::PillStop, status);
            assert_eq!(
                evaluate_snapshot(&snapshot).detail.task_title,
                Some(TitleKind::VoiceStatus)
            );
        }
        // Without it, only the titles that themselves say a session is on.
        for status in VOICE_STATUS_STRINGS {
            let mut snapshot = fixtures::listening();
            snapshot.capture = CaptureState::Inactive;
            *element_mut(&mut snapshot, WindowKind::Task, SkydiveElement::Title) =
                text("Title", status);
            if VOICE_SESSION_TITLES.contains(&status) {
                assert_stoppable(&snapshot, StopVia::PillStop, status);
            } else {
                assert_eq!(state_of(&snapshot), SkydiveState::Unknown, "{status}");
                assert!(matches!(
                    plan_invoke(&snapshot, InvokeAction::StopListening),
                    Err(UiError::PreconditionFailed { .. })
                ));
            }
        }
        // "Voice unavailable" is not a session.
        assert!(!VOICE_SESSION_TITLES.contains(&"Voice unavailable"));
    }

    #[test]
    fn a_voice_session_in_the_composer_can_be_stopped_with_its_mic_button() {
        // The lock-out from the hardware log: after the start the composer
        // kept a Mic button with another name, there was no pill, and the
        // next press was refused because the state was Unknown.
        for name in MIC_STOP_NAMES {
            let snapshot = fixtures::composer_voice(name, CaptureState::Active);
            assert_stoppable(&snapshot, StopVia::ComposerMic, name);
            // The button that is invoked is the one whose name says "stop".
            let plan = plan_invoke(&snapshot, InvokeAction::StopListening).expect("planned");
            assert_eq!(
                snapshot.windows[plan.window_index].elements[plan.element_index].name,
                name
            );
        }
        // Voice-specific stop names ("Stop Voice", "Cancel voice connection")
        // stay Listening even before WASAPI capture opens (no false TaskRunning
        // flash while connecting); generic "Stop Skydive" without active
        // capture classifies as TaskRunning.
        for capture in [
            CaptureState::Inactive,
            CaptureState::NoSession,
            CaptureState::Unknown,
        ] {
            for name in MIC_STOP_NAMES {
                let snapshot = fixtures::composer_voice(name, capture);
                let report = evaluate_snapshot(&snapshot);
                let expected = if matches!(name, "Stop Voice" | "Cancel voice connection") {
                    SkydiveState::Listening
                } else {
                    SkydiveState::TaskRunning
                };
                assert_eq!(report.state, expected, "{name} {capture}");
                assert_eq!(report.detail.stop_via, Some(StopVia::ComposerMic));
                if expected == SkydiveState::Listening {
                    assert_eq!(
                        plan_invoke(&snapshot, InvokeAction::StopListening)
                            .expect("planned")
                            .element,
                        SkydiveElement::Mic
                    );
                } else {
                    assert_eq!(planned_composer_stop(&snapshot), SkydiveElement::Mic);
                }
            }
        }
        // Any other name is not a stop button, microphone open or not: it is
        // never pressed. The reason says what was seen, for the next log.
        for name in [
            "Voice unavailable",
            "Starting voice…",
            "Mute microphone",
            "Unmute microphone",
            "Microphone muted",
            "Something unexpected",
            "",
        ] {
            let snapshot = fixtures::composer_voice(name, CaptureState::Active);
            let report = evaluate_snapshot(&snapshot);
            assert_eq!(report.state, SkydiveState::Unknown, "{name:?}");
            assert_eq!(report.detail.stop_via, None);
            assert!(
                report.reason.contains("capture session active"),
                "{}",
                report.reason
            );
            for action in [InvokeAction::StopListening, InvokeAction::StartListening] {
                assert!(matches!(
                    plan_invoke(&snapshot, action),
                    Err(UiError::PreconditionFailed { .. })
                ));
            }
        }
        // A name that is not a fixed interface string is never echoed.
        let report = evaluate_snapshot(&fixtures::composer_voice(
            SECRET_TITLE,
            CaptureState::Active,
        ));
        assert!(!format!("{report:?}").contains(SECRET_TITLE));
        // A Mic that cannot be invoked, or two of them, is not a way to stop.
        let mut disabled = fixtures::composer_voice("Stop Voice", CaptureState::Active);
        element_mut(&mut disabled, WindowKind::Main, SkydiveElement::Mic).is_enabled = Some(false);
        assert_eq!(state_of(&disabled), SkydiveState::Unknown);
        let mut two = fixtures::composer_voice("Stop Voice", CaptureState::Active);
        window_mut(&mut two, WindowKind::Main)
            .elements
            .push(button("Mic", "Stop Voice"));
        assert_eq!(state_of(&two), SkydiveState::Unknown);
    }

    #[test]
    fn a_stop_button_in_the_composer_ends_voice_or_stops_work() {
        let with_stop = |mic: Option<&str>, capture: CaptureState| {
            let mut snapshot = fixtures::composer_voice("Stop Voice", capture);
            let main = window_mut(&mut snapshot, WindowKind::Main);
            main.elements
                .retain(|element| element.known_element() != Some(SkydiveElement::Mic));
            if let Some(name) = mic {
                main.elements.push(button("Mic", name));
            }
            main.elements.push(button("Stop", "Stop Skydive"));
            snapshot
        };
        assert_stoppable(
            &with_stop(None, CaptureState::Active),
            StopVia::ComposerStop,
            "stop, no mic",
        );
        assert_stoppable(
            &with_stop(Some("Voice unavailable"), CaptureState::Active),
            StopVia::ComposerStop,
            "stop next to a non-idle mic",
        );
        assert_stoppable(
            &with_stop(Some("Speak to Skydive"), CaptureState::Active),
            StopVia::ComposerStop,
            "stop next to a ready idle mic",
        );
        let work = fixtures::composer_work_starting();
        let report = evaluate_snapshot(&work);
        assert_eq!(report.state, SkydiveState::TaskRunning);
        assert_eq!(report.detail.stop_via, Some(StopVia::ComposerStop));
        assert!(report.detail.unverified_rule);
        assert_eq!(planned_composer_stop(&work), SkydiveElement::Stop);
        // Two Stop buttons, or one that cannot be invoked: refusing to guess.
        let mut two = with_stop(Some("Speak to Skydive"), CaptureState::Inactive);
        window_mut(&mut two, WindowKind::Main)
            .elements
            .push(button("Stop", "Stop Skydive"));
        assert_eq!(state_of(&two), SkydiveState::Unknown);
        let mut disabled = with_stop(Some("Speak to Skydive"), CaptureState::Inactive);
        element_mut(&mut disabled, WindowKind::Main, SkydiveElement::Stop).is_enabled = Some(false);
        assert_eq!(state_of(&disabled), SkydiveState::Unknown);
    }

    #[test]
    fn a_composer_stop_without_a_known_stop_name_is_never_used() {
        // Something else in a window titled "Skydive" that merely has the
        // `Stop` id (a setup card, a dialog): not a stop control.
        for (name, kind) in [
            ("Try Again", NameKind::Redacted),
            ("", NameKind::Empty),
            ("Control computer", NameKind::Known),
        ] {
            for capture in [CaptureState::Inactive, CaptureState::Active] {
                for mic in [None, Some("Speak to Skydive")] {
                    let mut snapshot = fixtures::composer_voice("Stop Voice", capture);
                    let main = window_mut(&mut snapshot, WindowKind::Main);
                    main.elements
                        .retain(|element| element.known_element() != Some(SkydiveElement::Mic));
                    if let Some(mic) = mic {
                        main.elements.push(button("Mic", mic));
                    }
                    main.elements.push(button("Stop", name));
                    assert_eq!(
                        element_mut(&mut snapshot, WindowKind::Main, SkydiveElement::Stop)
                            .name_kind,
                        kind
                    );
                    let case = format!("{name:?} / {capture} / mic {mic:?}");
                    let report = evaluate_snapshot(&snapshot);
                    assert_eq!(report.state, SkydiveState::Unknown, "{case}");
                    assert_eq!(report.detail.stop_via, None, "{case}");
                    assert!(report.reason.contains("known stop name"), "{case}");
                    // Nothing is invoked: not the Stop, and not the idle Mic
                    // next to it either.
                    for action in [
                        InvokeAction::StartListening,
                        InvokeAction::StopListening,
                        InvokeAction::StopTask,
                        InvokeAction::StopComposer,
                    ] {
                        assert!(
                            plan_invoke(&snapshot, action).is_err(),
                            "{case} / {action:?}"
                        );
                    }
                }
            }
        }
        // Each fixed stop name is still accepted.
        for name in MIC_STOP_NAMES {
            let mut snapshot = fixtures::composer_voice("Stop Voice", CaptureState::Active);
            let main = window_mut(&mut snapshot, WindowKind::Main);
            main.elements
                .retain(|element| element.known_element() != Some(SkydiveElement::Mic));
            main.elements.push(button("Stop", name));
            assert_stoppable(&snapshot, StopVia::ComposerStop, name);
        }
    }

    #[test]
    fn composer_close_requires_the_exact_stop_name_and_a_unique_ready_control() {
        let mut snapshot = fixtures::composer_voice("Starting voice…", CaptureState::Inactive);
        window_mut(&mut snapshot, WindowKind::Main)
            .elements
            .push(button("Close", COMPOSER_CLOSE_NAME));
        assert_eq!(state_of(&snapshot), SkydiveState::TaskRunning);
        assert_eq!(planned_composer_stop(&snapshot), SkydiveElement::Close);
        snapshot.capture = CaptureState::Active;
        assert_stoppable(&snapshot, StopVia::ComposerClose, "close while listening");

        let close = element_mut(&mut snapshot, WindowKind::Main, SkydiveElement::Close);
        close.is_enabled = Some(false);
        assert_eq!(state_of(&snapshot), SkydiveState::Unknown);
        *element_mut(&mut snapshot, WindowKind::Main, SkydiveElement::Close) =
            button("Close", "Unrelated");
        assert_eq!(state_of(&snapshot), SkydiveState::Unknown);
        window_mut(&mut snapshot, WindowKind::Main)
            .elements
            .push(button("Close", COMPOSER_CLOSE_NAME));
        assert_eq!(state_of(&snapshot), SkydiveState::Unknown);
    }

    #[test]
    fn relaxing_the_stop_rules_never_relaxes_what_counts_as_idle() {
        // Idle is what allows starting: its rule is exactly as strict as
        // before, and every snapshot the new rules accept refuses a start.
        let report = evaluate_snapshot(&fixtures::idle());
        assert_eq!(report.state, SkydiveState::IdleNotListening);
        assert!(!report.detail.unverified_rule);
        let mut capturing = fixtures::idle();
        capturing.capture = CaptureState::Active;
        assert_eq!(state_of(&capturing), SkydiveState::Unknown);
        // Incomplete reads and the integrity barrier still win over everything.
        let mut incomplete = fixtures::composer_voice("Stop Voice", CaptureState::Active);
        incomplete.complete = false;
        assert_eq!(state_of(&incomplete), SkydiveState::Unknown);
        let mut blocked = fixtures::blocked_by_integrity(true, CaptureState::Active);
        blocked.windows[0]
            .elements
            .push(button("Mic", "Stop Voice"));
        // (one XAML element is readable, so this is not the barrier case)
        assert_ne!(state_of(&blocked), SkydiveState::IdleNotListening);
    }

    #[test]
    fn a_task_window_needs_exactly_one_usable_stop_and_rejects_duplicate_titles() {
        let mut no_stop = fixtures::listening();
        window_mut(&mut no_stop, WindowKind::Task)
            .elements
            .retain(|element| element.known_element() != Some(SkydiveElement::Stop));
        assert_eq!(state_of(&no_stop), SkydiveState::Unknown);

        let mut two_stops = fixtures::listening();
        window_mut(&mut two_stops, WindowKind::Task)
            .elements
            .push(button("Stop", "Stop Skydive"));
        assert_eq!(state_of(&two_stops), SkydiveState::Unknown);

        let mut disabled_stop = fixtures::listening();
        element_mut(&mut disabled_stop, WindowKind::Task, SkydiveElement::Stop).is_enabled =
            Some(false);
        assert_eq!(state_of(&disabled_stop), SkydiveState::Unknown);

        let mut two_titles = fixtures::task_running_without_title(SECRET_TITLE);
        window_mut(&mut two_titles, WindowKind::Task)
            .elements
            .extend([text("Title", "Listening"), text("Title", "Thinking")]);
        assert_eq!(state_of(&two_titles), SkydiveState::Unknown);

        // A ready Stop also covers the moment a Title exists without text.
        let mut empty_title = fixtures::listening();
        *element_mut(&mut empty_title, WindowKind::Task, SkydiveElement::Title) = text("Title", "");
        assert_stoppable(
            &empty_title,
            StopVia::PillStop,
            "empty title, capture active",
        );
        empty_title.capture = CaptureState::Inactive;
        assert_eq!(state_of(&empty_title), SkydiveState::TaskRunning);
    }

    #[test]
    fn composer_stop_bridges_the_transition_until_the_pill_has_a_stop() {
        let mut snapshot = fixtures::listening();
        window_mut(&mut snapshot, WindowKind::Main)
            .elements
            .extend([
                button("Mic", "Speak to Skydive"),
                button("Stop", "Stop Skydive"),
            ]);
        window_mut(&mut snapshot, WindowKind::Task)
            .elements
            .retain(|element| {
                !matches!(
                    element.known_element(),
                    Some(SkydiveElement::Stop | SkydiveElement::Title)
                )
            });

        assert_stoppable(
            &snapshot,
            StopVia::ComposerStop,
            "pill Stop not yet present",
        );
        // Generic StopTask must not cross into a Listening composer; only
        // StopListening or the dedicated StopComposer can stop it.
        assert!(matches!(
            plan_invoke(&snapshot, InvokeAction::StopTask),
            Err(UiError::ElementMissing { .. })
        ));
        assert_eq!(
            planned_element(&snapshot, InvokeAction::StopComposer),
            SkydiveElement::Stop
        );
        snapshot.capture = CaptureState::Inactive;
        let report = evaluate_snapshot(&snapshot);
        assert_eq!(report.state, SkydiveState::TaskRunning);
        assert_eq!(report.detail.stop_via, Some(StopVia::ComposerStop));
        assert_eq!(planned_composer_stop(&snapshot), SkydiveElement::Stop);

        // Even with capture active, a pill showing a running task label before
        // its own Stop appears must stay TaskRunning (never Listening).
        let mut pill_work_active = snapshot.clone();
        pill_work_active.capture = CaptureState::Active;
        window_mut(&mut pill_work_active, WindowKind::Task)
            .elements
            .push(UiElementSnapshot::from_raw(RawElement {
                name: SECRET_TITLE.to_string(),
                automation_id: "WorkSummary".to_string(),
                class_name: "TextBlock".to_string(),
                framework_id: XAML_FRAMEWORK_ID.to_string(),
                control_type: 50020,
                is_enabled: Some(true),
                is_offscreen: Some(false),
                is_invokable: Some(false),
            }));
        let report = evaluate_snapshot(&pill_work_active);
        assert_eq!(report.state, SkydiveState::TaskRunning);
        assert_eq!(report.detail.stop_via, Some(StopVia::ComposerStop));
        assert_eq!(
            planned_composer_stop(&pill_work_active),
            SkydiveElement::Stop
        );

        window_mut(&mut snapshot, WindowKind::Task)
            .elements
            .push(button("Stop", "Stop Skydive"));
        assert_eq!(
            evaluate_snapshot(&snapshot).detail.stop_via,
            Some(StopVia::PillStop)
        );
        assert_eq!(
            planned_element(&snapshot, InvokeAction::StopTask),
            SkydiveElement::Stop
        );
        assert!(matches!(
            plan_invoke(&snapshot, InvokeAction::StopComposer),
            Err(UiError::PreconditionFailed { .. })
        ));

        element_mut(&mut snapshot, WindowKind::Task, SkydiveElement::Stop).is_enabled = Some(false);
        assert_eq!(state_of(&snapshot), SkydiveState::Unknown);
        assert!(matches!(
            plan_invoke(&snapshot, InvokeAction::StopTask),
            Err(UiError::NotInvokable { .. })
        ));
    }

    #[test]
    fn a_stop_in_the_main_window_does_not_count_for_the_task_window() {
        // Skydive.xaml has its own `Stop`; if it appears next to the pill's,
        // the pill's is still the only one in its window.
        let mut snapshot = fixtures::listening();
        window_mut(&mut snapshot, WindowKind::Main)
            .elements
            .push(button("Stop", "Stop Skydive"));
        assert_eq!(state_of(&snapshot), SkydiveState::Listening);
        let plan = plan_invoke(&snapshot, InvokeAction::StopListening).expect("planned");
        assert_eq!(snapshot.windows[plan.window_index].kind, WindowKind::Task);
    }

    // --- privacy -----------------------------------------------------------------

    #[test]
    fn task_text_never_reaches_a_snapshot_a_report_or_their_debug_output() {
        let snapshot = fixtures::task_running(SECRET_TITLE);
        let report = evaluate_snapshot(&snapshot);
        let mut everything = format!("{snapshot:?}\n{report:?}\n{}", report.reason);
        for item in &report.evidence {
            everything.push_str(item);
            everything.push('\n');
        }
        for action in [
            InvokeAction::StartListening,
            InvokeAction::StopListening,
            InvokeAction::StopTask,
        ] {
            everything.push_str(&format!("{:?}\n", plan_invoke(&snapshot, action)));
            if let Err(error) = plan_invoke(&snapshot, action) {
                everything.push_str(&error.to_string());
            }
        }
        assert!(!everything.contains(SECRET_TITLE), "{everything}");
        for word in SECRET_TITLE.split(' ') {
            assert!(!everything.contains(word), "leaked {word:?}: {everything}");
        }
    }

    #[test]
    fn only_fixed_interface_strings_survive_as_names() {
        let kept = UiElementSnapshot::from_raw(RawElement {
            name: "  Stop Skydive ".to_string(),
            ..RawElement::default()
        });
        assert_eq!(kept.name, "Stop Skydive");
        assert_eq!(kept.name_kind, NameKind::Known);

        let dropped = UiElementSnapshot::from_raw(RawElement {
            name: SECRET_TITLE.to_string(),
            automation_id: "free text with spaces".to_string(),
            class_name: "C:\\Users\\someone\\file.txt".to_string(),
            ..RawElement::default()
        });
        assert_eq!(dropped.name, "");
        assert_eq!(dropped.name_kind, NameKind::Redacted);
        assert_eq!(dropped.automation_id, None);
        assert_eq!(dropped.class_name, None);

        let empty = UiElementSnapshot::from_raw(RawElement::default());
        assert_eq!(empty.name_kind, NameKind::Empty);
        assert_eq!(empty.title_kind(), TitleKind::Empty);
    }

    #[test]
    fn title_kinds() {
        assert_eq!(
            text("Title", "Listening").title_kind(),
            TitleKind::Listening
        );
        assert_eq!(
            text("Title", "Voice paused").title_kind(),
            TitleKind::VoiceStatus
        );
        assert_eq!(
            text("Title", SECRET_TITLE).title_kind(),
            TitleKind::OtherTask
        );
        // Case and spacing variants are not "Listening".
        assert_eq!(
            text("Title", "listening").title_kind(),
            TitleKind::OtherTask
        );
        assert_eq!(
            text("Title", "Listening…").title_kind(),
            TitleKind::OtherTask
        );
    }

    #[test]
    fn automation_ids_round_trip_and_are_case_sensitive() {
        for element in SkydiveElement::ALL {
            assert_eq!(
                SkydiveElement::from_automation_id(element.automation_id()),
                Some(element)
            );
        }
        assert_eq!(SkydiveElement::from_automation_id("mic"), None);
        assert_eq!(SkydiveElement::from_automation_id("StopHelp"), None);
        assert_eq!(SkydiveElement::from_automation_id(""), None);
    }

    // --- invoke planning -----------------------------------------------------------

    fn planned_element(snapshot: &UiSnapshot, action: InvokeAction) -> SkydiveElement {
        let plan = plan_invoke(snapshot, action).expect("planned");
        let window = &snapshot.windows[plan.window_index];
        assert_eq!(window.kind, action.window());
        window.elements[plan.element_index]
            .known_element()
            .expect("known element")
    }

    fn planned_composer_stop(snapshot: &UiSnapshot) -> SkydiveElement {
        let plan = plan_invoke(snapshot, InvokeAction::StopTask).expect("composer stop planned");
        let window = &snapshot.windows[plan.window_index];
        assert_eq!(window.kind, WindowKind::Main);
        window.elements[plan.element_index]
            .known_element()
            .expect("known element")
    }

    #[test]
    fn start_is_planned_only_from_idle_and_targets_the_mic() {
        assert_eq!(
            planned_element(&fixtures::idle(), InvokeAction::StartListening),
            SkydiveElement::Mic
        );
        for other in [
            fixtures::listening(),
            fixtures::task_running(SECRET_TITLE),
            fixtures::standby(),
        ] {
            assert!(matches!(
                plan_invoke(&other, InvokeAction::StartListening),
                Err(UiError::PreconditionFailed { .. })
            ));
        }
    }

    #[test]
    fn stop_listening_is_planned_only_from_listening_and_targets_the_pill_stop() {
        assert_eq!(
            planned_element(&fixtures::listening(), InvokeAction::StopListening),
            SkydiveElement::Stop
        );
        for other in [fixtures::idle(), fixtures::task_running(SECRET_TITLE)] {
            assert!(matches!(
                plan_invoke(&other, InvokeAction::StopListening),
                Err(UiError::PreconditionFailed { .. })
            ));
        }
        // A pill that says "Listening" without the capture session is not the
        // recorded layout, but stopping it is still planned (and flagged).
        let mut silent = fixtures::listening();
        silent.capture = CaptureState::Inactive;
        assert_eq!(
            planned_element(&silent, InvokeAction::StopListening),
            SkydiveElement::Stop
        );
        assert!(evaluate_snapshot(&silent).detail.unverified_rule);
        // An unreadable or blocked UI plans nothing.
        let mut unreadable = fixtures::listening();
        unreadable.complete = false;
        assert!(matches!(
            plan_invoke(&unreadable, InvokeAction::StopListening),
            Err(UiError::PreconditionFailed { .. })
        ));
    }

    #[test]
    fn stop_task_is_planned_whenever_the_pill_has_one_usable_stop() {
        assert_eq!(
            planned_element(
                &fixtures::task_running(SECRET_TITLE),
                InvokeAction::StopTask
            ),
            SkydiveElement::Stop
        );
        // An explicit stop also works while listening or in a voice state
        // that is otherwise not handled.
        assert_eq!(
            planned_element(&fixtures::listening(), InvokeAction::StopTask),
            SkydiveElement::Stop
        );
        let mut paused = fixtures::listening();
        paused.capture = CaptureState::Inactive;
        *element_mut(&mut paused, WindowKind::Task, SkydiveElement::Title) =
            text("Title", "Voice unavailable");
        assert_eq!(state_of(&paused), SkydiveState::Unknown);
        assert_eq!(
            planned_element(&paused, InvokeAction::StopTask),
            SkydiveElement::Stop
        );
    }

    #[test]
    fn stop_task_is_refused_without_a_unique_usable_pill_stop() {
        assert!(matches!(
            plan_invoke(&fixtures::idle(), InvokeAction::StopTask),
            Err(UiError::ElementMissing { .. })
        ));

        let mut two_stops = fixtures::task_running(SECRET_TITLE);
        window_mut(&mut two_stops, WindowKind::Task)
            .elements
            .push(button("Stop", "Stop Skydive"));
        assert!(matches!(
            plan_invoke(&two_stops, InvokeAction::StopTask),
            Err(UiError::ElementAmbiguous { matches: 2, .. })
        ));

        let mut disabled = fixtures::task_running(SECRET_TITLE);
        element_mut(&mut disabled, WindowKind::Task, SkydiveElement::Stop).is_enabled = Some(false);
        assert!(matches!(
            plan_invoke(&disabled, InvokeAction::StopTask),
            Err(UiError::NotInvokable { .. })
        ));

        let mut incomplete = fixtures::task_running(SECRET_TITLE);
        incomplete.complete = false;
        assert!(matches!(
            plan_invoke(&incomplete, InvokeAction::StopTask),
            Err(UiError::PreconditionFailed { .. })
        ));

        let mut two_pills = fixtures::task_running(SECRET_TITLE);
        let copy = two_pills.windows[1].clone();
        two_pills.windows.push(copy);
        assert!(matches!(
            plan_invoke(&two_pills, InvokeAction::StopTask),
            Err(UiError::ElementAmbiguous { .. })
        ));
    }

    #[test]
    fn nothing_is_planned_through_the_integrity_barrier_or_for_another_user() {
        let blocked = fixtures::blocked_by_integrity(true, CaptureState::Active);
        for action in [
            InvokeAction::StartListening,
            InvokeAction::StopListening,
            InvokeAction::StopTask,
        ] {
            assert!(matches!(
                plan_invoke(&blocked, action),
                Err(UiError::Blocked(_))
            ));
        }

        let mut other_user = fixtures::listening();
        other_user.integrity.same_user = Some(false);
        assert!(matches!(
            plan_invoke(&other_user, InvokeAction::StopTask),
            Err(UiError::Blocked(_))
        ));

        assert_eq!(
            plan_invoke(&UiSnapshot::not_running(), InvokeAction::StartListening),
            Err(UiError::NotRunning)
        );
    }

    // --- reading without UI Automation -------------------------------------

    #[test]
    fn a_read_that_skipped_uia_behind_the_barrier_is_blocked_and_fails_closed() {
        for (task_visible, capture) in [
            (false, CaptureState::Inactive),
            (true, CaptureState::Active),
            (true, CaptureState::Unknown),
        ] {
            let skipped = fixtures::blocked_without_uia(task_visible, capture);
            assert!(skipped
                .windows
                .iter()
                .all(|window| window.elements.is_empty()));
            let report = evaluate_snapshot(&skipped);
            // Exactly what the slow read through UI Automation reported.
            let walked = evaluate_snapshot(&fixtures::blocked_by_integrity(task_visible, capture));
            assert_eq!(report.state, SkydiveState::Unknown);
            assert!(report.detail.uipi_blocked);
            assert_eq!(report.detail.has_task_window, task_visible);
            assert_eq!(report.detail.wasapi_capture_active, capture.active());
            assert_eq!(report.detail.xaml_elements, 0);
            assert_eq!(report.state, walked.state);
            assert_eq!(report.detail, walked.detail);
            assert_eq!(report.reason, walked.reason);
            for action in [
                InvokeAction::StartListening,
                InvokeAction::StopListening,
                InvokeAction::StopTask,
            ] {
                assert!(matches!(
                    plan_invoke(&skipped, action),
                    Err(UiError::Blocked(_))
                ));
            }
        }
    }

    #[test]
    fn the_element_cap_marks_a_larger_window_as_cut_off() {
        assert_eq!(kept_elements(0), (0, false));
        assert_eq!(kept_elements(6), (6, false));
        assert_eq!(kept_elements(MAX_UIA_ELEMENTS), (MAX_UIA_ELEMENTS, false));
        assert_eq!(
            kept_elements(MAX_UIA_ELEMENTS + 1),
            (MAX_UIA_ELEMENTS, true)
        );
        assert_eq!(kept_elements(1500), (MAX_UIA_ELEMENTS, true));
    }

    #[test]
    fn every_known_transition_changes_the_light_signal() {
        let signal = LightSignal::from_snapshot;
        let not_running = signal(&UiSnapshot::not_running());
        let standby = signal(&fixtures::standby());
        let idle = signal(&fixtures::idle());
        let listening = signal(&fixtures::listening());
        let task = signal(&fixtures::task_running(SECRET_TITLE));

        assert!(!not_running.process_present());
        assert!(standby.process_present() && !standby.has_main_window());
        assert!(idle.has_main_window() && !idle.has_task_window());
        assert_eq!(idle.capture_active(), Some(false));
        assert!(listening.has_task_window());
        assert_eq!(listening.capture_active(), Some(true));

        let all = [&not_running, &standby, &idle, &listening, &task];
        for (index, first) in all.iter().enumerate() {
            for second in &all[index + 1..] {
                assert_ne!(first, second);
            }
        }
        // The same UI read twice is no change, whatever the process order.
        assert_eq!(idle, signal(&fixtures::idle()));
        let mut reordered = fixtures::idle();
        reordered.process_ids = vec![9, 3];
        let mut sorted = fixtures::idle();
        sorted.process_ids = vec![3, 9];
        assert_eq!(signal(&reordered), signal(&sorted));
        // The signal carries no element and therefore no text at all.
        assert!(!format!("{task:?}").contains(SECRET_TITLE));
    }

    #[test]
    fn errors_describe_the_element_without_any_element_text() {
        let missing = UiError::ElementMissing {
            element: SkydiveElement::Mic,
            why: "not present".to_string(),
        };
        assert_eq!(missing.to_string(), "Mic button not found: not present");
        let refused = UiError::PreconditionFailed {
            action: InvokeAction::StopListening,
            why: "the observed state is idle".to_string(),
        };
        assert!(refused.to_string().starts_with("refused to stop listening"));
    }

    #[test]
    fn stop_only_task_predicate_matches_only_stop_only_frames_without_task_evidence() {
        let untitled_pill = |capture: CaptureState| {
            let mut snap = fixtures::listening();
            snap.capture = capture;
            snap.windows[1]
                .elements
                .retain(|element| element.automation_id.as_deref() != Some("Title"));
            snap
        };
        let empty_title_pill = |capture: CaptureState| {
            let mut snap = fixtures::task_running("");
            snap.capture = capture;
            snap
        };
        let composer_stop = |capture: CaptureState| {
            let mut snap = fixtures::composer_work_starting();
            snap.capture = capture;
            snap
        };
        let composer_close = |capture: CaptureState| {
            let mut snap = fixtures::idle();
            snap.capture = capture;
            snap.windows[0]
                .elements
                .retain(|element| element.automation_id.as_deref() != Some("Mic"));
            snap.windows[0]
                .elements
                .push(UiElementSnapshot::from_raw(RawElement {
                    name: COMPOSER_CLOSE_NAME.to_string(),
                    automation_id: "Close".to_string(),
                    class_name: "Button".to_string(),
                    framework_id: XAML_FRAMEWORK_ID.to_string(),
                    control_type: 50000,
                    is_enabled: Some(true),
                    is_offscreen: Some(false),
                    is_invokable: Some(true),
                }));
            snap
        };
        let composer_mic_stop =
            |capture: CaptureState| fixtures::composer_voice("Stop Skydive", capture);

        for capture in [
            CaptureState::Inactive,
            CaptureState::NoSession,
            CaptureState::Unknown,
        ] {
            for (label, snap) in [
                ("untitled pill", untitled_pill(capture)),
                ("empty title pill", empty_title_pill(capture)),
                ("composer Stop", composer_stop(capture)),
                ("composer Close", composer_close(capture)),
                ("composer Mic Stop Skydive", composer_mic_stop(capture)),
            ] {
                let report = evaluate_snapshot(&snap);
                assert_eq!(
                    report.state,
                    SkydiveState::TaskRunning,
                    "{label} ({capture}) must still classify as TaskRunning"
                );
                assert!(
                    report.is_stop_only_task(),
                    "{label} ({capture}) must be flagged as stop-only TaskRunning"
                );
                assert!(
                    plan_invoke(&snap, InvokeAction::StopTask).is_ok(),
                    "{label} ({capture}) must keep StopTask invokable"
                );
            }
        }

        // Explicit running tasks (TitleKind::OtherTask) must NEVER be treated
        // as stop-only, regardless of capture state.
        let mut reasoning_pill = untitled_pill(CaptureState::Inactive);
        reasoning_pill.windows[1]
            .elements
            .push(UiElementSnapshot::from_raw(RawElement {
                name: PILL_WORK_LABEL.to_string(),
                automation_id: String::new(),
                class_name: "TextBlock".to_string(),
                framework_id: XAML_FRAMEWORK_ID.to_string(),
                control_type: 50020,
                is_enabled: Some(true),
                is_offscreen: Some(false),
                is_invokable: Some(false),
            }));
        let mut composer_with_work_pill = fixtures::composer_work_starting();
        let mut work_pill = fixtures::task_running_without_title(SECRET_TITLE)
            .windows
            .into_iter()
            .find(|window| window.kind == WindowKind::Task)
            .expect("task pill");
        work_pill
            .elements
            .retain(|element| element.automation_id.as_deref() != Some("Stop"));
        composer_with_work_pill.windows.push(work_pill);

        for (label, snap) in [
            (
                "redacted pill",
                fixtures::task_running_without_title(SECRET_TITLE),
            ),
            ("reasoning pill", reasoning_pill),
            ("explicit title pill", fixtures::task_running(SECRET_TITLE)),
            ("composer Stop + work pill", composer_with_work_pill),
        ] {
            let report = evaluate_snapshot(&snap);
            assert_eq!(report.state, SkydiveState::TaskRunning, "{label}");
            assert_eq!(
                report.detail.task_title,
                Some(TitleKind::OtherTask),
                "{label}"
            );
            assert!(
                !report.is_stop_only_task(),
                "{label} carries explicit task evidence and must not be stop-only"
            );
        }

        // Non-task states never match is_stop_only_task.
        for snap in [
            UiSnapshot::not_running(),
            fixtures::idle(),
            fixtures::listening(),
            fixtures::composer_voice("Cancel voice connection", CaptureState::Inactive),
            fixtures::composer_voice("Starting voice…", CaptureState::Inactive),
            fixtures::blocked_by_integrity(false, CaptureState::Inactive),
        ] {
            assert!(!evaluate_snapshot(&snap).is_stop_only_task());
        }
    }
}
