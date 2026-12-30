//! Dot actions within one verified desktop window.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::WindowsDotsUi;

use smb_core::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DotsWindow {
    pub(crate) handle: isize,
    pub(crate) process: u32,
}

/// Where a Dot dictation goes.
///
/// The lower button only ever uses [`DotsDestination::Dot`] at present. The
/// other destination is what the application did before it could find the
/// dot, and is kept apart so that the choice can be offered later.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DotsDestination {
    /// The user's dot in ChatGPT. It is opened first when another chat is
    /// shown, and nothing is dictated or sent unless the dot's own screen was
    /// read back.
    #[default]
    Dot,
    /// Whatever chat is open in ChatGPT.
    CurrentChat,
}

/// The destination every press of the lower button uses.
pub const BUTTON_DESTINATION: DotsDestination = DotsDestination::Dot;

/// A way of asking ChatGPT to show the dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DotRoute {
    /// Invoke the dot's entry in the sidebar. No key is sent.
    Sidebar,
    /// Send ChatGPT's own "Open your dot" shortcut (Ctrl + .) to its window.
    Shortcut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DotsButton {
    Dictate,
    Stop,
    FinishAndSend,
    Send,
    /// Ends dictation and throws the recording away (nothing is typed).
    Cancel,
}

impl DotsButton {
    const ALL: [Self; 5] = [
        Self::Dictate,
        Self::Stop,
        Self::FinishAndSend,
        Self::Send,
        Self::Cancel,
    ];

    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Dictate => &["音声入力", "Dictate"],
            Self::Stop => &["音声入力を停止", "Stop dictation"],
            Self::FinishAndSend => &[
                "文字起こしして送信する",
                "音声入力を終了して送信",
                "Transcribe and send",
                "Finish dictation and send",
                "Finish dictation and submit",
            ],
            Self::Send => &["送信", "Send"],
            Self::Cancel => &["音声入力をキャンセル", "Cancel dictation"],
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|button| button.names().contains(&name))
    }
}

pub(crate) const STARTING_NAMES: [&str; 2] = ["音声入力を開始しています", "Starting dictation"];

/// The button that starts a voice chat. An ordinary chat has it beside its
/// message box; the dot's message box does not.
const VOICE_CHAT_NAMES: [&str; 2] = ["音声チャットを開始", "新しい音声チャットを開始"];

/// Text that every name [`is_dot_profile`] or [`is_voice_chat`] accepts
/// contains (compared without regard to case). The backend searches the
/// window for these instead of reading every button in it: a long chat has
/// thousands. What is found is then judged by its whole name.
pub(crate) const LANDMARK_FRAGMENTS: [&str; 6] = [
    "のプロフィールを開く",
    "のプロフィールを閉じる",
    "s profile",
    "音声チャットを開始",
    "Start voice",
    "Start new voice",
];
/// The same landmarks by their whole names, for a system whose UI Automation
/// cannot search for a part of a name. A dot that was given a name is then
/// recognised by the sidebar only.
pub(crate) const LANDMARK_NAMES: [&str; 10] = [
    "あなたのdotのプロフィールを開く",
    "あなたのdotのプロフィールを閉じる",
    "Open your dot\u{2019}s profile",
    "Open your dot's profile",
    "Close your dot\u{2019}s profile",
    "Close your dot's profile",
    "音声チャットを開始",
    "新しい音声チャットを開始",
    "Start voice chat",
    "Start new voice chat",
];

/// Whether `name` is the button that opens or closes the dot's profile. It is
/// part of the dot's own screen, with or without the sidebar, and carries the
/// dot's name when it has one ("Open your dot’s profile", "Open Momo’s
/// profile", 「あなたのdotのプロフィールを開く」).
fn is_dot_profile(name: &str) -> bool {
    let name: String = name
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '\u{2019}' | '\u{2018}' | '\u{02bc}' | '`' => '\'',
            c => c,
        })
        .flat_map(char::to_lowercase)
        .collect();
    let japanese = ["のプロフィールを開く", "のプロフィールを閉じる"]
        .iter()
        .any(|end| name.len() > end.len() && name.ends_with(end));
    let english = ["open", "close"].iter().any(|start| {
        name.len() > start.len() + "'sprofile".len()
            && name.starts_with(start)
            && name.ends_with("'sprofile")
    });
    japanese || english
}

fn is_voice_chat(name: &str) -> bool {
    let name = name.trim();
    let lower = name.to_ascii_lowercase();
    VOICE_CHAT_NAMES.contains(&name)
        || lower.starts_with("start voice")
        || lower.starts_with("start new voice")
}

/// Whether a sidebar entry with this name is the one that opens the dot.
pub(crate) fn is_dot_entry(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("dot")
}

/// Whether a UI Automation `AriaProperties` string (`key=value;key=value`)
/// marks its element as the page that is shown.
pub(crate) fn aria_current_page(aria: &str) -> bool {
    aria.split(';').any(|token| {
        token
            .split_once('=')
            .is_some_and(|(key, value)| key.trim() == "current" && value.trim() == "page")
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Availability {
    #[default]
    Missing,
    Unavailable,
    Ready,
    Ambiguous,
}

/// One read of the ChatGPT window: its dictation controls, and what tells the
/// dot's screen from any other chat.
#[derive(Debug, Clone, Copy, Default)]
pub struct DotsControls {
    buttons: [Availability; DotsButton::ALL.len()],
    pub(crate) starting: bool,
    /// The dot's profile button is on screen.
    dot_profile: bool,
    /// The sidebar marks the dot as the page that is shown.
    dot_current: bool,
    /// A control that only an ordinary chat has is on screen.
    voice_chat: bool,
    /// The sidebar entry that opens the dot.
    sidebar: Availability,
    /// Sidebar entries named "dot" seen in this read.
    dot_entries: u8,
}

impl DotsControls {
    pub(crate) fn get(&self, button: DotsButton) -> Availability {
        self.buttons[button as usize]
    }

    pub(crate) fn record(&mut self, button: DotsButton, enabled: bool) {
        let slot = &mut self.buttons[button as usize];
        *slot = match *slot {
            Availability::Missing if enabled => Availability::Ready,
            Availability::Missing => Availability::Unavailable,
            _ => Availability::Ambiguous,
        };
    }

    /// Take in one on-screen button by its accessible name. Returns the
    /// dictation control it is, if it is one.
    pub(crate) fn see_button(&mut self, name: &str, usable: bool) -> Option<DotsButton> {
        if let Some(button) = DotsButton::from_name(name) {
            self.record(button, usable);
            return Some(button);
        }
        if is_dot_profile(name) {
            self.dot_profile = true;
        } else if is_voice_chat(name) {
            self.voice_chat = true;
        }
        None
    }

    /// Take in one on-screen sidebar entry named "dot": whether it is marked
    /// as the page that is shown, and the button inside it. A second entry of
    /// that name (a chat the user called "dot") leaves it open which one is
    /// the dot, so neither is trusted or used.
    pub(crate) fn see_dot_entry(&mut self, current: bool, button: Availability) {
        self.dot_entries = self.dot_entries.saturating_add(1);
        if self.dot_entries == 1 {
            self.dot_current = current;
            self.sidebar = button;
        } else {
            self.dot_current = false;
            self.sidebar = Availability::Ambiguous;
        }
    }

    /// The sidebar entry that opens the dot.
    pub(crate) fn sidebar(&self) -> Availability {
        self.sidebar
    }

    /// The dot's own screen is shown: its profile button is there, or the
    /// sidebar marks the dot as the current page; and nothing that only an
    /// ordinary chat has is in sight.
    pub fn on_dot(&self) -> bool {
        (self.dot_profile || self.dot_current) && !self.voice_chat
    }

    fn recording(&self) -> bool {
        self.starting
            || self.get(DotsButton::Stop) != Availability::Missing
            || self.get(DotsButton::FinishAndSend) != Availability::Missing
            || self.get(DotsButton::Cancel) != Availability::Missing
    }

    /// A recording is under way for certain: a control that stops or discards
    /// it is shown, and the "starting" text is gone.
    fn recording_shown(&self) -> bool {
        !self.starting
            && (self.get(DotsButton::Stop) != Availability::Missing
                || self.get(DotsButton::Cancel) != Availability::Missing)
    }

    /// Whether `button` may be invoked in the window this was read from. The
    /// backend asks this on a fresh read, immediately before the invoke.
    ///
    /// Stopping and discarding are always allowed: neither can send. Starting
    /// and sending need the dot's screen when the destination is the dot. The
    /// plain send button is used during a recording only on the dot's screen,
    /// where it keeps its name and ends the dictation as it sends; anywhere
    /// else a recording has its own "send" control.
    pub(crate) fn allows(&self, destination: DotsDestination, button: DotsButton) -> bool {
        if self.get(button) != Availability::Ready {
            return false;
        }
        let placed = destination == DotsDestination::CurrentChat || self.on_dot();
        match button {
            DotsButton::Stop | DotsButton::Cancel => true,
            DotsButton::Dictate => placed && !self.recording(),
            DotsButton::FinishAndSend => placed,
            DotsButton::Send if self.recording() => {
                destination == DotsDestination::Dot
                    && self.on_dot()
                    && self.recording_shown()
                    && self.get(DotsButton::FinishAndSend) == Availability::Missing
            }
            DotsButton::Send => placed,
        }
    }
}

pub trait DotsUi {
    /// Detect a suitable window without activating it or reading its controls.
    fn window_present(&self) -> Option<bool> {
        None
    }
    fn open(&mut self) -> Result<DotsWindow, String>;
    fn controls(&mut self, window: DotsWindow) -> Result<DotsControls, String>;
    /// Invoke one control, if a fresh read still allows it for `destination`
    /// (see [`DotsControls::allows`]).
    fn invoke(
        &mut self,
        window: DotsWindow,
        button: DotsButton,
        destination: DotsDestination,
    ) -> Result<(), String>;
    /// The dictation shortcut, for [`DotsDestination::CurrentChat`] only. It
    /// is only available in the verified foreground window.
    fn toggle(&mut self, window: DotsWindow) -> Result<(), String>;
    /// Ask ChatGPT to show the dot. Nothing is dictated here.
    fn navigate(&mut self, window: DotsWindow, route: DotRoute) -> Result<(), String>;
}

#[derive(Default)]
pub struct NoDotsUi;

fn no_dots_ui<T>() -> Result<T, String> {
    Err(tr!(
        "この実行モードでは Dot を操作できません",
        "Dot can't be controlled in this run mode"
    )
    .into())
}

impl DotsUi for NoDotsUi {
    fn open(&mut self) -> Result<DotsWindow, String> {
        no_dots_ui()
    }

    fn controls(&mut self, _: DotsWindow) -> Result<DotsControls, String> {
        no_dots_ui()
    }

    fn invoke(&mut self, _: DotsWindow, _: DotsButton, _: DotsDestination) -> Result<(), String> {
        no_dots_ui()
    }

    fn toggle(&mut self, _: DotsWindow) -> Result<(), String> {
        no_dots_ui()
    }

    fn navigate(&mut self, _: DotsWindow, _: DotRoute) -> Result<(), String> {
        no_dots_ui()
    }
}

/// How far starting a dictation has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartStep {
    /// Dictation was asked for (or was already running). Wait for the
    /// recording to show.
    Requested,
    /// The dot is not ready yet: it is being opened, or its dictation button
    /// has not appeared. Nothing was dictated. Ask again shortly.
    Opening,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FinishResult {
    Sent,
    Stopped,
    WaitForSend,
    /// The dot's screen was no longer shown, so nothing was sent. A recording
    /// that was still running was stopped where that was possible.
    LeftDot,
}

/// What a user-requested cancel did. A cancel never sends anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortResult {
    /// The recording was thrown away; nothing was typed.
    Discarded,
    /// Dictation was stopped. What was heard so far may be left in the box.
    StoppedTextKept,
    /// Neither control is usable yet (dictation is still starting, or it has
    /// not started at all). Ask again shortly.
    Pending,
}

fn left_dot() -> String {
    tr!(
        "Dot の画面ではなくなったため、送信しませんでした",
        "The dot is no longer shown, so nothing was sent"
    )
    .into()
}

/// An active or starting session always retains the original top-level window.
pub struct DotsSession {
    window: Option<DotsWindow>,
    destination: DotsDestination,
    /// The sidebar entry was tried. It is invoked at most once.
    sidebar_tried: bool,
    /// The sidebar entry was invoked.
    sidebar_sent: bool,
    /// The shortcut was sent. It is sent at most once.
    shortcut_sent: bool,
    /// Why the dot was not ready at the last look.
    obstacle: Option<String>,
}

impl DotsSession {
    /// Bring ChatGPT forward and take the first step towards dictating to
    /// `destination`. With [`DotsDestination::Dot`] dictation starts only on
    /// the dot's own screen; from another chat this asks ChatGPT to open the
    /// dot and returns [`StartStep::Opening`].
    pub fn begin(
        ui: &mut dyn DotsUi,
        dry_run: bool,
        destination: DotsDestination,
    ) -> Result<(Self, StartStep), String> {
        let mut session = Self {
            window: None,
            destination,
            sidebar_tried: false,
            sidebar_sent: false,
            shortcut_sent: false,
            obstacle: None,
        };
        if dry_run {
            return Ok((session, StartStep::Requested));
        }
        session.window = Some(ui.open()?);
        let step = session.advance(ui, false)?;
        Ok((session, step))
    }

    /// Look again while the dot is being opened. `fallback` allows the
    /// shortcut after the sidebar entry was invoked without effect.
    ///
    /// Dictation is started from here only: once this is no longer called
    /// (the user cancelled, or time ran out) a dot that appears late is left
    /// alone.
    pub fn advance(&mut self, ui: &mut dyn DotsUi, fallback: bool) -> Result<StartStep, String> {
        let Some(window) = self.window else {
            return Ok(StartStep::Requested);
        };
        let controls = ui.controls(window)?;
        if self.destination == DotsDestination::CurrentChat {
            if !controls.recording() {
                match controls.get(DotsButton::Dictate) {
                    Availability::Ready => {
                        ui.invoke(window, DotsButton::Dictate, self.destination)?
                    }
                    Availability::Missing => ui.toggle(window)?,
                    _ => {
                        return Err(tr!(
                            "音声入力ボタンを操作できません",
                            "Can't use the dictation button"
                        )
                        .into())
                    }
                }
            }
            return Ok(StartStep::Requested);
        }

        if controls.on_dot() {
            if controls.recording() {
                return Ok(StartStep::Requested);
            }
            return match controls.get(DotsButton::Dictate) {
                Availability::Ready => {
                    ui.invoke(window, DotsButton::Dictate, self.destination)?;
                    Ok(StartStep::Requested)
                }
                Availability::Ambiguous => Err(tr!(
                    "音声入力ボタンを特定できません",
                    "Can't identify the dictation button"
                )
                .into()),
                _ => {
                    self.obstacle = Some(
                        tr!(
                            "Dot の画面に音声入力ボタンが見つかりませんでした",
                            "The dot's screen showed no dictation button"
                        )
                        .into(),
                    );
                    Ok(StartStep::Opening)
                }
            };
        }
        if controls.recording() {
            // Leaving that chat now could end or misplace a dictation the
            // user started there.
            return Err(tr!(
                "ChatGPT の別のチャットで音声入力が進行中です。先にそちらを終了してください",
                "Dictation is running in another ChatGPT chat. End it first"
            )
            .into());
        }
        self.obstacle.get_or_insert_with(|| {
            tr!(
                "Dot の画面を確認できませんでした",
                "The dot's screen couldn't be confirmed"
            )
            .into()
        });
        if !self.sidebar_tried && controls.sidebar() == Availability::Ready {
            self.sidebar_tried = true;
            match ui.navigate(window, DotRoute::Sidebar) {
                Ok(()) => {
                    self.sidebar_sent = true;
                    return Ok(StartStep::Opening);
                }
                Err(error) => self.obstacle = Some(error),
            }
        }
        if !self.shortcut_sent && (!self.sidebar_sent || fallback) {
            // A refusal (a key is held, the window is not in front yet)
            // sends nothing, so it is asked again at the next look.
            match ui.navigate(window, DotRoute::Shortcut) {
                Ok(()) => self.shortcut_sent = true,
                Err(error) => self.obstacle = Some(error),
            }
        }
        Ok(StartStep::Opening)
    }

    /// Why the dot was not ready at the last look, for the user.
    pub fn obstacle(&self) -> Option<&str> {
        self.obstacle.as_deref()
    }

    pub fn recording(&self, ui: &mut dyn DotsUi) -> Result<bool, String> {
        match self.window {
            Some(window) => Ok(ui.controls(window)?.recording()),
            None => Ok(true),
        }
    }

    /// Dictation was ended inside ChatGPT: the idle "Dictate" button is back
    /// and nothing that belongs to a recording is shown. A read that fails,
    /// or that shows neither, is not taken as an end.
    pub fn ended_elsewhere(&self, ui: &mut dyn DotsUi) -> bool {
        let Some(window) = self.window else {
            return false;
        };
        ui.controls(window).is_ok_and(|controls| {
            !controls.recording() && controls.get(DotsButton::Dictate) != Availability::Missing
        })
    }

    /// Stop without submitting. The same route is used for automatic cancellation.
    pub fn stop(&self, ui: &mut dyn DotsUi) -> Result<(), String> {
        self.finish(ui, false).map(|_| ())
    }

    pub fn finish(&self, ui: &mut dyn DotsUi, submit: bool) -> Result<FinishResult, String> {
        let Some(window) = self.window else {
            return Ok(if submit {
                FinishResult::Sent
            } else {
                FinishResult::Stopped
            });
        };
        let destination = self.destination;
        let to_dot = destination == DotsDestination::Dot;
        let controls = ui.controls(window)?;
        if !submit {
            if controls.get(DotsButton::Stop) == Availability::Ready {
                ui.invoke(window, DotsButton::Stop, destination)?;
            } else if controls.recording() {
                return Err(tr!(
                    "音声入力を停止するボタンを操作できません",
                    "Can't use the stop dictation button"
                )
                .into());
            }
            return Ok(FinishResult::Stopped);
        }

        if to_dot && !controls.on_dot() {
            // Another chat is shown now. Whatever is in its box is not sent;
            // a recording that is still running is only stopped.
            if controls.get(DotsButton::Stop) == Availability::Ready {
                ui.invoke(window, DotsButton::Stop, destination)?;
            }
            return Ok(FinishResult::LeftDot);
        }

        match controls.get(DotsButton::FinishAndSend) {
            Availability::Ready => {
                ui.invoke(window, DotsButton::FinishAndSend, destination)?;
                return Ok(FinishResult::Sent);
            }
            Availability::Ambiguous => {
                return Err(tr!(
                    "文字起こしして送信するボタンを特定できません",
                    "Can't identify the transcribe and send button"
                )
                .into())
            }
            _ => {}
        }
        if to_dot && controls.recording() && controls.allows(destination, DotsButton::Send) {
            // The dot's send button keeps its name while recording, and ends
            // the dictation as it sends. One invoke, and nothing after it.
            ui.invoke(window, DotsButton::Send, destination)?;
            return Ok(FinishResult::Sent);
        }
        match controls.get(DotsButton::Stop) {
            Availability::Ready => ui.invoke(window, DotsButton::Stop, destination)?,
            Availability::Missing
                if !to_dot
                    && controls.get(DotsButton::FinishAndSend) == Availability::Missing
                    && controls.get(DotsButton::Dictate) == Availability::Missing =>
            {
                ui.toggle(window)?;
            }
            _ => {
                return Err(tr!(
                    "音声入力の終了を確認できません",
                    "Couldn't confirm that dictation ended"
                )
                .into())
            }
        }
        Ok(FinishResult::WaitForSend)
    }

    /// Cancel on the user's request, without sending. Prefers the control that
    /// discards the recording and falls back to the one that stops dictation.
    /// Never touches a control that sends.
    pub fn abort(&self, ui: &mut dyn DotsUi) -> Result<AbortResult, String> {
        let Some(window) = self.window else {
            return Ok(AbortResult::Discarded);
        };
        let controls = ui.controls(window)?;
        match controls.get(DotsButton::Cancel) {
            Availability::Ready => {
                ui.invoke(window, DotsButton::Cancel, self.destination)?;
                return Ok(AbortResult::Discarded);
            }
            Availability::Ambiguous => {
                return Err(tr!(
                    "音声入力をキャンセルするボタンを特定できません",
                    "Can't identify the cancel dictation button"
                )
                .into())
            }
            _ => {}
        }
        match controls.get(DotsButton::Stop) {
            Availability::Ready => {
                ui.invoke(window, DotsButton::Stop, self.destination)?;
                Ok(AbortResult::StoppedTextKept)
            }
            Availability::Ambiguous => Err(tr!(
                "音声入力を停止するボタンを特定できません",
                "Can't identify the stop dictation button"
            )
            .into()),
            _ => Ok(AbortResult::Pending),
        }
    }

    /// After a separate stop, wait for dictation to end and the send button to be ready.
    pub fn try_send(&self, ui: &mut dyn DotsUi) -> Result<bool, String> {
        let Some(window) = self.window else {
            return Ok(true);
        };
        let controls = ui.controls(window)?;
        if self.destination == DotsDestination::Dot && !controls.on_dot() {
            return Err(left_dot());
        }
        if controls.recording() {
            return Ok(false);
        }
        match controls.get(DotsButton::Send) {
            Availability::Ready => {
                ui.invoke(window, DotsButton::Send, self.destination)?;
                Ok(true)
            }
            Availability::Ambiguous => Err(tr!(
                "送信ボタンを特定できません",
                "Can't identify the send button"
            )
            .into()),
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Mock {
        controls: DotsControls,
        opened: usize,
        invoked: Vec<DotsButton>,
        toggles: usize,
        routes: Vec<DotRoute>,
        /// What the window shows once a navigation was asked for.
        after_navigation: Option<DotsControls>,
        /// The shortcut cannot be sent (a key is held, or the window is not
        /// in front).
        refuse_shortcut: bool,
    }

    const WINDOW: DotsWindow = DotsWindow {
        handle: 10,
        process: 11,
    };

    impl DotsUi for Mock {
        fn open(&mut self) -> Result<DotsWindow, String> {
            self.opened += 1;
            Ok(WINDOW)
        }
        fn controls(&mut self, window: DotsWindow) -> Result<DotsControls, String> {
            assert_eq!(window, WINDOW);
            Ok(self.controls)
        }
        fn invoke(
            &mut self,
            window: DotsWindow,
            button: DotsButton,
            destination: DotsDestination,
        ) -> Result<(), String> {
            assert_eq!(window, WINDOW);
            // The backend refuses what a fresh read does not allow. A session
            // must never ask for it in the first place.
            assert!(
                self.controls.allows(destination, button),
                "{button:?} for {destination:?}"
            );
            self.invoked.push(button);
            Ok(())
        }
        fn toggle(&mut self, window: DotsWindow) -> Result<(), String> {
            assert_eq!(window, WINDOW);
            self.toggles += 1;
            Ok(())
        }
        fn navigate(&mut self, window: DotsWindow, route: DotRoute) -> Result<(), String> {
            assert_eq!(window, WINDOW);
            if route == DotRoute::Shortcut && self.refuse_shortcut {
                return Err("a key is held".into());
            }
            self.routes.push(route);
            if let Some(controls) = self.after_navigation {
                self.controls = controls;
            }
            Ok(())
        }
    }

    /// Start a session the way the application did before it knew the dot:
    /// in whatever chat is open.
    fn start(ui: &mut Mock, dry_run: bool) -> Result<DotsSession, String> {
        DotsSession::begin(ui, dry_run, DotsDestination::CurrentChat).map(|(session, step)| {
            assert_eq!(step, StartStep::Requested);
            session
        })
    }

    const PROFILE: &str = "あなたのdotのプロフィールを開く";
    const VOICE_CHAT: &str = "音声チャットを開始";

    /// The dot's screen at rest, as measured: its profile button, "Dictate"
    /// and "Send", and no voice chat button.
    fn dot_screen() -> DotsControls {
        let mut controls = DotsControls::default();
        assert_eq!(controls.see_button(PROFILE, true), None);
        controls.see_button("音声入力", true);
        controls.see_button("送信", true);
        controls
    }

    /// An ordinary chat at rest, with or without the sidebar.
    fn chat_screen(sidebar: bool) -> DotsControls {
        let mut controls = DotsControls::default();
        controls.see_button(VOICE_CHAT, true);
        controls.see_button("音声入力", true);
        if sidebar {
            controls.see_dot_entry(false, Availability::Ready);
        }
        controls
    }

    /// The dot's screen while it records: "Send" keeps its name.
    fn dot_recording() -> DotsControls {
        let mut controls = DotsControls::default();
        controls.see_button(PROFILE, true);
        controls.see_button("音声入力をキャンセル", true);
        controls.see_button("送信", true);
        controls
    }

    fn to_dot(ui: &mut Mock) -> (DotsSession, StartStep) {
        DotsSession::begin(ui, false, DotsDestination::Dot).unwrap()
    }

    #[test]
    fn exact_labels_accept_both_languages() {
        for button in DotsButton::ALL {
            for name in button.names() {
                assert_eq!(DotsButton::from_name(name), Some(button));
            }
        }
        assert!(STARTING_NAMES
            .iter()
            .all(|name| DotsButton::from_name(name).is_none()));
        // The cancel control is its own button: it is never mistaken for one
        // that stops and keeps the text, or for one that sends.
        for name in ["音声入力をキャンセル", "Cancel dictation"] {
            assert_eq!(DotsButton::from_name(name), Some(DotsButton::Cancel));
        }
        for name in ["Dictate (shortcut)", "キャンセル", "Cancel"] {
            assert_eq!(DotsButton::from_name(name), None);
        }
        // The dot's own wording of "finish and send", in both languages.
        for name in ["音声入力を終了して送信", "Finish dictation and send"] {
            assert_eq!(DotsButton::from_name(name), Some(DotsButton::FinishAndSend));
        }
    }

    #[test]
    fn the_profile_button_of_a_dot_is_known_by_its_wording_in_both_languages() {
        for name in [
            "あなたのdotのプロフィールを開く",
            "あなたの dot のプロフィールを開く",
            "あなたのdotのプロフィールを閉じる",
            "モモのプロフィールを開く",
            "モモのプロフィールを閉じる",
            "Open your dot\u{2019}s profile",
            "Open your dot's profile",
            "Close your dot\u{2019}s profile",
            "Open Momo\u{2019}s profile",
            "Close Momo's profile",
        ] {
            assert!(is_dot_profile(name), "{name}");
            assert_eq!(DotsButton::from_name(name), None, "{name}");
        }
        for name in [
            "",
            "プロフィール",
            "のプロフィールを開く",
            "プロフィールを開く",
            "3. クリーンなプロフィールを開く",
            "プロフィールを表示",
            "Open profile",
            "Open 's profile",
            "'s profile",
            "View Momo's profile",
            "Open Momo's profile settings",
            "Profile",
        ] {
            assert!(!is_dot_profile(name), "{name}");
        }
        for name in [
            "音声チャットを開始",
            "新しい音声チャットを開始",
            "Start voice chat",
            "Start new voice chat",
            "Start voice",
        ] {
            assert!(is_voice_chat(name), "{name}");
            assert!(!is_dot_profile(name), "{name}");
        }
        // What the backend searches the window for finds every one of them.
        for name in LANDMARK_NAMES {
            assert!(is_dot_profile(name) || is_voice_chat(name), "{name}");
            assert!(
                LANDMARK_FRAGMENTS
                    .iter()
                    .any(|part| name.to_lowercase().contains(&part.to_lowercase())),
                "{name}"
            );
        }
        for name in [
            "モモのプロフィールを開く",
            "Open Momo\u{2019}s profile",
            "CLOSE MOMO'S PROFILE",
        ] {
            assert!(is_dot_profile(name), "{name}");
            assert!(LANDMARK_FRAGMENTS
                .iter()
                .any(|part| name.to_lowercase().contains(&part.to_lowercase())));
        }
        for name in ["音声入力", "Dictate", "音声チャットを停止", "Voice"] {
            assert!(!is_voice_chat(name), "{name}");
        }
        for name in ["dot", "Dot", "DOT", " dot "] {
            assert!(is_dot_entry(name), "{name}");
        }
        for name in ["dots", "your dot", "", "do t", "ドット"] {
            assert!(!is_dot_entry(name), "{name}");
        }
        for aria in [
            "current=page",
            "expanded=false;current=page",
            " current = page ;x=y",
        ] {
            assert!(aria_current_page(aria), "{aria}");
        }
        for aria in [
            "",
            "current=false",
            "current=step",
            "page",
            "selected=true",
            "xcurrent=page",
        ] {
            assert!(!aria_current_page(aria), "{aria}");
        }
    }

    #[test]
    fn the_dots_screen_needs_its_own_sign_and_no_sign_of_an_ordinary_chat() {
        assert!(dot_screen().on_dot());
        assert!(dot_recording().on_dot());
        assert!(!chat_screen(true).on_dot());
        assert!(!chat_screen(false).on_dot());
        assert!(!DotsControls::default().on_dot());

        // The sidebar marks the dot as the current page.
        let mut controls = DotsControls::default();
        controls.see_dot_entry(true, Availability::Ready);
        assert!(controls.on_dot());
        // A second entry called "dot" (a chat of that name): neither is
        // trusted, and neither is invoked.
        controls.see_dot_entry(false, Availability::Ready);
        assert!(!controls.on_dot());
        assert_eq!(controls.sidebar(), Availability::Ambiguous);

        // The two kinds of evidence disagree: not the dot.
        let mut controls = dot_screen();
        controls.see_button(VOICE_CHAT, true);
        assert!(!controls.on_dot());
        let mut controls = DotsControls::default();
        controls.see_dot_entry(true, Availability::Ready);
        controls.see_button("Start voice chat", false);
        assert!(!controls.on_dot());
    }

    #[test]
    fn a_control_is_only_invoked_where_a_fresh_read_allows_it() {
        use DotsButton::{Cancel, Dictate, FinishAndSend, Send, Stop};
        use DotsDestination::{CurrentChat, Dot};
        // Starting needs the dot's screen when the destination is the dot.
        assert!(dot_screen().allows(Dot, Dictate));
        assert!(!chat_screen(true).allows(Dot, Dictate));
        assert!(chat_screen(true).allows(CurrentChat, Dictate));
        // A disabled or duplicated control is never invoked.
        let mut controls = DotsControls::default();
        controls.see_button(PROFILE, true);
        controls.see_button("音声入力", false);
        assert!(!controls.allows(Dot, Dictate));
        let mut controls = dot_screen();
        controls.see_button("Dictate", true);
        assert!(!controls.allows(Dot, Dictate));

        // "Send" during a recording: on the dot's screen only, with the
        // recording in plain sight and no separate "finish and send".
        let recording = dot_recording();
        assert!(recording.allows(Dot, Send));
        assert!(!recording.allows(CurrentChat, Send));
        assert!(!recording.allows(Dot, Dictate));
        assert!(recording.allows(Dot, Cancel) && recording.allows(CurrentChat, Cancel));
        let mut starting = recording;
        starting.starting = true;
        assert!(!starting.allows(Dot, Send));
        let mut both = recording;
        both.see_button("音声入力を終了して送信", true);
        assert!(!both.allows(Dot, Send));
        assert!(both.allows(Dot, FinishAndSend));
        let mut elsewhere = DotsControls::default();
        elsewhere.see_button(VOICE_CHAT, true);
        elsewhere.see_button("音声入力を停止", true);
        elsewhere.see_button("文字起こしして送信する", true);
        elsewhere.see_button("送信", true);
        assert!(!elsewhere.allows(Dot, Send));
        assert!(!elsewhere.allows(Dot, FinishAndSend));
        assert!(elsewhere.allows(CurrentChat, FinishAndSend));
        // Stopping never sends, so it is allowed anywhere.
        assert!(elsewhere.allows(Dot, Stop));
        // At rest, "Send" needs the dot's screen as well.
        assert!(dot_screen().allows(Dot, Send));
        let mut chat = chat_screen(false);
        chat.see_button("送信", true);
        assert!(!chat.allows(Dot, Send));
        assert!(chat.allows(CurrentChat, Send));
    }

    #[test]
    fn on_the_dots_screen_dictation_starts_at_once_without_going_anywhere() {
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, step) = to_dot(&mut ui);
        assert_eq!(step, StartStep::Requested);
        assert_eq!(ui.invoked, [DotsButton::Dictate]);
        assert!(ui.routes.is_empty());
        assert_eq!((ui.opened, ui.toggles), (1, 0));
        assert!(session.obstacle().is_none());

        // A dictation that is already running there is taken over as it is.
        let mut ui = Mock {
            controls: dot_recording(),
            ..Mock::default()
        };
        let (_, step) = to_dot(&mut ui);
        assert_eq!(step, StartStep::Requested);
        assert!(ui.invoked.is_empty() && ui.routes.is_empty());
    }

    #[test]
    fn from_another_chat_the_sidebar_entry_is_invoked_once_and_dictation_waits_for_the_dot() {
        let mut ui = Mock {
            controls: chat_screen(true),
            ..Mock::default()
        };
        let (mut session, step) = to_dot(&mut ui);
        assert_eq!(step, StartStep::Opening);
        assert_eq!(ui.routes, [DotRoute::Sidebar]);
        // Nothing is dictated into the chat that is still shown.
        assert!(ui.invoked.is_empty());
        for _ in 0..5 {
            assert_eq!(session.advance(&mut ui, false).unwrap(), StartStep::Opening);
        }
        assert_eq!(ui.routes, [DotRoute::Sidebar]);
        assert!(ui.invoked.is_empty());

        // The dot appears, first without its dictation button.
        let mut bare = DotsControls::default();
        bare.see_button(PROFILE, true);
        ui.controls = bare;
        assert_eq!(session.advance(&mut ui, true).unwrap(), StartStep::Opening);
        assert!(ui.invoked.is_empty());
        assert!(session.obstacle().is_some());
        ui.controls = dot_screen();
        assert_eq!(
            session.advance(&mut ui, true).unwrap(),
            StartStep::Requested
        );
        assert_eq!(ui.invoked, [DotsButton::Dictate]);
        assert_eq!(ui.routes, [DotRoute::Sidebar]);
        assert_eq!(ui.toggles, 0);
    }

    #[test]
    fn the_shortcut_follows_only_when_the_sidebar_did_nothing_and_is_sent_once() {
        let mut ui = Mock {
            controls: chat_screen(true),
            ..Mock::default()
        };
        let (mut session, _) = to_dot(&mut ui);
        assert_eq!(session.advance(&mut ui, false).unwrap(), StartStep::Opening);
        assert_eq!(ui.routes, [DotRoute::Sidebar]);
        for _ in 0..10 {
            assert_eq!(session.advance(&mut ui, true).unwrap(), StartStep::Opening);
        }
        assert_eq!(ui.routes, [DotRoute::Sidebar, DotRoute::Shortcut]);
        assert!(ui.invoked.is_empty());
        assert_eq!(ui.toggles, 0);
    }

    #[test]
    fn without_a_sidebar_the_shortcut_is_sent_once() {
        let mut ui = Mock {
            controls: chat_screen(false),
            after_navigation: Some(dot_screen()),
            ..Mock::default()
        };
        let (mut session, step) = to_dot(&mut ui);
        assert_eq!(step, StartStep::Opening);
        assert_eq!(ui.routes, [DotRoute::Shortcut]);
        assert!(ui.invoked.is_empty());
        assert_eq!(
            session.advance(&mut ui, false).unwrap(),
            StartStep::Requested
        );
        assert_eq!(ui.invoked, [DotsButton::Dictate]);
        assert_eq!(ui.routes, [DotRoute::Shortcut]);

        // Two entries called "dot": the sidebar is not used at all.
        let mut controls = chat_screen(true);
        controls.see_dot_entry(false, Availability::Ready);
        let mut ui = Mock {
            controls,
            ..Mock::default()
        };
        let (mut session, _) = to_dot(&mut ui);
        for _ in 0..10 {
            assert_eq!(session.advance(&mut ui, true).unwrap(), StartStep::Opening);
        }
        assert_eq!(ui.routes, [DotRoute::Shortcut]);
    }

    #[test]
    fn a_shortcut_that_could_not_be_sent_is_asked_again_and_explains_itself() {
        let mut ui = Mock {
            controls: chat_screen(false),
            refuse_shortcut: true,
            ..Mock::default()
        };
        let (mut session, step) = to_dot(&mut ui);
        assert_eq!(step, StartStep::Opening);
        assert_eq!(session.advance(&mut ui, false).unwrap(), StartStep::Opening);
        assert!(ui.routes.is_empty());
        assert_eq!(session.obstacle(), Some("a key is held"));
        ui.refuse_shortcut = false;
        for _ in 0..3 {
            assert_eq!(session.advance(&mut ui, false).unwrap(), StartStep::Opening);
        }
        assert_eq!(ui.routes, [DotRoute::Shortcut]);
        assert!(ui.invoked.is_empty());
    }

    #[test]
    fn a_dot_that_never_appears_is_never_dictated_to_and_no_dictation_key_is_sent() {
        for sidebar in [false, true] {
            let mut ui = Mock {
                controls: chat_screen(sidebar),
                ..Mock::default()
            };
            let (mut session, _) = to_dot(&mut ui);
            for look in 0..40 {
                assert_eq!(
                    session.advance(&mut ui, look > 12).unwrap(),
                    StartStep::Opening
                );
            }
            assert!(ui.invoked.is_empty());
            assert_eq!(ui.toggles, 0);
            assert!(ui.routes.len() <= 2);
            assert!(session.obstacle().is_some());
        }
        // Not even when the window shows no dictation button at all, which is
        // where the older destination falls back to the dictation shortcut.
        let mut ui = Mock::default();
        let (mut session, step) = to_dot(&mut ui);
        assert_eq!(step, StartStep::Opening);
        session.advance(&mut ui, true).unwrap();
        assert_eq!(ui.toggles, 0);
        assert!(ui.invoked.is_empty());
    }

    #[test]
    fn a_dictation_running_in_another_chat_is_left_alone() {
        let mut controls = chat_screen(true);
        controls.see_button("音声入力を停止", true);
        controls.see_button("文字起こしして送信する", true);
        let mut ui = Mock {
            controls,
            ..Mock::default()
        };
        assert!(DotsSession::begin(&mut ui, false, DotsDestination::Dot).is_err());
        assert!(ui.invoked.is_empty() && ui.routes.is_empty());
        assert_eq!(ui.toggles, 0);
    }

    #[test]
    fn on_the_dot_the_plain_send_button_ends_the_recording_with_exactly_one_invoke() {
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, _) = to_dot(&mut ui);
        ui.controls = dot_recording();
        assert!(session.recording(&mut ui).unwrap());
        assert_eq!(session.finish(&mut ui, true).unwrap(), FinishResult::Sent);
        assert_eq!(ui.invoked, [DotsButton::Dictate, DotsButton::Send]);
        assert_eq!(ui.toggles, 0);

        // A separate "finish and send" control is preferred where it exists.
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, _) = to_dot(&mut ui);
        let mut controls = dot_recording();
        controls.see_button("Finish dictation and send", true);
        ui.controls = controls;
        assert_eq!(session.finish(&mut ui, true).unwrap(), FinishResult::Sent);
        assert_eq!(ui.invoked, [DotsButton::Dictate, DotsButton::FinishAndSend]);

        // "Send" is there twice: stop first, and send only once it is clear.
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, _) = to_dot(&mut ui);
        let mut controls = dot_recording();
        controls.see_button("送信", true);
        controls.see_button("音声入力を停止", true);
        ui.controls = controls;
        assert_eq!(
            session.finish(&mut ui, true).unwrap(),
            FinishResult::WaitForSend
        );
        assert_eq!(ui.invoked, [DotsButton::Dictate, DotsButton::Stop]);
        ui.controls = dot_screen();
        assert!(session.try_send(&mut ui).unwrap());
        assert_eq!(
            ui.invoked,
            [DotsButton::Dictate, DotsButton::Stop, DotsButton::Send]
        );

        // Ending without sending uses the stop control and nothing else.
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, _) = to_dot(&mut ui);
        let mut controls = dot_recording();
        controls.see_button("音声入力を停止", true);
        ui.controls = controls;
        assert_eq!(
            session.finish(&mut ui, false).unwrap(),
            FinishResult::Stopped
        );
        assert_eq!(ui.invoked, [DotsButton::Dictate, DotsButton::Stop]);
    }

    #[test]
    fn nothing_is_sent_once_the_dot_is_no_longer_shown() {
        // The user moved to another chat while the recording went on.
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, _) = to_dot(&mut ui);
        let mut elsewhere = chat_screen(true);
        elsewhere.see_button("音声入力を停止", true);
        elsewhere.see_button("文字起こしして送信する", true);
        elsewhere.see_button("送信", true);
        ui.controls = elsewhere;
        assert_eq!(
            session.finish(&mut ui, true).unwrap(),
            FinishResult::LeftDot
        );
        // The recording is stopped; nothing that sends is touched.
        assert_eq!(ui.invoked, [DotsButton::Dictate, DotsButton::Stop]);
        assert_eq!(ui.toggles, 0);

        // No stop control there: nothing at all is invoked.
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, _) = to_dot(&mut ui);
        let mut elsewhere = chat_screen(false);
        elsewhere.see_button("送信", true);
        ui.controls = elsewhere;
        assert_eq!(
            session.finish(&mut ui, true).unwrap(),
            FinishResult::LeftDot
        );
        assert_eq!(ui.invoked, [DotsButton::Dictate]);

        // The dot was left between the stop and the send.
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, _) = to_dot(&mut ui);
        let mut controls = DotsControls::default();
        controls.see_button(PROFILE, true);
        controls.see_button("音声入力を停止", true);
        ui.controls = controls;
        assert_eq!(
            session.finish(&mut ui, true).unwrap(),
            FinishResult::WaitForSend
        );
        let mut elsewhere = chat_screen(true);
        elsewhere.see_button("送信", true);
        ui.controls = elsewhere;
        assert!(session.try_send(&mut ui).is_err());
        assert_eq!(ui.invoked, [DotsButton::Dictate, DotsButton::Stop]);

        // With the dot as the destination the dictation shortcut is never
        // used to end a recording either.
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, _) = to_dot(&mut ui);
        let mut bare = DotsControls::default();
        bare.see_button(PROFILE, true);
        ui.controls = bare;
        assert!(session.finish(&mut ui, true).is_err());
        assert_eq!(ui.toggles, 0);
        assert_eq!(ui.invoked, [DotsButton::Dictate]);
    }

    #[test]
    fn a_dry_run_opens_nothing_and_goes_nowhere() {
        let mut ui = Mock {
            controls: chat_screen(true),
            ..Mock::default()
        };
        let (mut session, step) = DotsSession::begin(&mut ui, true, DotsDestination::Dot).unwrap();
        assert_eq!(step, StartStep::Requested);
        assert_eq!(
            session.advance(&mut ui, true).unwrap(),
            StartStep::Requested
        );
        assert!(session.recording(&mut ui).unwrap());
        assert_eq!(session.finish(&mut ui, true).unwrap(), FinishResult::Sent);
        assert_eq!(session.abort(&mut ui).unwrap(), AbortResult::Discarded);
        assert_eq!(ui.opened, 0);
        assert!(ui.invoked.is_empty() && ui.routes.is_empty());
        assert_eq!(ui.toggles, 0);
    }

    #[test]
    fn abort_prefers_discard_then_stop_and_never_sends() {
        let mut ui = Mock::default();
        for button in DotsButton::ALL {
            ui.controls.record(button, true);
        }
        let session = start(&mut ui, false).unwrap();
        assert_eq!(session.abort(&mut ui).unwrap(), AbortResult::Discarded);
        assert_eq!(ui.invoked, [DotsButton::Cancel]);

        // No discard control: stop instead, and say that text may remain.
        let mut ui = Mock::default();
        for button in [
            DotsButton::Stop,
            DotsButton::FinishAndSend,
            DotsButton::Send,
        ] {
            ui.controls.record(button, true);
        }
        let session = start(&mut ui, false).unwrap();
        assert_eq!(
            session.abort(&mut ui).unwrap(),
            AbortResult::StoppedTextKept
        );
        assert_eq!(ui.invoked, [DotsButton::Stop]);
        assert_eq!(ui.toggles, 0);

        // The same on the dot's screen, where "Send" is live while recording.
        let mut ui = Mock {
            controls: dot_screen(),
            ..Mock::default()
        };
        let (session, _) = to_dot(&mut ui);
        ui.controls = dot_recording();
        assert_eq!(session.abort(&mut ui).unwrap(), AbortResult::Discarded);
        assert_eq!(ui.invoked, [DotsButton::Dictate, DotsButton::Cancel]);
    }

    #[test]
    fn abort_waits_while_no_cancel_or_stop_control_is_usable() {
        // Still starting: only the "starting" text, or a disabled control.
        let mut ui = Mock::default();
        ui.controls.record(DotsButton::Dictate, true);
        let session = start(&mut ui, false).unwrap();
        ui.invoked.clear();
        ui.controls = DotsControls::default();
        ui.controls.starting = true;
        assert_eq!(session.abort(&mut ui).unwrap(), AbortResult::Pending);
        ui.controls.record(DotsButton::Cancel, false);
        ui.controls.record(DotsButton::Stop, false);
        ui.controls.record(DotsButton::FinishAndSend, true);
        ui.controls.record(DotsButton::Send, true);
        assert_eq!(session.abort(&mut ui).unwrap(), AbortResult::Pending);
        assert!(ui.invoked.is_empty());
        assert_eq!(ui.toggles, 0);

        // Two candidates: refuse instead of guessing.
        let mut ui = Mock::default();
        ui.controls.record(DotsButton::Cancel, true);
        ui.controls.record(DotsButton::Cancel, true);
        let session = start(&mut ui, false).unwrap();
        assert!(session.abort(&mut ui).is_err());
        assert!(ui.invoked.is_empty());

        // Dry run: nothing is touched.
        let dry_run = start(&mut ui, true).unwrap();
        assert_eq!(dry_run.abort(&mut ui).unwrap(), AbortResult::Discarded);
        assert!(ui.invoked.is_empty());
    }

    #[test]
    fn invokes_start_and_requires_evidence_before_listening() {
        let mut ui = Mock::default();
        ui.controls.record(DotsButton::Dictate, true);
        let session = start(&mut ui, false).unwrap();
        assert_eq!(ui.invoked, [DotsButton::Dictate]);
        assert!(!session.recording(&mut ui).unwrap());
        ui.controls.starting = true;
        assert!(session.recording(&mut ui).unwrap());
        start(&mut ui, false).unwrap();
        assert_eq!(ui.invoked, [DotsButton::Dictate]);
        assert_eq!(ui.toggles, 0);
    }

    #[test]
    fn in_the_open_chat_start_falls_back_only_when_the_button_is_missing() {
        let mut ui = Mock::default();
        start(&mut ui, false).unwrap();
        assert_eq!(ui.toggles, 1);
        ui.controls.record(DotsButton::Dictate, false);
        assert!(start(&mut ui, false).is_err());
        assert_eq!(ui.toggles, 1);
        // The open chat is used as it is: nothing is opened first.
        assert!(ui.routes.is_empty());
    }

    #[test]
    fn direct_send_and_stop_only_use_different_buttons() {
        let mut ui = Mock::default();
        ui.controls.record(DotsButton::Stop, true);
        ui.controls.record(DotsButton::FinishAndSend, true);
        let session = start(&mut ui, false).unwrap();
        assert_eq!(session.finish(&mut ui, true).unwrap(), FinishResult::Sent);
        session.stop(&mut ui).unwrap();
        assert_eq!(ui.invoked, [DotsButton::FinishAndSend, DotsButton::Stop]);
        assert_eq!(ui.toggles, 0);
    }

    #[test]
    fn fallback_sends_only_after_recording_ends_and_send_is_ready() {
        let mut ui = Mock::default();
        ui.controls.record(DotsButton::Stop, true);
        let session = start(&mut ui, false).unwrap();
        assert_eq!(
            session.finish(&mut ui, true).unwrap(),
            FinishResult::WaitForSend
        );
        assert!(!session.try_send(&mut ui).unwrap());
        ui.controls = DotsControls::default();
        ui.controls.record(DotsButton::Send, true);
        assert!(session.try_send(&mut ui).unwrap());
        assert_eq!(ui.invoked, [DotsButton::Stop, DotsButton::Send]);
    }

    #[test]
    fn ambiguous_buttons_and_dry_run_do_not_invoke() {
        let mut ui = Mock::default();
        ui.controls.record(DotsButton::Stop, true);
        ui.controls.record(DotsButton::Stop, true);
        let session = start(&mut ui, false).unwrap();
        assert!(session.stop(&mut ui).is_err());
        assert!(session.finish(&mut ui, true).is_err());
        let dry_run = start(&mut ui, true).unwrap();
        assert!(dry_run.recording(&mut ui).unwrap());
        assert_eq!(dry_run.finish(&mut ui, true).unwrap(), FinishResult::Sent);
        dry_run.stop(&mut ui).unwrap();
        assert!(ui.invoked.is_empty());
        assert_eq!(ui.toggles, 0);
    }
}
