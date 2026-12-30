//! One user-facing status for the whole bridge: a six-colour visual state,
//! a one-sentence answer to "what happens if I press the button now?", and a
//! plain-Japanese reason whenever a press deliberately did nothing.
//!
//! Everything here is a pure function of facts the engine and the target
//! already observed. Nothing is guessed: an unreadable Skydive state is shown
//! as "needs attention", never as "ready".
//!
//! [`plan_single_press`] is the single decision table for a lower-button
//! single press. The engine executes it and [`derive_bridge_status`] words
//! it, so the sentence shown to the user and the action taken cannot drift
//! apart.

use crate::target::{ListeningState, SkydiveState};
use crate::tr;

/// The six user-facing states (one colour each).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BridgeVisualState {
    /// Green: ready; a press starts talking to Skydive.
    Ready,
    /// Blue: Skydive is listening; a press stops it.
    Listening,
    /// Purple: Skydive is working on a task.
    TaskRunning,
    /// Grey: nothing will happen (no receiver, paused, or button control off).
    Inactive,
    /// Yellow: exactly one thing needs the user's attention.
    NeedsAttention,
    /// Red: a listening stop could not be confirmed (usage-quota protection).
    StopUnconfirmedAlert,
}

impl BridgeVisualState {
    /// Every state, in display order.
    pub const ALL: [Self; 6] = [
        Self::Ready,
        Self::Listening,
        Self::TaskRunning,
        Self::Inactive,
        Self::NeedsAttention,
        Self::StopUnconfirmedAlert,
    ];

    /// Stable machine-readable key (for CSS classes, icon names, JSON).
    pub const fn key(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Listening => "listening",
            Self::TaskRunning => "task_running",
            Self::Inactive => "inactive",
            Self::NeedsAttention => "needs_attention",
            Self::StopUnconfirmedAlert => "stop_unconfirmed_alert",
        }
    }

    /// Colour name of the state.
    pub const fn color_name(self) -> &'static str {
        match self {
            Self::Ready => "green",
            Self::Listening => "blue",
            Self::TaskRunning => "purple",
            Self::Inactive => "gray",
            Self::NeedsAttention => "yellow",
            Self::StopUnconfirmedAlert => "red",
        }
    }

    /// Suggested sRGB colour (`0xRRGGBB`) for icons and badges.
    pub const fn rgb(self) -> u32 {
        match self {
            Self::Ready => 0x22C55E,
            Self::Listening => 0x3B82F6,
            Self::TaskRunning => 0xA855F7,
            Self::Inactive => 0x9CA3AF,
            Self::NeedsAttention => 0xEAB308,
            Self::StopUnconfirmedAlert => 0xEF4444,
        }
    }

    /// Short Japanese label of the state.
    pub fn label_ja(self) -> &'static str {
        match self {
            Self::Ready => tr!("準備 OK", "Ready"),
            Self::Listening => tr!("Skydive が聞いています", "Skydive is listening"),
            Self::TaskRunning => tr!("Skydive が作業中", "Skydive is working"),
            Self::Inactive => tr!("停止中", "Inactive"),
            Self::NeedsAttention => tr!("確認が必要", "Needs attention"),
            Self::StopUnconfirmedAlert => tr!(
                "聞き取りの停止を確認できません",
                "Couldn't confirm that listening stopped"
            ),
        }
    }
}

/// Whether a lower-button press arriving right now could be acted on, judged
/// only from the receiver side (before looking at Skydive).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PressReadiness {
    /// The master switch is off (paused).
    Paused,
    /// No receiver is connected.
    NoReceiver,
    /// More than one receiver is connected; presses cannot be attributed.
    MultipleReceivers,
    /// The receiver (or transmitter) is switched off.
    ButtonControlOff,
    /// The lower-button short press is not verified for this receiver.
    CapabilityUnverified,
    /// Transmitters are visible but the press cannot be attributed to one.
    AmbiguousTransmitter,
    /// A press would pass attribution and the mode gate.
    Ready,
}

/// What a lower-button single press does, decided from the target state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PressPlan {
    /// Start listening (the target launches itself first when not running).
    StartListening,
    /// Stop listening.
    StopListening,
    /// Stop the running task.
    StopTask,
    /// Do nothing, for the given reason.
    Nothing(NoActionReason),
}

/// The single decision table for a lower-button single press.
///
/// * a running task with smart single press on -> stop the task;
/// * otherwise listening on -> stop, off -> start, unknown -> nothing.
///
/// A running task hides the listening state, so with smart single press off
/// a press during a task does nothing.
pub const fn plan_single_press(
    listening: ListeningState,
    task_running: bool,
    smart_single_press: bool,
) -> PressPlan {
    if task_running && smart_single_press {
        return PressPlan::StopTask;
    }
    match listening {
        ListeningState::On => PressPlan::StopListening,
        ListeningState::Off => PressPlan::StartListening,
        ListeningState::Unknown => {
            if task_running {
                PressPlan::Nothing(NoActionReason::TaskRunningSmartPressOff)
            } else {
                PressPlan::Nothing(NoActionReason::TargetStateUnknown)
            }
        }
    }
}

/// Why a button press deliberately did nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoActionReason {
    /// The master switch is off.
    Paused,
    /// More than one receiver is connected.
    MultipleReceivers,
    /// Button control is switched off for this receiver / transmitter.
    ButtonControlOff,
    /// The short press is not verified for this receiver.
    CapabilityUnverified,
    /// The press cannot be attributed to one transmitter.
    AmbiguousTransmitter,
    /// The attribution changed between the press and the action.
    AttributionLost,
    /// The target's state could not be read.
    TargetStateUnknown,
    /// A task is running and smart single press is off.
    TaskRunningSmartPressOff,
    /// A task stop was requested but no task is running.
    NoTaskRunning,
    /// The button is never used for AI actions (upper button, long press).
    UnsupportedButton,
    /// The target refused the operation and nothing was performed. Callers
    /// that know more (dry-run, missing launch shortcut) narrow this down
    /// with [`NoActionReason::refine_target_refusal`].
    TargetRefused,
    /// Dry-run mode: operations are only logged, never performed.
    DryRun,
    /// Skydive is not running and no launch shortcut is configured.
    LaunchShortcutMissing,
    /// Skydive could not be operated because Windows refused the UI access
    /// (UIPI integrity barrier): the user has to confirm the elevated helper
    /// with the "enable Skydive control" button first.
    SkydivePermissionRequired,
}

/// Plain-Japanese message returned whenever Skydive operations are blocked by
/// the UIPI permission wall (the elevated helper is not connected).
pub const SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA: &str =
    "Skydive に接続していません（画面の「Skydive に接続…」を押してください）";

/// [`SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA`] in the current display language.
pub fn skydive_permission_required_message() -> &'static str {
    tr!(
        SKYDIVE_PERMISSION_REQUIRED_MESSAGE_JA,
        "Not connected to Skydive (click \"Connect to Skydive…\" in the window)"
    )
}

impl NoActionReason {
    /// Every reason.
    pub const ALL: [Self; 14] = [
        Self::Paused,
        Self::MultipleReceivers,
        Self::ButtonControlOff,
        Self::CapabilityUnverified,
        Self::AmbiguousTransmitter,
        Self::AttributionLost,
        Self::TargetStateUnknown,
        Self::TaskRunningSmartPressOff,
        Self::NoTaskRunning,
        Self::UnsupportedButton,
        Self::TargetRefused,
        Self::DryRun,
        Self::LaunchShortcutMissing,
        Self::SkydivePermissionRequired,
    ];

    /// Narrow [`NoActionReason::TargetRefused`] down to the concrete cause
    /// when the caller knows it; every other reason is returned unchanged.
    ///
    /// `skydive` is the state the target saw before it refused.
    /// `permission_required` is true when the UI was out of reach because of
    /// the UIPI integrity barrier (no operation could be attempted at all).
    pub const fn refine_target_refusal(
        self,
        dry_run: bool,
        skydive: SkydiveState,
        launch_shortcut_configured: bool,
        permission_required: bool,
    ) -> Self {
        if !matches!(self, Self::TargetRefused) {
            return self;
        }
        if dry_run {
            return Self::DryRun;
        }
        if permission_required {
            return Self::SkydivePermissionRequired;
        }
        match skydive {
            SkydiveState::NotRunning if !launch_shortcut_configured => Self::LaunchShortcutMissing,
            SkydiveState::Unknown => Self::TargetStateUnknown,
            _ => Self::TargetRefused,
        }
    }

    /// Stable machine-readable key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Paused => "paused",
            Self::MultipleReceivers => "multiple_receivers",
            Self::ButtonControlOff => "button_control_off",
            Self::CapabilityUnverified => "capability_unverified",
            Self::AmbiguousTransmitter => "ambiguous_transmitter",
            Self::AttributionLost => "attribution_lost",
            Self::TargetStateUnknown => "target_state_unknown",
            Self::TaskRunningSmartPressOff => "task_running_smart_press_off",
            Self::NoTaskRunning => "no_task_running",
            Self::UnsupportedButton => "unsupported_button",
            Self::TargetRefused => "target_refused",
            Self::DryRun => "dry_run",
            Self::LaunchShortcutMissing => "launch_shortcut_missing",
            Self::SkydivePermissionRequired => "skydive_permission_required",
        }
    }

    /// One plain-Japanese sentence telling the user that the press was seen
    /// and why nothing was done.
    pub fn message_ja(self) -> &'static str {
        match self {
            Self::Paused => tr!(
                "何もしませんでした（一時停止中です）",
                "Nothing happened: the app is paused"
            ),
            Self::MultipleReceivers => {
                tr!(
                    "何もしませんでした（受信機が複数つながっています）",
                    "Nothing happened: more than one receiver is connected, and the app can't tell them apart"
                )
            }
            Self::ButtonControlOff => {
                tr!(
                    "何もしませんでした（「下ボタンで操作する」がオフです）",
                    "Nothing happened: \"Use the lower button\" is off"
                )
            }
            Self::CapabilityUnverified => {
                tr!(
                    "何もしませんでした（この受信機での動作は未確認です）",
                    "Nothing happened: the lower button hasn't been verified on this receiver"
                )
            }
            Self::AmbiguousTransmitter => {
                tr!(
                    "何もしませんでした（どのマイクか特定できません）",
                    "Nothing happened: the app couldn't tell which mic was pressed"
                )
            }
            Self::AttributionLost => {
                tr!(
                    "何もしませんでした（直後に接続の状態が変わりました）",
                    "Nothing happened: the connection changed just then"
                )
            }
            Self::TargetStateUnknown => {
                tr!(
                    "何もしませんでした（Skydive の状態を読めませんでした）",
                    "Nothing happened: Skydive's state couldn't be read"
                )
            }
            Self::TaskRunningSmartPressOff => {
                tr!(
                    "Skydive が作業中のため、何もしませんでした（「作業中の1回押しで停止」がオフです）",
                    "Nothing happened: Skydive is working (\"Press once to stop a task\" is off)"
                )
            }
            Self::NoTaskRunning => tr!(
                "何もしませんでした（止める作業がありません）",
                "Nothing happened: there was no task to stop"
            ),
            Self::UnsupportedButton => {
                tr!(
                    "何もしませんでした（Skydive の操作に使わないボタンです）",
                    "Nothing happened: this button isn't used by the app"
                )
            }
            Self::TargetRefused => {
                tr!(
                    "何もしませんでした（Skydive を操作できない状態でした）",
                    "Nothing happened: Skydive wasn't ready"
                )
            }
            Self::DryRun => {
                tr!(
                    "何もしませんでした（お試しモードの Dry-Run 中です）",
                    "Nothing happened: dry run is on (a test mode that doesn't control anything)"
                )
            }
            Self::LaunchShortcutMissing => {
                tr!(
                    "Skydive が起動していないため、何もしませんでした（起動ショートカットも未設定です）",
                    "Nothing happened: Skydive isn't running and no launch shortcut is set"
                )
            }
            Self::SkydivePermissionRequired => skydive_permission_required_message(),
        }
    }
}

/// Kind of feedback for one button press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FeedbackKind {
    /// The requested operation happened and was confirmed.
    Done,
    /// The press was seen and deliberately nothing was done.
    NothingDone,
    /// An operation was attempted but could not be confirmed.
    Warning,
}

/// What to tell the user about one button press. Every press produces one,
/// including presses that did nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PressFeedback {
    /// Kind of feedback.
    pub kind: FeedbackKind,
    /// The typed reason when nothing was done.
    pub reason: Option<NoActionReason>,
    /// One plain-Japanese sentence for the user.
    pub message_ja: String,
}

impl PressFeedback {
    /// Feedback for a confirmed operation.
    pub fn done(message_ja: impl Into<String>) -> Self {
        Self {
            kind: FeedbackKind::Done,
            reason: None,
            message_ja: message_ja.into(),
        }
    }

    /// Feedback for a press that deliberately did nothing.
    pub fn nothing_done(reason: NoActionReason) -> Self {
        Self {
            kind: FeedbackKind::NothingDone,
            reason: Some(reason),
            message_ja: reason.message_ja().to_string(),
        }
    }

    /// Feedback for an operation that could not be confirmed.
    pub fn warning(message_ja: impl Into<String>) -> Self {
        Self {
            kind: FeedbackKind::Warning,
            reason: None,
            message_ja: message_ja.into(),
        }
    }
}

/// What the next lower-button press will do, as shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NextPress {
    /// Start listening.
    StartListening,
    /// Bring Skydive up with the configured shortcut, then start listening.
    LaunchAndStartListening,
    /// Stop listening.
    StopListening,
    /// Stop the running task.
    StopTask,
    /// Nothing will happen.
    Nothing,
}

/// The single thing the user is asked to do in the yellow state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Attention {
    /// Unplug the extra receiver.
    DisconnectExtraReceiver,
    /// The short press is not verified for this receiver.
    UnverifiedReceiver,
    /// Transmitters are visible but presses cannot be attributed.
    AmbiguousTransmitter,
    /// Skydive is not on screen and no launch shortcut is configured.
    ConfigureLaunchShortcut,
    /// Skydive's state cannot be read.
    SkydiveStateUnknown,
    /// Confirm the elevated helper (the "Skydive に接続…" button) so Skydive
    /// can be operated past the UIPI integrity barrier.
    AllowSkydiveControl,
}

/// Facts from which the status is derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusFacts {
    /// Receiver-side readiness (from the engine).
    pub readiness: PressReadiness,
    /// Observed Skydive state.
    pub skydive: SkydiveState,
    /// Whether a Skydive launch shortcut is configured.
    pub launch_shortcut_configured: bool,
    /// Whether smart single press is on.
    pub smart_single_press: bool,
    /// Whether the target is in dry-run (read and log only).
    pub dry_run: bool,
    /// Whether an unconfirmed listening stop is still outstanding.
    pub stop_unconfirmed: bool,
    /// Whether Skydive operations are blocked by the UIPI permission wall
    /// (Windows refused UI access and the elevated helper is not connected).
    pub skydive_permission_required: bool,
    /// Measured WASAPI state of Skydive's microphone capture
    /// (`Some(true)` = capture session active, `Some(false)` = not active,
    /// `None` = not observed / unknown).
    pub skydive_mic_active: Option<bool>,
}

/// The unified status shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeStatus {
    /// Visual state (colour).
    pub state: BridgeVisualState,
    /// Short headline (what is going on).
    pub headline_ja: String,
    /// One sentence: what happens if the lower button is pressed now.
    pub next_press_ja: String,
    /// The same answer as a type.
    pub next_press: NextPress,
    /// The one thing to do, when the state is yellow.
    pub attention: Option<Attention>,
    /// Whether Skydive operations are blocked by the UIPI permission wall
    /// (carried through from [`StatusFacts::skydive_permission_required`]).
    pub skydive_permission_required: bool,
    /// Measured WASAPI state of Skydive's microphone capture, carried through
    /// from [`StatusFacts::skydive_mic_active`].
    pub skydive_mic_active: Option<bool>,
}

impl BridgeStatus {
    fn new(
        state: BridgeVisualState,
        headline_ja: &str,
        next_press: NextPress,
        next_press_ja: &str,
        attention: Option<Attention>,
    ) -> Self {
        Self {
            state,
            headline_ja: headline_ja.to_string(),
            next_press_ja: next_press_ja.to_string(),
            next_press,
            attention,
            skydive_permission_required: false,
            skydive_mic_active: None,
        }
    }

    /// Headline and next-press sentence joined for tooltips.
    pub fn tooltip_ja(&self) -> String {
        format!("{} — {}", self.headline_ja, self.next_press_ja)
    }
}

fn nothing_happens() -> &'static str {
    tr!(
        "いま下ボタンを押しても何も起きません",
        "Pressing the lower button does nothing right now"
    )
}

/// Derive the unified status from observed facts.
///
/// Priority: an outstanding unconfirmed stop (red) first, then receiver-side
/// blockers, then dry-run, then the Skydive state through
/// [`plan_single_press`].
pub fn derive_bridge_status(facts: &StatusFacts) -> BridgeStatus {
    let mut status = derive_bridge_core(facts);
    status.skydive_permission_required = facts.skydive_permission_required;
    status.skydive_mic_active = facts.skydive_mic_active;
    status
}

fn derive_bridge_core(facts: &StatusFacts) -> BridgeStatus {
    use BridgeVisualState as V;

    if facts.stop_unconfirmed {
        return BridgeStatus::new(
            V::StopUnconfirmedAlert,
            tr!("聞き取りの停止を確認できませんでした", "Couldn't confirm that listening stopped"),
            NextPress::Nothing,
            tr!(
                "Skydive の画面で、停止しているか確認してください（利用枠を消費し続けるおそれがあります）",
                "Check in the Skydive window that listening has stopped (it may still be using your quota)"
            ),
            None,
        );
    }

    match facts.readiness {
        PressReadiness::Paused => {
            return BridgeStatus::new(
                V::Inactive,
                tr!("一時停止中です", "Paused"),
                NextPress::Nothing,
                nothing_happens(),
                None,
            );
        }
        PressReadiness::NoReceiver => {
            return BridgeStatus::new(
                V::Inactive,
                tr!("受信機が見つかりません", "No receiver found"),
                NextPress::Nothing,
                tr!(
                    "受信機を PC につなぐと使えます",
                    "Connect the receiver to your PC to get started"
                ),
                None,
            );
        }
        PressReadiness::ButtonControlOff => {
            return BridgeStatus::new(
                V::Inactive,
                tr!("下ボタン操作は一時停止中です", "Lower-button control is paused"),
                NextPress::Nothing,
                tr!(
                    "いま下ボタンを押しても何も起きません（マイクは普通のマイクとして使えます）",
                    "Pressing the lower button does nothing right now (the mic still works as a normal mic)"
                ),
                None,
            );
        }
        PressReadiness::MultipleReceivers => {
            return BridgeStatus::new(
                V::NeedsAttention,
                tr!("受信機が複数つながっています", "More than one receiver is connected"),
                NextPress::Nothing,
                tr!(
                    "受信機を1台だけにすると使えます（いま押しても何も起きません）",
                    "Connect only one receiver to use the lower button (pressing it does nothing for now)"
                ),
                Some(Attention::DisconnectExtraReceiver),
            );
        }
        PressReadiness::CapabilityUnverified => {
            return BridgeStatus::new(
                V::NeedsAttention,
                tr!(
                    "この受信機では下ボタンの動作が未確認です",
                    "The lower button hasn't been verified on this receiver"
                ),
                NextPress::Nothing,
                nothing_happens(),
                Some(Attention::UnverifiedReceiver),
            );
        }
        PressReadiness::AmbiguousTransmitter => {
            return BridgeStatus::new(
                V::NeedsAttention,
                tr!(
                    "どのマイクが押されたか特定できません",
                    "Can't tell which mic was pressed"
                ),
                NextPress::Nothing,
                nothing_happens(),
                Some(Attention::AmbiguousTransmitter),
            );
        }
        PressReadiness::Ready => {}
    }

    if facts.dry_run {
        return BridgeStatus::new(
            V::Inactive,
            tr!("お試しモードです", "Dry run is on"),
            NextPress::Nothing,
            tr!(
                "いま下ボタンを押しても実際には操作しません（記録だけ行います）",
                "Presses are only logged right now. Nothing is actually controlled"
            ),
            None,
        );
    }

    if facts.skydive_permission_required {
        return BridgeStatus::new(
            V::NeedsAttention,
            tr!("Skydive に接続していません", "Not connected to Skydive"),
            NextPress::Nothing,
            tr!(
                "「Skydive に接続…」を押すと使えます（いま下ボタンを押しても何も起きません）",
                "Choose \"Connect to Skydive…\" to use the lower button (pressing it does nothing for now)"
            ),
            Some(Attention::AllowSkydiveControl),
        );
    }

    let plan = plan_single_press(
        facts.skydive.listening_state(),
        facts.skydive.is_task_running(),
        facts.smart_single_press,
    );
    match plan {
        PressPlan::StopTask => BridgeStatus::new(
            V::TaskRunning,
            tr!("Skydive が作業中です", "Skydive is working"),
            NextPress::StopTask,
            tr!("下ボタンを押すと作業を止めます", "Press the lower button to stop the task"),
            None,
        ),
        PressPlan::StopListening => BridgeStatus::new(
            V::Listening,
            tr!("Skydive が聞いています", "Skydive is listening"),
            NextPress::StopListening,
            tr!("下ボタンを押すと聞き取りを止めます", "Press the lower button to stop listening"),
            None,
        ),
        PressPlan::StartListening => {
            if facts.skydive == SkydiveState::NotRunning {
                if facts.launch_shortcut_configured {
                    BridgeStatus::new(
                        V::Ready,
                        tr!("準備 OK", "Ready"),
                        NextPress::LaunchAndStartListening,
                        tr!(
                            "下ボタンを押すと Skydive を呼び出して聞き取りを始めます",
                            "Press the lower button to open Skydive and start listening"
                        ),
                        None,
                    )
                } else {
                    BridgeStatus::new(
                        V::NeedsAttention,
                        tr!("Skydive が画面に出ていません", "Skydive isn't on screen"),
                        NextPress::Nothing,
                        tr!(
                            "起動ショートカットを設定すると使えます（いま押しても何も起きません）",
                            "Set a launch shortcut to open Skydive (pressing the lower button does nothing for now)"
                        ),
                        Some(Attention::ConfigureLaunchShortcut),
                    )
                }
            } else {
                BridgeStatus::new(
                    V::Ready,
                    tr!("準備 OK", "Ready"),
                    NextPress::StartListening,
                    tr!("下ボタンを押すと Skydive に話しかけられます", "Press the lower button to talk to Skydive"),
                    None,
                )
            }
        }
        PressPlan::Nothing(NoActionReason::TaskRunningSmartPressOff) => BridgeStatus::new(
            V::TaskRunning,
            tr!("Skydive が作業中です", "Skydive is working"),
            NextPress::Nothing,
            tr!(
                "作業中は下ボタンを押しても何も起きません（「作業中の1回押しで停止」がオフです）",
                "The lower button does nothing while Skydive is working (\"Press once to stop a task\" is off)"
            ),
            None,
        ),
        PressPlan::Nothing(_) => BridgeStatus::new(
            V::NeedsAttention,
            tr!("Skydive の状態を読めません", "Can't read Skydive's state"),
            NextPress::Nothing,
            tr!(
                "状態が分かるまで、下ボタンを押しても何も起きません",
                "The lower button does nothing until the state can be read"
            ),
            Some(Attention::SkydiveStateUnknown),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKYDIVE_STATES: [SkydiveState; 5] = [
        SkydiveState::NotRunning,
        SkydiveState::IdleNotListening,
        SkydiveState::Listening,
        SkydiveState::TaskRunning,
        SkydiveState::Unknown,
    ];

    fn ready(skydive: SkydiveState) -> StatusFacts {
        StatusFacts {
            readiness: PressReadiness::Ready,
            skydive,
            launch_shortcut_configured: true,
            smart_single_press: true,
            dry_run: false,
            stop_unconfirmed: false,
            skydive_permission_required: false,
            skydive_mic_active: None,
        }
    }

    #[test]
    fn six_states_have_distinct_keys_colours_and_labels() {
        let mut keys = Vec::new();
        let mut colours = Vec::new();
        for state in BridgeVisualState::ALL {
            keys.push(state.key());
            colours.push(state.rgb());
            assert!(!state.label_ja().is_empty());
            assert!(!state.color_name().is_empty());
        }
        keys.sort_unstable();
        keys.dedup();
        colours.sort_unstable();
        colours.dedup();
        assert_eq!(keys.len(), 6);
        assert_eq!(colours.len(), 6);
    }

    #[test]
    fn single_press_decision_table() {
        use ListeningState::{Off, On, Unknown};
        assert_eq!(
            plan_single_press(Off, false, true),
            PressPlan::StartListening
        );
        assert_eq!(plan_single_press(On, false, true), PressPlan::StopListening);
        assert_eq!(plan_single_press(Unknown, true, true), PressPlan::StopTask);
        assert_eq!(
            plan_single_press(Unknown, true, false),
            PressPlan::Nothing(NoActionReason::TaskRunningSmartPressOff)
        );
        assert_eq!(
            plan_single_press(Unknown, false, true),
            PressPlan::Nothing(NoActionReason::TargetStateUnknown)
        );
        assert_eq!(
            plan_single_press(Unknown, false, false),
            PressPlan::Nothing(NoActionReason::TargetStateUnknown)
        );
    }

    #[test]
    fn ready_receiver_maps_each_skydive_state_to_its_colour() {
        let idle = derive_bridge_status(&ready(SkydiveState::IdleNotListening));
        assert_eq!(idle.state, BridgeVisualState::Ready);
        assert_eq!(idle.next_press, NextPress::StartListening);

        let listening = derive_bridge_status(&ready(SkydiveState::Listening));
        assert_eq!(listening.state, BridgeVisualState::Listening);
        assert_eq!(listening.next_press, NextPress::StopListening);

        let task = derive_bridge_status(&ready(SkydiveState::TaskRunning));
        assert_eq!(task.state, BridgeVisualState::TaskRunning);
        assert_eq!(task.next_press, NextPress::StopTask);

        let standby = derive_bridge_status(&ready(SkydiveState::NotRunning));
        assert_eq!(standby.state, BridgeVisualState::Ready);
        assert_eq!(standby.next_press, NextPress::LaunchAndStartListening);

        let unknown = derive_bridge_status(&ready(SkydiveState::Unknown));
        assert_eq!(unknown.state, BridgeVisualState::NeedsAttention);
        assert_eq!(unknown.next_press, NextPress::Nothing);
        assert_eq!(unknown.attention, Some(Attention::SkydiveStateUnknown));
    }

    #[test]
    fn standby_without_a_launch_shortcut_is_not_green() {
        let mut facts = ready(SkydiveState::NotRunning);
        facts.launch_shortcut_configured = false;
        let status = derive_bridge_status(&facts);
        assert_eq!(status.state, BridgeVisualState::NeedsAttention);
        assert_eq!(status.next_press, NextPress::Nothing);
        assert_eq!(status.attention, Some(Attention::ConfigureLaunchShortcut));
    }

    #[test]
    fn task_running_with_smart_press_off_is_purple_and_does_nothing() {
        let mut facts = ready(SkydiveState::TaskRunning);
        facts.smart_single_press = false;
        let status = derive_bridge_status(&facts);
        assert_eq!(status.state, BridgeVisualState::TaskRunning);
        assert_eq!(status.next_press, NextPress::Nothing);
    }

    #[test]
    fn receiver_side_blockers_are_never_green_whatever_skydive_does() {
        let cases = [
            (PressReadiness::Paused, BridgeVisualState::Inactive),
            (PressReadiness::NoReceiver, BridgeVisualState::Inactive),
            (
                PressReadiness::ButtonControlOff,
                BridgeVisualState::Inactive,
            ),
            (
                PressReadiness::MultipleReceivers,
                BridgeVisualState::NeedsAttention,
            ),
            (
                PressReadiness::CapabilityUnverified,
                BridgeVisualState::NeedsAttention,
            ),
            (
                PressReadiness::AmbiguousTransmitter,
                BridgeVisualState::NeedsAttention,
            ),
        ];
        for (readiness, expected) in cases {
            for skydive in SKYDIVE_STATES {
                let mut facts = ready(skydive);
                facts.readiness = readiness;
                let status = derive_bridge_status(&facts);
                assert_eq!(status.state, expected, "{readiness:?} / {skydive:?}");
                assert_eq!(
                    status.next_press,
                    NextPress::Nothing,
                    "{readiness:?} / {skydive:?}"
                );
                assert_eq!(
                    status.attention.is_some(),
                    expected == BridgeVisualState::NeedsAttention
                );
            }
        }
    }

    #[test]
    fn dry_run_is_grey_and_an_unconfirmed_stop_is_always_red() {
        for skydive in SKYDIVE_STATES {
            let mut facts = ready(skydive);
            facts.dry_run = true;
            let status = derive_bridge_status(&facts);
            assert_eq!(status.state, BridgeVisualState::Inactive);
            assert_eq!(status.next_press, NextPress::Nothing);

            facts.stop_unconfirmed = true;
            facts.readiness = PressReadiness::Paused;
            let status = derive_bridge_status(&facts);
            assert_eq!(status.state, BridgeVisualState::StopUnconfirmedAlert);
            assert!(status.tooltip_ja().contains("確認"));
        }
    }

    #[test]
    fn every_status_and_reason_has_a_non_empty_japanese_sentence() {
        for skydive in SKYDIVE_STATES {
            for smart in [true, false] {
                for shortcut in [true, false] {
                    let mut facts = ready(skydive);
                    facts.smart_single_press = smart;
                    facts.launch_shortcut_configured = shortcut;
                    let status = derive_bridge_status(&facts);
                    assert!(!status.headline_ja.is_empty());
                    assert!(!status.next_press_ja.is_empty());
                    // Green always means a press does something.
                    if status.state == BridgeVisualState::Ready {
                        assert_ne!(status.next_press, NextPress::Nothing);
                    }
                }
            }
        }
        let reasons = NoActionReason::ALL;
        let mut keys = Vec::new();
        for reason in reasons {
            if reason == NoActionReason::SkydivePermissionRequired {
                assert_eq!(
                    reason.message_ja(),
                    "Skydive に接続していません（画面の「Skydive に接続…」を押してください）"
                );
            } else {
                assert!(reason.message_ja().contains("何もしませんでした"));
            }
            keys.push(reason.key());
            let feedback = PressFeedback::nothing_done(reason);
            assert_eq!(feedback.kind, FeedbackKind::NothingDone);
            assert_eq!(feedback.reason, Some(reason));
        }
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), reasons.len());
        assert_eq!(
            NoActionReason::TargetStateUnknown.message_ja(),
            "何もしませんでした（Skydive の状態を読めませんでした）"
        );
        assert_eq!(PressFeedback::done("x").kind, FeedbackKind::Done);
        assert_eq!(PressFeedback::warning("x").kind, FeedbackKind::Warning);
    }

    #[test]
    fn a_target_refusal_is_narrowed_to_its_concrete_cause() {
        let refused = NoActionReason::TargetRefused;
        // Dry-run wins: nothing is ever performed in that mode.
        assert_eq!(
            refused.refine_target_refusal(true, SkydiveState::NotRunning, false, false),
            NoActionReason::DryRun
        );
        assert_eq!(
            refused.refine_target_refusal(false, SkydiveState::NotRunning, false, false),
            NoActionReason::LaunchShortcutMissing
        );
        assert_eq!(
            refused.refine_target_refusal(false, SkydiveState::Unknown, true, false),
            NoActionReason::TargetStateUnknown
        );
        // The UIPI permission wall narrows the refusal even when the state is unknown.
        for state in SKYDIVE_STATES {
            assert_eq!(
                refused.refine_target_refusal(false, state, true, true),
                NoActionReason::SkydivePermissionRequired
            );
        }
        assert_eq!(
            refused.refine_target_refusal(false, SkydiveState::Unknown, true, true),
            NoActionReason::SkydivePermissionRequired
        );
        // Nothing more specific is known: the generic reason stays.
        for (state, shortcut) in [
            (SkydiveState::NotRunning, true),
            (SkydiveState::IdleNotListening, false),
            (SkydiveState::Listening, true),
            (SkydiveState::TaskRunning, false),
        ] {
            assert_eq!(
                refused.refine_target_refusal(false, state, shortcut, false),
                NoActionReason::TargetRefused
            );
        }
        // Other reasons are never rewritten.
        for reason in NoActionReason::ALL {
            if reason != NoActionReason::TargetRefused {
                assert_eq!(
                    reason.refine_target_refusal(true, SkydiveState::NotRunning, false, true),
                    reason
                );
            }
        }
    }

    #[test]
    fn the_permission_wall_is_yellow_and_points_at_the_enable_button() {
        for skydive in SKYDIVE_STATES {
            let mut facts = ready(skydive);
            facts.skydive_permission_required = true;
            facts.skydive_mic_active = Some(true);
            let status = derive_bridge_status(&facts);
            assert_eq!(
                status.state,
                BridgeVisualState::NeedsAttention,
                "{skydive:?}"
            );
            assert_eq!(status.next_press, NextPress::Nothing, "{skydive:?}");
            assert_eq!(status.attention, Some(Attention::AllowSkydiveControl));
            assert!(status.skydive_permission_required);
            assert_eq!(status.skydive_mic_active, Some(true));
            assert!(status.next_press_ja.contains("「Skydive に接続…」"));
            assert!(status.headline_ja.contains("Skydive に接続していません"));
        }
        // The measured microphone state is carried through every status.
        for active in [Some(true), Some(false), None] {
            let mut facts = ready(SkydiveState::Listening);
            facts.skydive_mic_active = active;
            let status = derive_bridge_status(&facts);
            assert_eq!(status.skydive_mic_active, active);
            assert!(!status.skydive_permission_required);
        }
    }
}
