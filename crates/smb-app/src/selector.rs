//! Clock-driven selector. Effects are interpreted only by the runtime worker.
//!
//! What a press of the lower button does depends on what the button is set to
//! control ([`ButtonTarget`]):
//!
//! * **Both** (the default): the two-choice picker. The first press opens it,
//!   Skydive and Dot light up one after the other, and the second press takes
//!   whichever is lit. Waiting closes it without starting anything. A press
//!   while Skydive is listening (or working, with the smart stop on) stops it
//!   at once, without the picker.
//! * **Skydive only**: there is no picker. Every press is an ordinary Skydive
//!   single press, decided by the engine exactly as it was before the picker
//!   existed (start, stop listening, stop a task, or nothing with a reason).
//! * **Dot only**: there is no picker and Skydive is never operated. A press
//!   starts Dot dictation, unless Skydive is using the microphone.
//!
//! In every mode a press while Dot is recording ends it, and a press soon
//! after Dot starts cancels it instead, without sending. A Dot session that
//! was ended inside ChatGPT never takes a press away from Skydive: the worker
//! closes it and the press is handled as a press at rest if that stops
//! Skydive (see `selector_pressed` in the runtime).

use smb_core::config::{ButtonTarget, DotsSubmitKey, SelectorOrder, SelectorSettings, MAX_UNDO_MS};
use smb_core::target::SkydiveState;
use smb_core::tr;

/// One of the two actions the picker can start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Choice {
    /// Skydive voice input.
    Skydive,
    /// Dot dictation.
    Dots,
}

/// Milliseconds during which a repeat after opening the picker is ignored.
pub const SELECTION_DEBOUNCE_MS: u64 = 180;
/// Milliseconds during which a repeat after starting Dot is ignored.
pub const DOTS_DEBOUNCE_MS: u64 = 250;
/// How long a successful completion is shown.
pub const COMPLETION_MS: u64 = 700;
/// How long a notice that only confirms what the user asked for is shown.
pub const NOTICE_MS: u64 = 1_600;
/// How long a notice the user has to read (nothing started, text left) is shown.
pub const WARNING_NOTICE_MS: u64 = 3_000;
const DOTS_POLL_MS: u64 = 80;
const DOTS_START_TIMEOUT_MS: u64 = 1_500;
const DOTS_SEND_TIMEOUT_MS: u64 = 4_000;
const DOTS_CANCEL_TIMEOUT_MS: u64 = 2_500;
/// How long ChatGPT is given to show the dot and its dictation button.
const DOT_OPEN_TIMEOUT_MS: u64 = 2_500;
/// How long the sidebar entry is given before the shortcut is tried as well.
pub const DOT_SHORTCUT_FALLBACK_MS: u64 = 1_000;
const _: () = assert!(DOT_SHORTCUT_FALLBACK_MS < DOT_OPEN_TIMEOUT_MS);

/// A short message shown in place of the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// A cancel was asked for and there turned out to be nothing to cancel.
    Cancelled,
    /// Dot dictation was cancelled and its recording thrown away.
    DotsDiscarded,
    /// Dot dictation was stopped; what was heard may be left in the box.
    DotsStoppedTextKept,
    /// Dot only: Skydive is using the microphone, so Dot is not started on
    /// top of it.
    MicBusy,
    /// Dot only: the ChatGPT window is not there, so Dot cannot start.
    DotsUnavailable,
    /// The press found that dictation had already been ended inside ChatGPT.
    /// The press itself did nothing.
    DotsEnded,
    /// Dot only: Skydive shows its task pill but what it is doing could not
    /// be read (it is changing from one state to the next), so Dot is not
    /// started on a guess.
    SkydiveBusy,
    /// The dot's screen (with its dictation button) did not appear in time.
    /// Nothing was recorded.
    DotNotOpened,
    /// The press that ends dictation found another chat on screen instead of
    /// the dot. Nothing was sent.
    DotsNotSent,
}

impl Notice {
    /// How long the notice stays on screen. A press during a notice is an
    /// ordinary first press, so a longer notice never delays the user.
    pub const fn display_ms(self) -> u64 {
        match self {
            Self::Cancelled | Self::DotsDiscarded | Self::DotsEnded | Self::SkydiveBusy => {
                NOTICE_MS
            }
            Self::DotsStoppedTextKept
            | Self::MicBusy
            | Self::DotsUnavailable
            | Self::DotNotOpened
            | Self::DotsNotSent => WARNING_NOTICE_MS,
        }
    }
}

/// What the worker knows at the moment of a press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressContext {
    /// Skydive state read for this press.
    pub skydive: SkydiveState,
    /// "Stop while working with one press" is on.
    pub smart: bool,
    /// Dot can be started now: the ChatGPT window was not found missing.
    pub dots_startable: bool,
    /// Skydive holds the microphone open although this press cannot stop it.
    pub mic_busy: bool,
    /// Skydive is in the middle of something this read could not name: its
    /// task pill is on screen, yet the state is unknown (and not because
    /// Windows hides the screen from this application).
    pub skydive_busy: bool,
}

impl PressContext {
    /// A context in which nothing is in the way.
    pub const fn ready(skydive: SkydiveState, smart: bool) -> Self {
        Self {
            skydive,
            smart,
            dots_startable: true,
            mic_busy: false,
            skydive_busy: false,
        }
    }
}

/// The running state of the picker or dictation session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectorPhase {
    /// Ready for a new press.
    #[default]
    Idle,
    /// The picker: display the two choices in sequence.
    Selecting {
        /// Started on the worker's monotonic clock.
        started_ms: u64,
        /// Duration of one choice.
        beat_ms: u16,
        /// Captured display order.
        order: SelectorOrder,
        /// The settings preview never accepts a selection.
        preview: bool,
    },
    /// ChatGPT was asked to show the dot. Nothing is dictated until its
    /// screen and dictation button were read back.
    DotsOpening {
        /// Start of the debounce window, and of the wait.
        started_ms: u64,
        /// Look at the desktop app at or after this time.
        due_ms: u64,
        /// Give up at this time.
        timeout_ms: u64,
        /// A press cancels instead of being ignored.
        undo: bool,
    },
    /// Wait for Dot to show a starting or recording control.
    DotsStarting {
        /// Start of the debounce window.
        started_ms: u64,
        /// Poll the desktop app at or after this time.
        due_ms: u64,
        /// Stop waiting for confirmation at this time.
        timeout_ms: u64,
        /// A press cancels instead of being ignored.
        undo: bool,
    },
    /// Dot has shown a starting or recording control.
    DotsListening {
        /// Start of the debounce window.
        started_ms: u64,
        /// Deadline for an automatic stop.
        expires_ms: u64,
        /// Wait after a deliberate stop.
        delay_ms: u16,
        /// Setting captured at start.
        submit: bool,
        /// A press before `started_ms + undo_ms` cancels without sending.
        undo_ms: u16,
    },
    /// The user cancelled. Wait until Dot offers a control that cancels.
    DotsCancelling {
        /// Ask again at or after this time.
        due_ms: u64,
        /// Give up at this time.
        timeout_ms: u64,
    },
    /// The stop was requested. Wait before sending the submit key.
    DotsPending {
        /// Send the key at or after this time.
        due_ms: u64,
        /// Time limit for the send control to become available.
        timeout_ms: u64,
    },
    /// Show completion briefly.
    DotsSubmitted {
        /// Hide at this time.
        until_ms: u64,
        /// True if a submit key was configured.
        submitted: bool,
    },
    /// Show a short notice.
    Notice {
        /// Hide at this time.
        until_ms: u64,
        /// What to say.
        notice: Notice,
    },
}

/// Effect allowed by the picker. Only the runtime performs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Start Skydive listening for the receiver that selected it.
    StartSkydive,
    /// End listening or stop work without showing the picker.
    StopSkydive,
    /// Hand the press to the engine as an ordinary Skydive single press,
    /// which decides from the state of Skydive: always with the button set
    /// to Skydive only, and with the picker while Skydive is busy.
    PressSkydive,
    /// Request Dot voice input.
    StartDots,
    /// Look whether the dot is shown yet, and start dictating if it is.
    OpenDots,
    /// The user pressed while the dot was being opened: forget the session.
    /// Nothing was dictated, so there is nothing to stop.
    DropDots,
    /// Check whether Dot has started.
    ConfirmDotsStart,
    /// Stop on an explicit press with the user's preferred outcome.
    FinishDots {
        /// Whether the user chose to send after stopping.
        submit: bool,
        /// Delay when the stop and send controls are separate.
        delay_ms: u16,
    },
    /// Stop without submitting after a timeout or cancellation.
    StopDots,
    /// Check whether the send control is ready after a separate stop.
    SubmitDots,
    /// Cancel Dot on the user's request: discard, never send.
    AbortDots,
}

impl SelectorPhase {
    /// Short display state used in the settings page.
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle | Self::Notice { .. } => tr!("待機中", "Idle"),
            Self::Selecting { preview: true, .. } => tr!("プレビュー", "Preview"),
            Self::Selecting { .. } => tr!("選択中", "Choosing"),
            Self::DotsOpening { .. } => tr!("Dot を開いています…", "Opening Dot…"),
            Self::DotsStarting { .. } => tr!("Dot 起動中…", "Starting Dot…"),
            Self::DotsListening { .. } => tr!("Dot 音声入力中", "Dot is listening"),
            Self::DotsCancelling { .. } => tr!("Dot 取り消し中…", "Canceling Dot…"),
            Self::DotsPending { .. } => tr!("Dot 送信中…", "Sending…"),
            Self::DotsSubmitted {
                submitted: true, ..
            } => tr!("送信しました", "Sent"),
            Self::DotsSubmitted {
                submitted: false, ..
            } => tr!("入力を終了しました", "Dictation ended"),
        }
    }

    /// Next transition time, independent of rendering cadence.
    pub fn deadline(self) -> Option<u64> {
        match self {
            Self::Idle => None,
            Self::Selecting {
                started_ms,
                beat_ms,
                ..
            } => Some(started_ms.saturating_add(u64::from(beat_ms) * 2)),
            Self::DotsListening { expires_ms, .. } => Some(expires_ms),
            Self::DotsOpening { due_ms, .. }
            | Self::DotsStarting { due_ms, .. }
            | Self::DotsPending { due_ms, .. }
            | Self::DotsCancelling { due_ms, .. } => Some(due_ms),
            Self::DotsSubmitted { until_ms, .. } | Self::Notice { until_ms, .. } => Some(until_ms),
        }
    }

    /// Nothing is in progress: the next press starts from scratch.
    pub const fn is_resting(self) -> bool {
        matches!(self, Self::Idle | Self::Notice { .. })
    }

    /// Dot is starting, recording or being ended by this application.
    pub const fn dots_active(self) -> bool {
        matches!(
            self,
            Self::DotsOpening { .. }
                | Self::DotsStarting { .. }
                | Self::DotsListening { .. }
                | Self::DotsCancelling { .. }
                | Self::DotsPending { .. }
        )
    }
}

/// Display order indexed by beat, shared by the picker and GDI renderer.
pub const fn choices(order: SelectorOrder) -> [Choice; 2] {
    match order {
        SelectorOrder::SkydiveFirst => [Choice::Skydive, Choice::Dots],
        SelectorOrder::DotsFirst => [Choice::Dots, Choice::Skydive],
    }
}

/// Pure monotonic-clock state machine.
#[derive(Debug, Default)]
pub struct Selector {
    phase: SelectorPhase,
}

impl Selector {
    /// Current phase.
    pub fn phase(&self) -> SelectorPhase {
        self.phase
    }

    fn open_picker(&mut self, now: u64, settings: &SelectorSettings, preview: bool) {
        self.phase = SelectorPhase::Selecting {
            started_ms: now,
            beat_ms: settings.beat_ms.clamp(500, 2_000),
            order: settings.order,
            preview,
        };
    }

    fn notice(&mut self, now: u64, notice: Notice) {
        self.phase = SelectorPhase::Notice {
            until_ms: now.saturating_add(notice.display_ms()),
            notice,
        };
    }

    /// Preview one cycle of the picker if no live session is in progress.
    /// There is nothing to preview when the button controls one side only.
    pub fn preview(&mut self, now: u64, settings: &SelectorSettings) {
        if settings.target != ButtonTarget::Both
            || !matches!(
                self.phase,
                SelectorPhase::Idle
                    | SelectorPhase::Notice { .. }
                    | SelectorPhase::Selecting { preview: true, .. }
            )
        {
            return;
        }
        self.open_picker(now, settings, true);
    }

    /// Handle an already authorized lower-button press.
    pub fn press(
        &mut self,
        now: u64,
        context: &PressContext,
        settings: &SelectorSettings,
    ) -> Option<Effect> {
        if self.phase.is_resting() {
            self.phase = SelectorPhase::Idle;
            return self.press_at_rest(now, context, settings);
        }
        match self.phase {
            SelectorPhase::Selecting {
                started_ms,
                beat_ms,
                order,
                preview,
            } => {
                let elapsed = now.saturating_sub(started_ms);
                let beat_ms = u64::from(beat_ms);
                if preview || elapsed < SELECTION_DEBOUNCE_MS {
                    return None;
                }
                self.phase = SelectorPhase::Idle;
                if elapsed < beat_ms * 2 {
                    return match choices(order)[(elapsed / beat_ms) as usize] {
                        Choice::Skydive => Some(Effect::StartSkydive),
                        Choice::Dots => Some(Effect::StartDots),
                    };
                }
            }
            SelectorPhase::DotsOpening {
                started_ms, undo, ..
            } => {
                if undo && now.saturating_sub(started_ms) >= DOTS_DEBOUNCE_MS {
                    // Nothing is recording yet: there is nothing to discard.
                    self.notice(now, Notice::Cancelled);
                    return Some(Effect::DropDots);
                }
            }
            SelectorPhase::DotsStarting {
                started_ms, undo, ..
            } => {
                if undo && now.saturating_sub(started_ms) >= DOTS_DEBOUNCE_MS {
                    return Some(self.begin_cancel(now));
                }
            }
            SelectorPhase::DotsListening {
                started_ms,
                expires_ms,
                delay_ms,
                submit,
                undo_ms,
            } => {
                if now >= expires_ms {
                    return self.cancel();
                }
                let elapsed = now.saturating_sub(started_ms);
                if elapsed < DOTS_DEBOUNCE_MS {
                    return None;
                }
                if elapsed < u64::from(undo_ms) {
                    return Some(self.begin_cancel(now));
                }
                self.phase = SelectorPhase::Idle;
                return Some(Effect::FinishDots { submit, delay_ms });
            }
            SelectorPhase::Idle
            | SelectorPhase::Notice { .. }
            | SelectorPhase::DotsCancelling { .. }
            | SelectorPhase::DotsPending { .. }
            | SelectorPhase::DotsSubmitted { .. } => (),
        }
        None
    }

    fn press_at_rest(
        &mut self,
        now: u64,
        context: &PressContext,
        settings: &SelectorSettings,
    ) -> Option<Effect> {
        match settings.target {
            // The engine reads Skydive itself and decides, as it always has.
            ButtonTarget::Skydive => Some(Effect::PressSkydive),
            ButtonTarget::Dots => {
                if context.mic_busy || context.skydive == SkydiveState::Listening {
                    // Skydive is not operated in this mode, and a second
                    // listener is never put on the same microphone.
                    self.notice(now, Notice::MicBusy);
                    None
                } else if context.skydive_busy {
                    // Skydive may be about to open the microphone; this
                    // read could not tell. Nothing is started on a guess.
                    self.notice(now, Notice::SkydiveBusy);
                    None
                } else if !context.dots_startable {
                    self.notice(now, Notice::DotsUnavailable);
                    None
                } else {
                    Some(Effect::StartDots)
                }
            }
            ButtonTarget::Both => {
                if context.skydive == SkydiveState::Listening
                    || (context.skydive == SkydiveState::TaskRunning && context.smart)
                {
                    return Some(Effect::StopSkydive);
                }
                if context.mic_busy || context.skydive_busy {
                    // Skydive has the microphone, or is between two states.
                    // The press is about Skydive, and Skydive shows on screen
                    // what it is doing: no picker (it would put a second
                    // listener on the microphone, or turn a press meant to
                    // stop Skydive into a choice) and no notice. The press
                    // is handled as it is without the picker, which also
                    // gives the reason when nothing can be done.
                    return Some(Effect::PressSkydive);
                }
                self.open_picker(now, settings, false);
                None
            }
        }
    }

    fn begin_cancel(&mut self, now: u64) -> Effect {
        self.phase = SelectorPhase::DotsCancelling {
            due_ms: now,
            timeout_ms: now.saturating_add(DOTS_CANCEL_TIMEOUT_MS),
        };
        Effect::AbortDots
    }

    /// ChatGPT was asked to show the dot: look again shortly.
    pub(crate) fn wait_for_dot(&mut self, now: u64, settings: &SelectorSettings) {
        self.phase = SelectorPhase::DotsOpening {
            started_ms: now,
            due_ms: now.saturating_add(DOTS_POLL_MS),
            timeout_ms: now.saturating_add(DOT_OPEN_TIMEOUT_MS),
            undo: settings.undo_ms > 0,
        };
    }

    pub(crate) fn wait_for_dots_start(&mut self, now: u64, settings: &SelectorSettings) {
        self.phase = SelectorPhase::DotsStarting {
            started_ms: now,
            due_ms: now,
            timeout_ms: now.saturating_add(DOTS_START_TIMEOUT_MS),
            undo: settings.undo_ms > 0,
        };
    }

    /// Start the session clock once the app shows that Dot has started.
    pub fn dots_started(&mut self, now: u64, settings: &SelectorSettings) {
        self.phase = SelectorPhase::DotsListening {
            started_ms: now,
            expires_ms: now
                .saturating_add(u64::from(settings.dots_max_minutes.clamp(1, 60)) * 60_000),
            delay_ms: settings.dots_submit_delay_ms.min(1_500),
            submit: settings.dots_submit_key != DotsSubmitKey::None,
            undo_ms: settings.undo_ms.min(MAX_UNDO_MS),
        };
    }

    pub(crate) fn wait_for_dots_send(&mut self, now: u64, delay_ms: u16) {
        self.phase = SelectorPhase::DotsPending {
            due_ms: now.saturating_add(u64::from(delay_ms)),
            timeout_ms: now.saturating_add(DOTS_SEND_TIMEOUT_MS),
        };
    }

    /// Schedule the next poll of a waiting phase. `false` once it timed out.
    pub(crate) fn retry_dots(&mut self, now: u64) -> bool {
        let (due_ms, timeout_ms) = match &mut self.phase {
            SelectorPhase::DotsOpening {
                due_ms, timeout_ms, ..
            }
            | SelectorPhase::DotsStarting {
                due_ms, timeout_ms, ..
            }
            | SelectorPhase::DotsPending { due_ms, timeout_ms }
            | SelectorPhase::DotsCancelling { due_ms, timeout_ms } => (due_ms, *timeout_ms),
            _ => return false,
        };
        if now >= timeout_ms {
            return false;
        }
        *due_ms = now.saturating_add(DOTS_POLL_MS).min(timeout_ms);
        true
    }

    pub(crate) fn dots_finished(&mut self, now: u64, submitted: bool) {
        self.phase = SelectorPhase::DotsSubmitted {
            until_ms: now.saturating_add(COMPLETION_MS),
            submitted,
        };
    }

    /// The user's cancel went through (or there was nothing left to cancel).
    pub(crate) fn dots_cancelled(&mut self, now: u64, notice: Notice) {
        self.notice(now, notice);
    }

    /// Run expired transitions. Nothing is ever started from here, and the
    /// only automatic Dot stop never starts a submit.
    pub fn tick(&mut self, now: u64) -> Option<Effect> {
        if !self
            .phase
            .deadline()
            .is_some_and(|deadline| now >= deadline)
        {
            return None;
        }
        match self.phase {
            SelectorPhase::DotsOpening { .. } => Some(Effect::OpenDots),
            SelectorPhase::DotsStarting { .. } => Some(Effect::ConfirmDotsStart),
            SelectorPhase::DotsPending { .. } => Some(Effect::SubmitDots),
            SelectorPhase::DotsCancelling { .. } => Some(Effect::AbortDots),
            _ => self.cancel(),
        }
    }

    /// Clear preview, selection and any pending submission. Nothing is ever
    /// started from here. Only a Dot session that is still recording
    /// produces a stop effect, because the stop for DotsPending was sent
    /// already, and while the dot is being opened nothing records.
    pub fn cancel(&mut self) -> Option<Effect> {
        let previous = std::mem::take(&mut self.phase);
        matches!(
            previous,
            SelectorPhase::DotsStarting { .. }
                | SelectorPhase::DotsListening { .. }
                | SelectorPhase::DotsCancelling { .. }
        )
        .then_some(Effect::StopDots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(target: ButtonTarget) -> SelectorSettings {
        SelectorSettings {
            target,
            ..Default::default()
        }
    }

    fn idle() -> PressContext {
        PressContext::ready(SkydiveState::IdleNotListening, true)
    }

    fn press(s: &mut Selector, now: u64, settings: &SelectorSettings) -> Option<Effect> {
        s.press(now, &idle(), settings)
    }

    fn notice(s: &Selector) -> Option<Notice> {
        match s.phase() {
            SelectorPhase::Notice { notice, .. } => Some(notice),
            _ => None,
        }
    }

    const ALL_STATES: [SkydiveState; 5] = [
        SkydiveState::NotRunning,
        SkydiveState::IdleNotListening,
        SkydiveState::Listening,
        SkydiveState::TaskRunning,
        SkydiveState::Unknown,
    ];

    #[test]
    fn the_picker_is_the_default() {
        assert_eq!(SelectorSettings::default().target, ButtonTarget::Both);
        let mut s = Selector::default();
        assert_eq!(press(&mut s, 0, &SelectorSettings::default()), None);
        assert!(matches!(
            s.phase(),
            SelectorPhase::Selecting { preview: false, .. }
        ));
    }

    #[test]
    fn with_the_picker_active_skydive_is_a_one_press_stop() {
        let settings = SelectorSettings::default();
        let mut s = Selector::default();
        for state in [SkydiveState::Listening, SkydiveState::TaskRunning] {
            assert_eq!(
                s.press(0, &PressContext::ready(state, true), &settings),
                Some(Effect::StopSkydive)
            );
            assert_eq!(s.phase(), SelectorPhase::Idle);
        }
        // Smart stop off: a running task is not stopped by the press. The
        // picker opens, because Dot can still be chosen.
        assert_eq!(
            s.press(
                1,
                &PressContext::ready(SkydiveState::TaskRunning, false),
                &settings
            ),
            None
        );
        assert!(matches!(s.phase(), SelectorPhase::Selecting { .. }));
    }

    #[test]
    fn with_the_picker_a_busy_skydive_gets_the_press_and_nothing_is_shown() {
        // Skydive holds the microphone, or is between two states: no
        // picker and no notice. The press goes to Skydive as it does
        // without the picker.
        for state in ALL_STATES {
            for (mic_busy, skydive_busy) in [(true, false), (false, true), (true, true)] {
                let busy = PressContext {
                    mic_busy,
                    skydive_busy,
                    ..PressContext::ready(state, false)
                };
                let mut s = Selector::default();
                let effect = s.press(0, &busy, &SelectorSettings::default());
                if state == SkydiveState::Listening {
                    assert_eq!(effect, Some(Effect::StopSkydive));
                } else {
                    assert_eq!(effect, Some(Effect::PressSkydive), "{state:?}");
                }
                assert_eq!(s.phase(), SelectorPhase::Idle, "{state:?}");
                assert_eq!(s.tick(60_000), None);
            }
        }
    }

    #[test]
    fn with_the_picker_nothing_about_skydive_is_ever_shown() {
        // Whatever Skydive is doing, a press with the picker either opens
        // the picker or goes to Skydive. It never puts up a notice.
        for state in ALL_STATES {
            for smart in [false, true] {
                for mic_busy in [false, true] {
                    for skydive_busy in [false, true] {
                        for dots_startable in [false, true] {
                            let context = PressContext {
                                mic_busy,
                                skydive_busy,
                                dots_startable,
                                ..PressContext::ready(state, smart)
                            };
                            let mut s = Selector::default();
                            let effect = s.press(0, &context, &SelectorSettings::default());
                            match effect {
                                None => assert!(
                                    matches!(
                                        s.phase(),
                                        SelectorPhase::Selecting { preview: false, .. }
                                    ),
                                    "{context:?}"
                                ),
                                Some(Effect::StopSkydive | Effect::PressSkydive) => {
                                    assert_eq!(s.phase(), SelectorPhase::Idle, "{context:?}")
                                }
                                other => panic!("{context:?}: {other:?}"),
                            }
                            // Choosing Skydive closes the picker on the
                            // spot: nothing stays on screen for it.
                            if effect.is_none() {
                                let chosen = s.press(
                                    SELECTION_DEBOUNCE_MS,
                                    &context,
                                    &SelectorSettings::default(),
                                );
                                assert_eq!(chosen, Some(Effect::StartSkydive));
                                assert_eq!(s.phase(), SelectorPhase::Idle);
                                assert_eq!(s.tick(60_000), None);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn an_unknown_state_is_never_treated_as_a_stop() {
        let mut s = Selector::default();
        assert_eq!(
            s.press(
                0,
                &PressContext::ready(SkydiveState::Unknown, true),
                &SelectorSettings::default()
            ),
            None
        );
        assert!(matches!(s.phase(), SelectorPhase::Selecting { .. }));
    }

    #[test]
    fn while_the_dot_opens_time_only_looks_again_and_a_press_only_cancels() {
        let settings = target(ButtonTarget::Dots);
        let mut s = Selector::default();
        s.wait_for_dot(1_000, &settings);
        assert!(s.phase().dots_active() && !s.phase().is_resting());
        assert_eq!(s.tick(1_000 + DOTS_POLL_MS - 1), None);
        assert_eq!(s.tick(1_000 + DOTS_POLL_MS), Some(Effect::OpenDots));
        // Polled until the time is up, and not a moment longer.
        let mut now = 1_000 + DOTS_POLL_MS;
        let mut looks = 0;
        while s.retry_dots(now) {
            looks += 1;
            now = s.phase().deadline().unwrap();
            assert_eq!(s.tick(now), Some(Effect::OpenDots));
        }
        assert_eq!(now, 1_000 + DOT_OPEN_TIMEOUT_MS);
        assert!(looks >= 25, "{looks}");

        // A bounce is ignored; a deliberate press cancels. Nothing records
        // yet, so nothing has to be stopped or discarded.
        let mut s = Selector::default();
        s.wait_for_dot(1_000, &settings);
        assert_eq!(press(&mut s, 1_000 + DOTS_DEBOUNCE_MS - 1, &settings), None);
        assert!(matches!(s.phase(), SelectorPhase::DotsOpening { .. }));
        assert_eq!(
            press(&mut s, 1_000 + DOTS_DEBOUNCE_MS, &settings),
            Some(Effect::DropDots)
        );
        assert_eq!(notice(&s), Some(Notice::Cancelled));

        // With the cancel window turned off a press is ignored, as it is
        // while dictation starts.
        let no_undo = SelectorSettings {
            undo_ms: 0,
            ..target(ButtonTarget::Dots)
        };
        let mut s = Selector::default();
        s.wait_for_dot(1_000, &no_undo);
        assert_eq!(press(&mut s, 2_000, &no_undo), None);
        assert!(matches!(s.phase(), SelectorPhase::DotsOpening { .. }));
        // Giving up from outside stops nothing: there is no recording.
        assert_eq!(s.cancel(), None);
        assert_eq!(s.phase(), SelectorPhase::Idle);
        for notice in [Notice::DotNotOpened, Notice::DotsNotSent] {
            assert_eq!(notice.display_ms(), WARNING_NOTICE_MS);
        }
    }

    #[test]
    fn a_skydive_that_is_between_two_states_keeps_the_picker_closed() {
        // The pill is on screen and the state could not be read. The picker
        // would turn the user's next press into a choice; instead the next
        // press is an ordinary first press that reads Skydive again.
        let between = PressContext {
            skydive_busy: true,
            ..PressContext::ready(SkydiveState::Unknown, true)
        };
        let working = PressContext::ready(SkydiveState::TaskRunning, true);
        // With the picker the press goes to Skydive, and so does the next.
        let mut s = Selector::default();
        let both = target(ButtonTarget::Both);
        assert_eq!(s.press(0, &between, &both), Some(Effect::PressSkydive));
        assert_eq!(s.phase(), SelectorPhase::Idle);
        assert_eq!(s.press(300, &working, &both), Some(Effect::StopSkydive));
        // Dot only never operates Skydive: it says why Dot did not start.
        let mut s = Selector::default();
        let dots = target(ButtonTarget::Dots);
        assert_eq!(s.press(0, &between, &dots), None);
        assert_eq!(notice(&s), Some(Notice::SkydiveBusy));
        assert!(s.phase().is_resting());
        // A task does not hold the microphone, so Dot may start.
        assert_eq!(s.press(300, &working, &dots), Some(Effect::StartDots));
        // The notice closes by itself and starts nothing.
        let mut s = Selector::default();
        assert_eq!(s.press(0, &between, &dots), None);
        assert_eq!(s.tick(NOTICE_MS), None);
        assert_eq!(s.phase(), SelectorPhase::Idle);
    }

    #[test]
    fn skydive_only_hands_every_press_to_the_engine_without_a_picker() {
        let settings = target(ButtonTarget::Skydive);
        for state in ALL_STATES {
            for smart in [false, true] {
                for mic_busy in [false, true] {
                    let context = PressContext {
                        mic_busy,
                        dots_startable: false,
                        ..PressContext::ready(state, smart)
                    };
                    let mut s = Selector::default();
                    assert_eq!(
                        s.press(0, &context, &settings),
                        Some(Effect::PressSkydive),
                        "{state:?} smart={smart}"
                    );
                    assert_eq!(s.phase(), SelectorPhase::Idle);
                    assert_eq!(s.tick(60_000), None);
                }
            }
        }
    }

    #[test]
    fn dots_only_starts_dots_at_once_and_never_operates_skydive() {
        let settings = target(ButtonTarget::Dots);
        for state in ALL_STATES {
            for smart in [false, true] {
                let mut s = Selector::default();
                let effect = s.press(0, &PressContext::ready(state, smart), &settings);
                if state == SkydiveState::Listening {
                    // Skydive is on the microphone: nothing starts, and it is
                    // not stopped either.
                    assert_eq!(effect, None);
                    assert_eq!(notice(&s), Some(Notice::MicBusy));
                } else {
                    assert_eq!(effect, Some(Effect::StartDots), "{state:?}");
                    assert_eq!(s.phase(), SelectorPhase::Idle);
                }
            }
        }
    }

    #[test]
    fn dots_only_starts_nothing_on_a_busy_microphone_or_without_chatgpt() {
        let settings = target(ButtonTarget::Dots);
        let busy = PressContext {
            mic_busy: true,
            ..PressContext::ready(SkydiveState::Unknown, true)
        };
        let mut s = Selector::default();
        assert_eq!(s.press(0, &busy, &settings), None);
        assert_eq!(notice(&s), Some(Notice::MicBusy));

        let closed = PressContext {
            dots_startable: false,
            ..idle()
        };
        // A press during a notice is an ordinary first press.
        assert_eq!(s.press(100, &closed, &settings), None);
        assert_eq!(notice(&s), Some(Notice::DotsUnavailable));
        assert_eq!(s.tick(100 + WARNING_NOTICE_MS), None);
        assert_eq!(s.phase(), SelectorPhase::Idle);
        assert_eq!(press(&mut s, 5_000, &settings), Some(Effect::StartDots));
    }

    #[test]
    fn preview_shows_the_picker_only_and_never_starts_anything() {
        let settings = SelectorSettings::default();
        let mut s = Selector::default();
        s.preview(2_000, &settings);
        assert!(matches!(
            s.phase(),
            SelectorPhase::Selecting { preview: true, .. }
        ));
        assert_eq!(press(&mut s, 2_500, &settings), None);
        assert!(!s.phase().is_resting());
        assert_eq!(s.tick(2_000 + 4_000), None);
        assert_eq!(s.phase(), SelectorPhase::Idle);
        // One side only: there is no picker to preview.
        for single in [ButtonTarget::Skydive, ButtonTarget::Dots] {
            s.preview(10_000, &target(single));
            assert_eq!(s.phase(), SelectorPhase::Idle);
        }
    }

    #[test]
    fn the_picker_uses_the_beat_at_the_exact_boundary_and_respects_order() {
        for (order, expected) in [
            (SelectorOrder::SkydiveFirst, Effect::StartDots),
            (SelectorOrder::DotsFirst, Effect::StartSkydive),
        ] {
            let settings = SelectorSettings {
                order,
                ..Default::default()
            };
            let mut s = Selector::default();
            assert_eq!(press(&mut s, 100, &settings), None);
            assert_eq!(press(&mut s, 279, &settings), None);
            assert_eq!(press(&mut s, 1_000, &settings), Some(expected));
        }
        // The first beat is the first candidate.
        for (order, expected) in [
            (SelectorOrder::SkydiveFirst, Effect::StartSkydive),
            (SelectorOrder::DotsFirst, Effect::StartDots),
        ] {
            let settings = SelectorSettings {
                order,
                ..Default::default()
            };
            let mut s = Selector::default();
            assert_eq!(press(&mut s, 100, &settings), None);
            assert_eq!(press(&mut s, 600, &settings), Some(expected));
        }
    }

    #[test]
    fn the_picker_closes_by_itself_without_selecting() {
        let settings = SelectorSettings::default();
        let mut s = Selector::default();
        press(&mut s, 10, &settings);
        assert_eq!(s.tick(1_809), None);
        assert!(matches!(s.phase(), SelectorPhase::Selecting { .. }));
        assert_eq!(s.tick(1_810), None);
        assert_eq!(s.phase(), SelectorPhase::Idle);
        // Cancelling it starts nothing either.
        press(&mut s, 5_000, &settings);
        assert_eq!(s.cancel(), None);
        assert_eq!(s.tick(60_000), None);
    }

    #[test]
    fn a_dots_session_ends_the_same_way_whatever_the_button_controls() {
        for settings in [
            target(ButtonTarget::Both),
            target(ButtonTarget::Dots),
            // The setting was changed while dictation was running.
            target(ButtonTarget::Skydive),
        ] {
            let mut s = Selector::default();
            start_dots(&mut s, 1_000, &settings);
            let inside = 1_000 + u64::from(settings.undo_ms) - 1;
            assert_eq!(press(&mut s, inside, &settings), Some(Effect::AbortDots));
            let mut s = Selector::default();
            start_dots(&mut s, 1_000, &settings);
            let after = 1_000 + u64::from(settings.undo_ms);
            assert_eq!(
                press(&mut s, after, &settings),
                Some(Effect::FinishDots {
                    submit: true,
                    delay_ms: 400
                })
            );
        }
    }

    fn start_dots(s: &mut Selector, now: u64, settings: &SelectorSettings) {
        s.wait_for_dots_start(now, settings);
        s.dots_started(now, settings);
    }

    #[test]
    fn dots_stops_waits_and_submits_only_once() {
        let settings = SelectorSettings::default();
        let mut s = Selector::default();
        start_dots(&mut s, 1_000, &settings);
        let after_undo = 1_000 + u64::from(settings.undo_ms);
        assert_eq!(
            press(&mut s, after_undo, &settings),
            Some(Effect::FinishDots {
                submit: true,
                delay_ms: 400
            })
        );
        s.wait_for_dots_send(after_undo, 400);
        assert_eq!(s.tick(after_undo + 399), None);
        assert_eq!(s.tick(after_undo + 400), Some(Effect::SubmitDots));
        s.dots_finished(after_undo + 400, true);
        assert_eq!(press(&mut s, after_undo + 500, &settings), None);
        assert_eq!(s.tick(after_undo + 400 + COMPLETION_MS), None);
        assert_eq!(s.phase(), SelectorPhase::Idle);
    }

    #[test]
    fn a_press_soon_after_dots_starts_cancels_instead_of_sending() {
        let settings = SelectorSettings::default();
        let mut s = Selector::default();
        start_dots(&mut s, 1_000, &settings);
        // A bounce is ignored.
        assert_eq!(press(&mut s, 1_000 + DOTS_DEBOUNCE_MS - 1, &settings), None);
        // Inside the undo window: cancel, never finish.
        let inside = 1_000 + u64::from(settings.undo_ms) - 1;
        assert_eq!(press(&mut s, inside, &settings), Some(Effect::AbortDots));
        assert!(matches!(s.phase(), SelectorPhase::DotsCancelling { .. }));
        // Further presses do nothing while the cancel is in progress.
        assert_eq!(press(&mut s, inside + 500, &settings), None);
        s.dots_cancelled(inside + 80, Notice::DotsDiscarded);
        assert!(matches!(
            s.phase(),
            SelectorPhase::Notice {
                notice: Notice::DotsDiscarded,
                ..
            }
        ));
    }

    #[test]
    fn a_press_while_dots_is_still_starting_cancels_it() {
        let settings = SelectorSettings::default();
        let mut s = Selector::default();
        s.wait_for_dots_start(100, &settings);
        assert_eq!(press(&mut s, 100 + DOTS_DEBOUNCE_MS - 1, &settings), None);
        assert!(matches!(s.phase(), SelectorPhase::DotsStarting { .. }));
        assert_eq!(
            press(&mut s, 100 + DOTS_DEBOUNCE_MS, &settings),
            Some(Effect::AbortDots)
        );
        // The cancel is repeated until Dot offers a control, within a limit.
        let now = 100 + DOTS_DEBOUNCE_MS;
        assert!(s.retry_dots(now));
        assert_eq!(s.tick(now + DOTS_POLL_MS - 1), None);
        assert_eq!(s.tick(now + DOTS_POLL_MS), Some(Effect::AbortDots));
        assert!(!s.retry_dots(now + DOTS_CANCEL_TIMEOUT_MS));
        // Giving up still asks for a stop, and never for a send.
        assert_eq!(s.cancel(), Some(Effect::StopDots));
    }

    #[test]
    fn with_the_undo_window_off_presses_behave_as_before() {
        let settings = SelectorSettings {
            undo_ms: 0,
            ..Default::default()
        };
        let mut s = Selector::default();
        s.wait_for_dots_start(0, &settings);
        assert_eq!(press(&mut s, 900, &settings), None);
        assert!(matches!(s.phase(), SelectorPhase::DotsStarting { .. }));
        s.dots_started(1_000, &settings);
        assert_eq!(press(&mut s, 1_249, &settings), None);
        assert_eq!(
            press(&mut s, 1_250, &settings),
            Some(Effect::FinishDots {
                submit: true,
                delay_ms: 400
            })
        );
    }

    #[test]
    fn timeout_and_cancellation_send_at_most_a_stop() {
        let settings = SelectorSettings::default();
        let mut s = Selector::default();
        start_dots(&mut s, 900, &settings);
        assert_eq!(s.tick(300_900), Some(Effect::StopDots));
        assert_eq!(s.tick(999_999), None);
        start_dots(&mut s, 1_000_900, &settings);
        assert_eq!(s.cancel(), Some(Effect::StopDots));
        assert_eq!(s.cancel(), None);
        start_dots(&mut s, 2_000_000, &settings);
        assert_eq!(
            press(&mut s, 2_002_000, &settings),
            Some(Effect::FinishDots {
                submit: true,
                delay_ms: 400
            })
        );
        s.wait_for_dots_send(2_002_000, 400);
        assert_eq!(s.cancel(), None);
        assert_eq!(s.tick(2_002_700), None);
    }

    #[test]
    fn polls_start_and_send_at_bounded_intervals() {
        let settings = SelectorSettings::default();
        let mut s = Selector::default();
        s.wait_for_dots_start(100, &settings);
        assert_eq!(s.tick(100), Some(Effect::ConfirmDotsStart));
        assert!(s.retry_dots(100));
        assert_eq!(s.tick(179), None);
        assert_eq!(s.tick(180), Some(Effect::ConfirmDotsStart));
        assert!(s.retry_dots(1_580));
        assert_eq!(s.phase().deadline(), Some(1_600));
        assert!(!s.retry_dots(1_600));
        assert_eq!(s.cancel(), Some(Effect::StopDots));

        s.wait_for_dots_send(1_900, 400);
        assert_eq!(s.tick(2_299), None);
        assert_eq!(s.tick(2_300), Some(Effect::SubmitDots));
        assert!(s.retry_dots(5_890));
        assert_eq!(s.phase().deadline(), Some(5_900));
        assert!(!s.retry_dots(5_900));
        assert_eq!(s.cancel(), None);
    }

    #[test]
    fn labels_exist_in_both_languages_without_japanese_in_english() {
        use smb_core::i18n::{with_language, Language};
        let phases = [
            SelectorPhase::Idle,
            SelectorPhase::Selecting {
                started_ms: 0,
                beat_ms: 900,
                order: SelectorOrder::SkydiveFirst,
                preview: false,
            },
            SelectorPhase::DotsStarting {
                started_ms: 0,
                due_ms: 0,
                timeout_ms: 1,
                undo: true,
            },
            SelectorPhase::DotsCancelling {
                due_ms: 0,
                timeout_ms: 1,
            },
            SelectorPhase::DotsSubmitted {
                until_ms: 1,
                submitted: true,
            },
        ];
        for phase in phases {
            assert!(!phase.label().is_ascii(), "{phase:?}");
            with_language(Language::En, || {
                let label = phase.label();
                assert!(label.chars().all(|c| c.is_ascii() || c == '…'), "{label}");
            });
        }
    }
}
