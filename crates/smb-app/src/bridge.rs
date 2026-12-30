//! WebView2 画面と Rust の間の JSON 契約（Win32 非依存の純粋処理）.
//!
//! - Rust → 画面: [`UiModel`]（[`DashboardSnapshot`] から組み立てた表示専用の値）
//! - 画面 → Rust: [`UiAction`]。[`decide`] で現在のスナップショットに照らして検証し、
//!   許可できるものだけを [`UiEffect`] にする。画面側の表示状態は信用しない。

use serde::{Deserialize, Serialize};
use smb_core::capabilities::SupportState;
use smb_core::config::{DEFAULT_SKYDIVE_LAUNCH_SHORTCUT, MAX_LISTENING_MINUTES_CEILING};
use smb_core::identity::TxSlot;
use smb_core::mode::{AudioRoutingStatus, TxMode};
use smb_core::status::{
    Attention, BridgeVisualState, FeedbackKind, NextPress, NoActionReason, PressFeedback,
};
use smb_core::target::{SkydiveState, TargetResult};
use smb_core::{tr, trf};

use crate::model::{
    guard_trigger_label, DashboardSnapshot, DetectionState, IdentityBadge, LogEntry, LogLevel,
    RxKind, TxCardView,
};
use crate::runtime::{OverlayChange, RuntimeCommand};
use crate::selector::SelectorPhase;
use crate::APP_VERSION;

/// 表示名の最大文字数。
pub const MAX_NAME_CHARS: usize = 32;

/// One side of the on-screen prompt, as the page names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiSide {
    /// Skydive.
    Skydive,
    /// Dot.
    Dots,
}

impl From<UiSide> for crate::selector::Choice {
    fn from(side: UiSide) -> Self {
        match side {
            UiSide::Skydive => Self::Skydive,
            UiSide::Dots => Self::Dots,
        }
    }
}

/// How the on-screen prompt is drawn, as the page names it. Unlike the
/// stored setting, which forgives a value it does not know, a message with
/// an unknown style is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiOverlayStyle {
    /// Names, side by side.
    Labels,
    /// Symbols, side by side.
    Icons,
    /// Symbols, one above the other.
    IconsVertical,
}

impl From<UiOverlayStyle> for smb_core::config::OverlayStyle {
    fn from(style: UiOverlayStyle) -> Self {
        match style {
            UiOverlayStyle::Labels => Self::Labels,
            UiOverlayStyle::Icons => Self::Icons,
            UiOverlayStyle::IconsVertical => Self::IconsVertical,
        }
    }
}

/// 画面から届く操作。`type` で区別する。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(missing_docs)] // 各フィールドは画面が送る JSON のキー（下の操作の説明を参照）
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum UiAction {
    /// 画面の読み込み完了（全内容の再送を要求する）。
    Ready,
    /// Dry-Run。
    SetDryRun { enabled: bool },
    /// Change selector or Dot preferences.
    SetSelectorSettings {
        settings: smb_core::config::SelectorSettings,
    },
    /// Show a silent cycle of the picker.
    PreviewSelector,
    /// How the on-screen prompt is drawn.
    SetOverlayStyle { style: UiOverlayStyle },
    /// The main colour of one side of the on-screen prompt (`#RRGGBB`).
    SetOverlayColor {
        side: UiSide,
        color: smb_core::config::Rgb,
    },
    /// Both main colours back to the ones the application ships with.
    ResetOverlayColors,
    /// The on-screen prompt back to the bottom centre of the screen, at the
    /// normal size.
    ResetOverlayPlace,
    /// Let the on-screen prompt be dragged with the mouse, or end that.
    AdjustOverlay { enabled: bool },
    /// Display language: follow Windows, Japanese or English.
    SetLanguage {
        language: smb_core::i18n::LanguageSetting,
    },
    /// スマート1回押し。
    SetSmartSinglePress { enabled: bool },
    /// TX の操作モード。
    SetTxMode { slot: u8, mode: UiMode },
    /// TX の表示名（空で既定名）。
    SetTxName { slot: u8, name: String },
    /// 手動登録。
    RegisterTx {
        slot: u8,
        #[serde(default)]
        confirmed: bool,
    },
    /// 手動登録の解除。
    ClearTx { slot: u8 },
    /// Skydive のタスク停止。
    StopTask,
    /// Skydive 操作ヘルパー（極小昇格ヘルパー）の有効化。UAC 確認が出る。
    EnableSkydiveHelper,
    /// Skydive 操作ヘルパーの切断。
    DisableSkydiveHelper,
    /// 起動ショートカット（空で未設定）。
    SetShortcut { shortcut: String },
    /// 「下ボタンで操作する」の ON/OFF。
    SetReceiverButtonControl { enabled: bool },
    /// 聞き取りの上限時間（分）。`null` でなし。
    SetMaxListeningMinutes { minutes: Option<u32> },
    /// 停止を確認できない警告を確認済みにする。
    DismissGuardWarning,
    /// 自動起動。
    SetAutostart { enabled: bool },
    /// 匿名診断レポート保存。
    ExportDiagnostics,
    /// 匿名化したログをコピー。
    CopyLog,
    /// 安全終了。
    Exit,
}

/// 画面の操作モード指定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiMode {
    /// 通常マイク。
    Normal,
    /// Skydive。
    Skydive,
}

/// 検証済みの操作が引き起こすこと。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEffect {
    /// ワーカーへ送る。
    Command(RuntimeCommand),
    /// Let the on-screen prompt be dragged with the mouse, or end that. The
    /// window does this itself: the worker is not involved.
    AdjustOverlay(bool),
    /// 全内容を再送する。
    Resend,
    /// 匿名ログをクリップボードへコピーする。
    CopyLog,
    /// アプリを安全終了する。
    Exit,
}

/// 画面からの JSON を解釈する。
pub fn parse_action(json: &str) -> Result<UiAction, String> {
    serde_json::from_str(json)
        .map_err(|error| trf!("不明な操作です: {error}", "Unknown action: {error}"))
}

fn card(snapshot: &DashboardSnapshot, slot: u8) -> Result<(TxSlot, &TxCardView), String> {
    match slot {
        1 => Ok((TxSlot::Tx1, &snapshot.tx_cards[0])),
        2 => Ok((TxSlot::Tx2, &snapshot.tx_cards[1])),
        _ => Err(trf!(
            "TX の指定が不正です: {slot}",
            "Invalid mic slot: {slot}"
        )),
    }
}

/// 手動登録の前に誤帰属リスクの確認が必要か。
fn register_needs_confirm(card: &TxCardView) -> bool {
    card.can_reconfirm_register && matches!(card.identity, IdentityBadge::Unknown { .. })
}

fn can_dismiss_warning(snapshot: &DashboardSnapshot) -> bool {
    snapshot.status.state == BridgeVisualState::StopUnconfirmedAlert
        || snapshot.guard_warning.is_some()
}

/// 画面に TX カードを出すのは、個体が実際に観測されている（または以前に
/// この 1 台を登録した）場合だけ。受信機単位のスイッチは設定の欄で扱う。
fn shows_card(card: &TxCardView) -> bool {
    card.connected && card.identity != IdentityBadge::ReceiverConsent
}

/// 秒に切り上げる（ミリ秒のままだと 200ms ごとに全体を再送してしまう）。
fn seconds(ms: Option<u64>) -> Option<u64> {
    ms.map(|ms| ms.div_ceil(1000))
}

/// Whether a press of the lower button never brings the on-screen prompt up:
/// the button controls Skydive only, and Skydive shows on screen what it is
/// doing. (The prompt can still be moved about from the settings.)
pub fn prompt_is_off(snapshot: &DashboardSnapshot) -> bool {
    snapshot.selector_settings.target == smb_core::config::ButtonTarget::Skydive
}

/// 操作を現在のスナップショットに照らして検証する。
pub fn decide(action: UiAction, snapshot: &DashboardSnapshot) -> Result<UiEffect, String> {
    use RuntimeCommand as C;
    let command = match action {
        UiAction::Ready => return Ok(UiEffect::Resend),
        UiAction::CopyLog => return Ok(UiEffect::CopyLog),
        UiAction::Exit => return Ok(UiEffect::Exit),
        UiAction::SetDryRun { enabled } => C::SetDryRun(enabled),
        UiAction::SetSelectorSettings { settings } => C::SetSelectorSettings(settings),
        UiAction::PreviewSelector => C::PreviewSelector,
        UiAction::SetOverlayStyle { style } => C::UpdateOverlay(OverlayChange::Style(style.into())),
        UiAction::SetOverlayColor { side, color } => {
            C::UpdateOverlay(OverlayChange::Color(side.into(), color))
        }
        UiAction::ResetOverlayColors => C::UpdateOverlay(OverlayChange::ResetColors),
        UiAction::ResetOverlayPlace => C::UpdateOverlay(OverlayChange::ResetPlace),
        UiAction::AdjustOverlay { enabled } => return Ok(UiEffect::AdjustOverlay(enabled)),
        UiAction::SetLanguage { language } => C::SetLanguage(language),
        UiAction::SetSmartSinglePress { enabled } => C::SetSmartSinglePress(enabled),
        UiAction::SetTxMode { slot, mode } => {
            let (slot, card) = card(snapshot, slot)?;
            if !card.can_toggle_mode {
                return Err(tr!(
                    "確認できていないマイクは切り替えられません",
                    "Can't switch an unverified mic"
                )
                .to_string());
            }
            let mode = match mode {
                UiMode::Normal => TxMode::Normal,
                UiMode::Skydive => TxMode::Skydive,
            };
            C::SetTxMode { slot, mode }
        }
        UiAction::SetTxName { slot, name } => {
            let (slot, card) = card(snapshot, slot)?;
            if card.tx_id.is_none() {
                return Err(tr!(
                    "確認できていないマイクには名前を付けられません",
                    "Can't name an unverified mic"
                )
                .to_string());
            }
            let name = name.trim();
            if name.chars().count() > MAX_NAME_CHARS {
                return Err(trf!(
                    "名前は {MAX_NAME_CHARS} 文字以内にしてください",
                    "Keep the name to {MAX_NAME_CHARS} characters or fewer"
                ));
            }
            C::SetTxDisplayName {
                slot,
                name: (!name.is_empty()).then(|| name.to_string()),
            }
        }
        UiAction::RegisterTx { slot, confirmed } => {
            let (slot, card) = card(snapshot, slot)?;
            if !card.can_reconfirm_register {
                return Err(tr!("いまは登録できません", "Can't register right now").to_string());
            }
            if register_needs_confirm(card) && !confirmed {
                return Err(tr!(
                    "確認が必要な操作です。画面の確認ダイアログから実行してください",
                    "This action needs confirmation. Use the confirmation dialog in the app window"
                )
                .to_string());
            }
            C::ReconfirmAndRegister { slot }
        }
        UiAction::ClearTx { slot } => C::ClearBinding {
            slot: card(snapshot, slot)?.0,
        },
        UiAction::StopTask => C::StopSkydiveTask,
        UiAction::EnableSkydiveHelper => {
            if !snapshot.skydive_helper.can_enable() {
                return Err(
                    tr!("Skydive 操作は確認中か、すでに有効化されています（画面の表示を確認してください）", "Skydive control is being checked or is already on (check the status in the window)")
                        .to_string(),
                );
            }
            C::EnableSkydiveHelper
        }
        UiAction::DisableSkydiveHelper => {
            if !snapshot.skydive_helper.is_connected() {
                return Err(tr!(
                    "Skydive 操作ヘルパーは接続されていません",
                    "The Skydive control helper isn't connected"
                )
                .to_string());
            }
            C::DisableSkydiveHelper
        }
        UiAction::SetShortcut { shortcut } => C::SetLaunchShortcut { shortcut },
        UiAction::SetReceiverButtonControl { enabled } => {
            if !snapshot.button_control.available {
                return Err(tr!(
                    "受信機が 1 台だけつながっているときに切り替えられます",
                    "This can be switched only while exactly one receiver is connected"
                )
                .to_string());
            }
            C::SetReceiverButtonControl(enabled)
        }
        UiAction::SetMaxListeningMinutes { minutes } => {
            if minutes.is_some_and(|m| m == 0 || m > MAX_LISTENING_MINUTES_CEILING) {
                return Err(trf!(
                    "上限時間は 1〜{MAX_LISTENING_MINUTES_CEILING} 分で入力してください",
                    "Enter a time limit from 1 to {MAX_LISTENING_MINUTES_CEILING} minutes"
                ));
            }
            C::SetMaxListeningMinutes(minutes)
        }
        UiAction::DismissGuardWarning => {
            if !can_dismiss_warning(snapshot) {
                return Err(tr!(
                    "確認済みにする警告はありません",
                    "There's no warning to dismiss"
                )
                .to_string());
            }
            C::DismissGuardWarning
        }
        UiAction::SetAutostart { enabled } => C::SetAutostart(enabled),
        UiAction::ExportDiagnostics => C::ExportDiagnostics { destination: None },
    };
    Ok(UiEffect::Command(command))
}

/// ログを 1 行 1 件の文字列にする（コピー用）。
pub fn format_log_text(entries: &[LogEntry]) -> String {
    entries
        .iter()
        .map(LogEntry::format_line)
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// 画面へ送る内容。残り時間は秒単位で、それ以外の時刻は含めない
/// （変化がなければ送らないため）。
#[derive(Debug, Serialize)]
pub struct UiModel {
    version: &'static str,
    /// Language the text in this model is written in (`ja` or `en`).
    lang: &'static str,
    /// The stored preference (`auto`, `ja` or `en`).
    language: smb_core::i18n::LanguageSetting,
    selector_status: Option<&'static str>,
    selector_settings: smb_core::config::SelectorSettings,
    /// Look and place of the on-screen prompt.
    overlay: smb_core::config::OverlaySettings,
    dry_run: bool,
    rx: UiBadge,
    rx_capture: UiBadge,
    dots: UiBadge,
    /// 受信機が音声経路を報告したときだけ。
    audio: Option<UiBadge>,
    audio_note: String,
    status: UiStatus,
    /// 「下ボタンで操作する」スイッチ。
    button_control: UiButtonControl,
    feedback: Option<UiFeedback>,
    listening: UiListening,
    tx: Vec<UiTx>,
    /// この接続方法で見えないものの静かな補足。
    note: Option<&'static str>,
    skydive: UiSkydive,
    /// Skydive 操作ヘルパー（極小昇格ヘルパー）の状態。
    skydive_helper: UiSkydiveHelper,
    /// UIPI 権限ブロック中で、ヘルパーの有効化が必要か。
    skydive_permission_required: bool,
    /// WASAPI 実測の Skydive マイク使用状態（未取得なら `null`）。
    skydive_mic_active: Option<bool>,
    guard: Option<String>,
    settings: UiSettings,
    detection: Vec<UiDetection>,
    bulk_unbound: bool,
    capabilities: Vec<UiChip>,
    log: Vec<UiLog>,
    press: u64,
}

#[derive(Debug, Serialize)]
struct UiStatus {
    key: &'static str,
    color_name: &'static str,
    /// `#rrggbb`。
    color: String,
    label: &'static str,
    headline: String,
    next_press: String,
    next_press_key: &'static str,
    attention: Option<&'static str>,
    can_dismiss: bool,
}

#[derive(Debug, Serialize)]
struct UiButtonControl {
    /// いま切り替えられるか（受信機が 1 台だけつながっている）。
    available: bool,
    /// ON か（受信機が無いときは既定の ON）。
    enabled: bool,
}

#[derive(Debug, Serialize)]
struct UiFeedback {
    kind: &'static str,
    reason: Option<&'static str>,
    message: String,
}

#[derive(Debug, Serialize)]
struct UiListening {
    max_minutes: Option<u32>,
    remaining_s: Option<u64>,
    text: String,
}

#[derive(Debug, Serialize)]
struct UiBadge {
    text: String,
    tone: &'static str,
    hint: String,
}

#[derive(Debug, Serialize)]
struct UiTx {
    slot: u8,
    slot_label: String,
    name: String,
    user_name: String,
    can_rename: bool,
    connected: bool,
    badge: UiBadge,
    battery: Option<UiBattery>,
    mode: UiMode,
    can_mode: bool,
    mode_reason: String,
    can_register: bool,
    register_needs_confirm: bool,
    can_clear: bool,
}

#[derive(Debug, Serialize)]
struct UiBattery {
    /// 受信機が報告したゲージ生値（向き未確認。残量の段階としては描画しない）。
    gauge_raw: Option<u8>,
    charging: bool,
    /// カードに出す短い表示。
    label: String,
    text: String,
}

#[derive(Debug, Serialize)]
struct UiSkydive {
    /// "not_running" | "idle" | "listening" | "task_running" | "unknown"
    key: &'static str,
    text: &'static str,
    tone: &'static str,
    reason: String,
    active: bool,
    last: Option<String>,
}

#[derive(Debug, Serialize)]
struct UiSkydiveHelper {
    /// "disconnected" | "starting" | "connected" | "error"
    status: &'static str,
    /// 接続中のヘルパー PID（接続中のみ）。
    pid: Option<u32>,
    /// 日本語の詳細（画面のツールチップ・注記用）。
    detail_ja: String,
}

#[derive(Debug, Serialize)]
struct UiSettings {
    shortcut: String,
    default_shortcut: &'static str,
    smart_press: bool,
    autostart: bool,
    config_path: String,
}

#[derive(Debug, Serialize)]
struct UiDetection {
    name: &'static str,
    state: &'static str,
    tone: &'static str,
    detail: String,
}

#[derive(Debug, Serialize)]
struct UiChip {
    label: String,
    state: String,
    tone: &'static str,
}

#[derive(Debug, Serialize)]
struct UiLog {
    time: String,
    level: &'static str,
    warning: bool,
    message: String,
}

fn badge(text: impl Into<String>, tone: &'static str, hint: impl Into<String>) -> UiBadge {
    UiBadge {
        text: text.into(),
        tone,
        hint: hint.into(),
    }
}

fn rx_badge(s: &DashboardSnapshot) -> UiBadge {
    if !s.rx.connected {
        badge(
            tr!("未接続", "Not connected"),
            "muted",
            tr!(
                "DJI 受信機の USB 接続を検出していません",
                "No DJI receiver detected over USB"
            ),
        )
    } else if s.rx_count > 1 {
        badge(
            trf!("接続中（{} 台）", "Connected ({} receivers)", s.rx_count),
            "warn",
            tr!(
                "複数の DJI 受信機を検出しています",
                "More than one DJI receiver detected"
            ),
        )
    } else {
        let text = match s.rx.kind {
            RxKind::Standard => tr!("接続中（標準 RX）", "Connected (standard receiver)"),
            RxKind::Mobile => tr!("接続中（モバイル RX）", "Connected (mobile receiver)"),
            RxKind::CompatibleDji => tr!(
                "接続中（DJI 互換 RX）",
                "Connected (DJI-compatible receiver)"
            ),
            RxKind::Unknown => tr!("接続中（種別未確認）", "Connected (type unverified)"),
        };
        badge(text, "ok", s.rx.kind.label())
    }
}

fn rx_capture_badge(s: &DashboardSnapshot) -> UiBadge {
    match s.home.dji_capture_present {
        Some(true) => badge(
            tr!("DJI を検出", "DJI detected"),
            "ok",
            tr!(
                "Windows に有効な DJI 音声入力デバイスがあります",
                "Windows has an enabled DJI audio input device"
            ),
        ),
        Some(false) => badge(
            tr!("DJI 未検出", "DJI not detected"),
            "muted",
            tr!(
                "Windows に有効な DJI 音声入力デバイスが見つかりません",
                "No enabled DJI audio input device found in Windows"
            ),
        ),
        None => badge(
            tr!("未確認", "Unverified"),
            "muted",
            tr!(
                "Windows の音声入力デバイスを確認できていません",
                "The Windows audio input devices haven't been checked yet"
            ),
        ),
    }
}

fn dots_badge(s: &DashboardSnapshot) -> UiBadge {
    let phase = s.selector.phase;
    if s.dry_run
        && matches!(
            phase,
            SelectorPhase::DotsOpening { .. }
                | SelectorPhase::DotsStarting { .. }
                | SelectorPhase::DotsListening { .. }
                | SelectorPhase::DotsCancelling { .. }
                | SelectorPhase::DotsPending { .. }
        )
    {
        return badge(
            tr!("お試し中", "Dry run"),
            "accent",
            tr!(
                "Dry-Run で Dot の動作を試しています",
                "Trying out Dot in a dry run"
            ),
        );
    }
    match phase {
        SelectorPhase::DotsOpening { .. } => badge(
            tr!("Dot を開いています…", "Opening Dot…"),
            "accent",
            tr!(
                "ChatGPT で Dot の画面を開いています（確認できるまで録音しません）",
                "Opening Dot in ChatGPT (nothing is recorded until it is confirmed)"
            ),
        ),
        SelectorPhase::DotsStarting { .. } => badge(
            tr!("開始を確認中…", "Starting…"),
            "accent",
            tr!(
                "Dot の音声入力が始まるのを待っています",
                "Waiting for Dot dictation to start"
            ),
        ),
        SelectorPhase::DotsListening { .. } => badge(
            tr!("音声入力中", "Dictating"),
            "accent",
            tr!("Dot で音声入力中です", "Dictating in Dot"),
        ),
        SelectorPhase::DotsPending { .. } => badge(
            tr!("送信中…", "Sending…"),
            "accent",
            tr!("Dot の送信を待っています", "Waiting for Dot to send"),
        ),
        SelectorPhase::DotsCancelling { .. } => badge(
            tr!("取り消し中…", "Canceling…"),
            "accent",
            tr!(
                "Dot の音声入力を取り消しています（送信しません）",
                "Canceling Dot dictation (nothing is sent)"
            ),
        ),
        _ => match s.home.dots_window_present {
            Some(true) => badge(
                tr!("準備 OK", "Ready"),
                "ok",
                tr!("Dot の対象ウィンドウを検出しました", "Found the Dot window"),
            ),
            Some(false) => badge(
                tr!("ChatGPT 未起動", "ChatGPT not running"),
                "muted",
                tr!(
                    "Dot を使うには ChatGPT アプリを起動してください",
                    "Open the ChatGPT app to use Dot"
                ),
            ),
            None => badge(
                tr!("未確認", "Unverified"),
                "muted",
                tr!(
                    "Dot の対象ウィンドウを確認できていません",
                    "The Dot window hasn't been checked yet"
                ),
            ),
        },
    }
}

fn audio_badge(s: &DashboardSnapshot) -> Option<UiBadge> {
    if s.audio_path.is_unverified() {
        return None;
    }
    let (text, tone) = match s.audio_path.status {
        AudioRoutingStatus::MonoMixed => (tr!("受信機で混合", "Mixed in receiver"), "warn"),
        AudioRoutingStatus::StereoIndependent => (tr!("ステレオ独立", "Separate stereo"), "ok"),
        AudioRoutingStatus::SafetyTrackMixed => {
            (tr!("Safety Track 混合", "Safety Track mix"), "warn")
        }
        AudioRoutingStatus::Unverified => return None,
    };
    Some(badge(text, tone, s.audio_path.detail()))
}

fn attention_key(attention: Attention) -> &'static str {
    match attention {
        Attention::DisconnectExtraReceiver => "extra_receiver",
        Attention::UnverifiedReceiver => "unverified_receiver",
        Attention::AmbiguousTransmitter => "ambiguous_transmitter",
        Attention::ConfigureLaunchShortcut => "configure_shortcut",
        Attention::SkydiveStateUnknown => "skydive_unknown",
        Attention::AllowSkydiveControl => "allow_skydive_control",
    }
}

fn next_press_key(next: NextPress) -> &'static str {
    match next {
        NextPress::StartListening => "start_listening",
        NextPress::LaunchAndStartListening => "launch_and_start_listening",
        NextPress::StopListening => "stop_listening",
        NextPress::StopTask => "stop_task",
        NextPress::Nothing => "nothing",
    }
}

fn status_view(s: &DashboardSnapshot) -> UiStatus {
    // While Dot dictation is in progress the home screen shows the "listening"
    // colour: from the user's side a microphone session is running, whichever
    // app receives it. Anything that needs attention keeps its own colour.
    let shown = if s.selector.phase.dots_active() && s.status.state == BridgeVisualState::Ready {
        BridgeVisualState::Listening
    } else {
        s.status.state
    };
    UiStatus {
        key: shown.key(),
        color_name: shown.color_name(),
        color: format!("#{:06x}", shown.rgb()),
        label: s.status.state.label_ja(),
        headline: s.status.headline_ja.clone(),
        next_press: s.status.next_press_ja.clone(),
        next_press_key: next_press_key(s.status.next_press),
        attention: s.status.attention.map(attention_key),
        can_dismiss: s.status.state == BridgeVisualState::StopUnconfirmedAlert,
    }
}

fn feedback_view(feedback: &PressFeedback) -> UiFeedback {
    UiFeedback {
        kind: match feedback.kind {
            FeedbackKind::Done => "done",
            FeedbackKind::NothingDone => "nothing_done",
            FeedbackKind::Warning => "warning",
        },
        reason: feedback.reason.map(NoActionReason::key),
        message: feedback.message_ja.clone(),
    }
}

/// HID だけの接続では電池やケースの状態が届かないことの補足。
fn telemetry_note(s: &DashboardSnapshot) -> Option<&'static str> {
    (s.rx.connected && s.tx_cards.iter().all(|card| card.battery.is_none())).then_some(tr!(
        "この接続では、電池残量とケースの出し入れは表示されません。",
        "Battery level and case status aren't shown with this connection."
    ))
}

fn tx_view(slot: u8, card: &TxCardView) -> UiTx {
    let badge = match &card.identity {
        IdentityBadge::SerialVerified { masked_serial } => badge(
            trf!(
                "シリアル確認済 {masked_serial}",
                "Serial verified {masked_serial}"
            ),
            "ok",
            card.identity.label(),
        ),
        IdentityBadge::ManualVerified { .. } => {
            badge(tr!("登録済み", "Registered"), "ok", card.identity.label())
        }
        IdentityBadge::ReceiverConsent => badge(
            tr!("受信機単位", "Per receiver"),
            "ok",
            card.identity.label(),
        ),
        IdentityBadge::Ambiguous { .. } => badge(
            tr!("特定できないため停止中", "Off: can't identify the mic"),
            "warn",
            card.identity.label(),
        ),
        IdentityBadge::Unknown { .. } => badge(
            tr!("未登録のため停止中", "Off: not registered"),
            "warn",
            card.identity.label(),
        ),
        IdentityBadge::NotConnected => badge(
            tr!("未接続", "Not connected"),
            "muted",
            card.identity.label(),
        ),
    };
    let mode_reason = if card.can_toggle_mode {
        String::new()
    } else {
        match &card.identity {
            IdentityBadge::NotConnected => tr!(
                "マイクを接続すると切り替えられます",
                "Connect a mic to change this"
            )
            .to_string(),
            IdentityBadge::Ambiguous { reason } => reason.clone(),
            _ => tr!(
                "マイクを登録すると切り替えられます",
                "Register this mic to change this"
            )
            .to_string(),
        }
    };
    UiTx {
        slot,
        slot_label: card.slot_label.clone(),
        name: card.display_name.clone(),
        user_name: if card.display_name_is_user_set {
            card.display_name.clone()
        } else {
            String::new()
        },
        can_rename: card.tx_id.is_some(),
        connected: card.connected,
        badge,
        battery: card.battery.map(|b| UiBattery {
            gauge_raw: b.gauge_raw,
            charging: b.charging,
            label: b.short_label(),
            text: b.text(),
        }),
        mode: match card.mode {
            TxMode::Normal => UiMode::Normal,
            TxMode::Skydive => UiMode::Skydive,
        },
        can_mode: card.can_toggle_mode,
        mode_reason,
        can_register: card.can_reconfirm_register,
        register_needs_confirm: register_needs_confirm(card),
        can_clear: card.can_clear_binding,
    }
}

/// Skydive の状態を判定できないとき、Skydive カードに出す「理由と次にすること」。
///
/// 状態不明の間は下ボタンを押しても何も操作しないので、なぜ読めないのかと、
/// どうすれば戻るのかを 1 行で伝える（推測での代わりの操作はしない）。
fn unknown_cause_ja(s: &DashboardSnapshot) -> &'static str {
    if s.skydive_permission_required {
        tr!("管理者権限で動作中のため、読み取れません。「Skydive に接続…」を押してください。", "Skydive is running as administrator, so it can't be read. Choose \"Connect to Skydive…\".")
    } else if s.skydive_mic_active == Some(true) {
        tr!("Skydive はマイクを使っていますが、停止ボタンを特定できません。Skydive の画面で止めてください。", "Skydive is using the mic, but no stop button was found. Stop it in Skydive.")
    } else {
        tr!("画面の切り替え中か、未対応の画面です。数秒待つか、Skydive を確認してください。", "Skydive is changing screens or showing an unknown one. Wait a few seconds or check Skydive.")
    }
}

fn skydive_view(s: &DashboardSnapshot) -> UiSkydive {
    let (key, text, tone) = match s.skydive.state {
        SkydiveState::NotRunning => (
            "not_running",
            tr!("画面に出ていません", "Not on screen"),
            "muted",
        ),
        SkydiveState::IdleNotListening => ("idle", tr!("待機中", "Idle"), "ok"),
        SkydiveState::Listening => ("listening", tr!("聞き取り中", "Listening"), "accent"),
        SkydiveState::TaskRunning => ("task_running", tr!("作業中", "Working"), "work"),
        SkydiveState::Unknown => (
            "unknown",
            tr!("状態を確認できません", "Couldn't confirm the state"),
            "warn",
        ),
    };
    UiSkydive {
        key,
        text,
        tone,
        reason: s.skydive.reason.clone(),
        active: matches!(
            s.skydive.state,
            SkydiveState::Listening | SkydiveState::TaskRunning
        ),
        // 状態不明のときは、直近の操作より「なぜ読めないか」を優先して出す。
        last: if s.skydive.state == SkydiveState::Unknown {
            Some(unknown_cause_ja(s).to_string())
        } else {
            s.skydive.last_result.as_ref().map(last_result_text)
        },
    }
}

/// 直近の操作とその結果（Skydive カードの 1 行）。
fn last_result_text(result: &crate::model::ActionResultView) -> String {
    let outcome = match result.result {
        TargetResult::Confirmed => tr!("確認済み", "confirmed"),
        TargetResult::Unconfirmed(_) => tr!("未確認", "unconfirmed"),
        TargetResult::Rejected(_) => tr!("実行せず", "not performed"),
    };
    let dry = if result.dry_run {
        tr!("（Dry-Run）", " (dry run)")
    } else {
        ""
    };
    let action = match result.action {
        "start_listening" => tr!("聞き取り開始", "start listening"),
        "stop_listening" => tr!("聞き取り停止", "stop listening"),
        "stop_task" => tr!("タスク停止", "stop the task"),
        other => other,
    };
    trf!(
        "最後に押したとき: {action} → {outcome}{dry}。",
        "Last press: {action} → {outcome}{dry}."
    )
}

impl UiModel {
    /// スナップショットから画面表示用の値を作る。
    pub fn from_snapshot(s: &DashboardSnapshot) -> Self {
        let detection = [&s.detection.hid, &s.detection.bulk]
            .into_iter()
            .map(|status| UiDetection {
                name: status.method.label(),
                state: status.state.label(),
                tone: match status.state {
                    DetectionState::Ready => "ok",
                    DetectionState::Error => "danger",
                    DetectionState::Unverified => "warn",
                    DetectionState::NotBound | DetectionState::NotPresent => "muted",
                },
                detail: status.detail.clone(),
            })
            .collect();
        Self {
            version: APP_VERSION,
            selector_status: matches!(
                s.selector.phase,
                SelectorPhase::Selecting { .. }
            )
            .then(|| s.selector.phase.label()),
            lang: smb_core::i18n::language().tag(),
            language: s.language,
            selector_settings: s.selector_settings.clone(),
            overlay: s.overlay,
            dry_run: s.dry_run,
            rx: rx_badge(s),
            rx_capture: rx_capture_badge(s),
            dots: dots_badge(s),
            audio: audio_badge(s),
            // The headline is on the row itself: the "?" adds the rest.
            audio_note: format!(
                "{}\n{}",
                s.audio_path.detail(),
                crate::model::audio_path_note()
            ),
            status: status_view(s),
            button_control: UiButtonControl {
                available: s.button_control.available,
                enabled: s.button_control.enabled,
            },
            feedback: s.last_feedback.as_ref().map(feedback_view),
            listening: UiListening {
                max_minutes: s.listening_limit.max_minutes,
                remaining_s: seconds(s.listening_limit.remaining_ms),
                text: s.listening_limit.text(),
            },
            tx: s
                .tx_cards
                .iter()
                .zip(1u8..)
                .filter(|(card, _)| shows_card(card))
                .map(|(card, slot)| tx_view(slot, card))
                .collect(),
            note: telemetry_note(s),
            skydive: skydive_view(s),
            skydive_helper: UiSkydiveHelper {
                status: s.skydive_helper.state.key(),
                pid: s.skydive_helper.pid,
                detail_ja: s.skydive_helper.detail_ja.clone(),
            },
            skydive_permission_required: s.skydive_permission_required,
            skydive_mic_active: s.skydive_mic_active,
            guard: s
                .guard_warning
                .as_ref()
                .filter(|warning| warning.active)
                .map(|warning| {
                    trf!(
                        "聞き取り停止を確認できませんでした（{}）。Skydive の画面で状態を確認してください。",
                        "Couldn't confirm that listening stopped ({}). Check the state in the Skydive window.",
                        guard_trigger_label(warning.trigger)
                    )
                }),
            settings: UiSettings {
                shortcut: s
                    .settings
                    .skydive_launch_shortcut
                    .clone()
                    .unwrap_or_default(),
                default_shortcut: DEFAULT_SKYDIVE_LAUNCH_SHORTCUT,
                smart_press: s.settings.smart_single_press,
                autostart: s.settings.autostart_enabled,
                config_path: s.settings.config_path.clone(),
            },
            detection,
            bulk_unbound: s.detection.bulk.state == DetectionState::NotBound,
            capabilities: s
                .capabilities
                .iter()
                .map(|line| UiChip {
                    label: line.label.clone(),
                    state: line.state_label.clone(),
                    tone: match line.state {
                        SupportState::Verified => "ok",
                        SupportState::Unverified => "warn",
                        SupportState::Unsupported => "muted",
                    },
                })
                .collect(),
            log: s
                .log
                .iter()
                .map(|entry| UiLog {
                    time: format!(
                        "{}:{:03}",
                        entry.timestamp_ms / 1000,
                        entry.timestamp_ms % 1000
                    ),
                    level: entry.level.tag(),
                    warning: entry.level == LogLevel::Warning,
                    message: entry.message.clone(),
                })
                .collect(),
            press: s.press_seq,
        }
    }

    /// JSON 文字列にする。
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "null".to_string())
    }
}

/// 埋め込みの画面（CSS と JS を 1 つの HTML にまとめる）。
pub fn page_html() -> String {
    page_html_in(smb_core::i18n::language())
}

/// The page with its text written in `language` from the very first paint
/// (the script reads `<html lang>` before the first model arrives).
fn page_html_in(language: smb_core::i18n::Language) -> String {
    include_str!("../assets/index.html")
        .replacen(
            "<html lang=\"ja\">",
            &format!("<html lang=\"{}\">", language.tag()),
            1,
        )
        .replace("/*__STYLE__*/", include_str!("../assets/style.css"))
        .replace("/*__SCRIPT__*/", include_str!("../assets/app.js"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page script with `\n` line ends, however the file was checked out:
    /// a checkout on Windows may have `\r\n`, and `include_str!` keeps them.
    /// For the tests that look at more than one line of it.
    fn page_script() -> String {
        include_str!("../assets/app.js").replace("\r\n", "\n")
    }
    use crate::model::{
        build_snapshot, DetectionStatusView, DiagnosticMode, ReceiverFacts, SnapshotFacts,
    };
    use smb_core::capabilities::CapabilityMatrix;
    use smb_core::config::AppConfig;
    use smb_core::identity::TxId;
    use smb_dji::duml::ReceiverModel;
    use smb_skydive::uia::UiSnapshot;

    fn snapshot(connected: bool) -> DashboardSnapshot {
        build_snapshot(SnapshotFacts {
            home: crate::model::HomeStatus::default(),
            selector: crate::model::SelectorView::default(),
            config: AppConfig::default(),
            dry_run: true,
            diagnostic_mode: DiagnosticMode::Normal,
            receiver: connected.then(|| ReceiverFacts {
                instance_id: "usb:vid_2ca3:pid_4015:mi_04".to_string(),
                model: ReceiverModel::MicMini2S,
            }),
            audio_routing: None,
            observations: Vec::new(),
            attributions: Vec::new(),
            rx_manual_binding: None,
            rx_manual_registration_available: connected,
            skydive: smb_skydive::evaluate_snapshot(&UiSnapshot::not_running()),
            skydive_helper: crate::model::SkydiveHelperView::disconnected(),
            last_result: None,
            guard_warning: None,
            detection: DetectionStatusView::default(),
            autostart_enabled: false,
            config_path: "config.json".to_string(),
            control: crate::model::ControlFacts::default(),
            capabilities: CapabilityMatrix::default(),
            log: vec![LogEntry::info(1500, "</script>")],
            now_ms: 1,
        })
    }

    /// TX1 に、個体を確認できていないマイクが見えている状態（登録を申し込める）。
    fn unverified() -> DashboardSnapshot {
        let mut s = snapshot(true);
        let card = &mut s.tx_cards[0];
        card.identity = IdentityBadge::Unknown {
            reason: "unverified".to_string(),
        };
        card.tx_id = None;
        card.can_toggle_mode = false;
        card.can_clear_binding = false;
        card.can_reconfirm_register = true;
        s
    }

    fn verified() -> DashboardSnapshot {
        let mut s = snapshot(true);
        s.tx_cards[0].can_toggle_mode = true;
        s.tx_cards[0].tx_id = Some(TxId::ManualBinding("a".to_string()));
        s
    }

    fn all_actions() -> Vec<UiAction> {
        use UiAction as A;
        vec![
            A::Ready,
            A::SetDryRun { enabled: false },
            A::SetSmartSinglePress { enabled: true },
            A::SetTxMode {
                slot: 1,
                mode: UiMode::Skydive,
            },
            A::SetTxName {
                slot: 1,
                name: "左の人".to_string(),
            },
            A::RegisterTx {
                slot: 1,
                confirmed: true,
            },
            A::ClearTx { slot: 2 },
            A::StopTask,
            A::EnableSkydiveHelper,
            A::DisableSkydiveHelper,
            A::SetShortcut {
                shortcut: "Ctrl+Shift+S".to_string(),
            },
            A::SetReceiverButtonControl { enabled: false },
            A::SetMaxListeningMinutes { minutes: Some(10) },
            A::SetMaxListeningMinutes { minutes: None },
            A::DismissGuardWarning,
            A::SetAutostart { enabled: true },
            A::SetOverlayStyle {
                style: UiOverlayStyle::IconsVertical,
            },
            A::SetOverlayColor {
                side: UiSide::Dots,
                color: smb_core::config::Rgb(0x12, 0xab, 0xef),
            },
            A::ResetOverlayColors,
            A::ResetOverlayPlace,
            A::AdjustOverlay { enabled: true },
            A::ExportDiagnostics,
            A::CopyLog,
            A::Exit,
        ]
    }

    /// The messages the settings page really sends when the "Controls" and
    /// "Order" selects change (captured from the page in a headless browser):
    /// the whole settings object as the page received it, `mode` included.
    #[test]
    fn the_settings_page_messages_for_the_button_target_and_order_are_accepted() {
        use smb_core::config::{ButtonTarget, SelectorOrder};
        for (target, expected) in [
            ("both", ButtonTarget::Both),
            ("skydive", ButtonTarget::Skydive),
            ("dots", ButtonTarget::Dots),
        ] {
            let json = format!(
                r#"{{"type":"set_selector_settings","settings":{{"beat_ms":1200,"dots_max_minutes":5,"dots_submit_delay_ms":400,"dots_submit_key":"enter","mode":"beat","order":"dots_first","target":"{target}","undo_ms":1500}}}}"#
            );
            let Ok(UiAction::SetSelectorSettings { settings }) = parse_action(&json) else {
                panic!("{json}");
            };
            assert_eq!(settings.target, expected);
            assert_eq!(settings.order, SelectorOrder::DotsFirst);
            assert_eq!((settings.beat_ms, settings.undo_ms), (1_200, 1_500));
        }

        // What the page holds is what the model gave it: changing one field
        // of that object and sending it back is always a valid message.
        let model: serde_json::Value =
            serde_json::from_str(&UiModel::from_snapshot(&snapshot(true)).to_json()).unwrap();
        let mut settings = model["selector_settings"].clone();
        assert_eq!(settings["target"], "both");
        assert_eq!(settings["mode"], "beat");
        settings["target"] = "dots".into();
        let json = serde_json::json!({ "type": "set_selector_settings", "settings": settings });
        let Ok(UiAction::SetSelectorSettings { settings }) = parse_action(&json.to_string()) else {
            panic!("{json}");
        };
        assert_eq!(settings.target, ButtonTarget::Dots);

        // A message from a page of the one-tap build is not an error either.
        let old = r#"{"type":"set_selector_settings","settings":{"mode":"one_tap","default_rule":"auto","grace_ms":950,"last_used":"dots","undo_ms":1500,"order":"skydive_first","beat_ms":900,"dots_submit_key":"enter","dots_submit_delay_ms":400,"dots_max_minutes":5}}"#;
        let Ok(UiAction::SetSelectorSettings { settings }) = parse_action(old) else {
            panic!("{old}");
        };
        assert_eq!(settings.target, ButtonTarget::Both);
    }

    /// The messages the "On-screen prompt" rows of the settings page send.
    #[test]
    fn the_settings_page_messages_for_the_on_screen_prompt_are_accepted() {
        use crate::selector::Choice;
        use smb_core::config::{OverlaySettings, OverlayStyle, Rgb};
        let s = snapshot(true);
        let command = |json: &str| match decide(parse_action(json).unwrap(), &s) {
            Ok(UiEffect::Command(RuntimeCommand::UpdateOverlay(change))) => change,
            other => panic!("{json}: {other:?}"),
        };
        for (name, style) in [
            ("labels", OverlayStyle::Labels),
            ("icons", OverlayStyle::Icons),
            ("icons_vertical", OverlayStyle::IconsVertical),
        ] {
            let json = format!(r#"{{"type":"set_overlay_style","style":"{name}"}}"#);
            assert_eq!(command(&json), OverlayChange::Style(style));
        }
        // A colour input gives lower-case `#rrggbb`; upper case is the same.
        assert_eq!(
            command(r##"{"type":"set_overlay_color","side":"skydive","color":"#ff8800"}"##),
            OverlayChange::Color(Choice::Skydive, Rgb(255, 136, 0))
        );
        assert_eq!(
            command(r##"{"type":"set_overlay_color","side":"dots","color":"#AA5AFF"}"##),
            OverlayChange::Color(Choice::Dots, Rgb(170, 90, 255))
        );
        assert_eq!(
            command(r#"{"type":"reset_overlay_colors"}"#),
            OverlayChange::ResetColors
        );
        assert_eq!(
            command(r#"{"type":"reset_overlay_place"}"#),
            OverlayChange::ResetPlace
        );
        // Dragging is the window's own business: nothing goes to the worker.
        for (json, enabled) in [
            (r#"{"type":"adjust_overlay","enabled":true}"#, true),
            (r#"{"type":"adjust_overlay","enabled":false}"#, false),
        ] {
            assert_eq!(
                decide(parse_action(json).unwrap(), &s),
                Ok(UiEffect::AdjustOverlay(enabled))
            );
        }
        // Anything that is not a style, a side or a colour is refused, and
        // the page cannot place the prompt by message: only a drag does.
        for json in [
            r#"{"type":"set_overlay_style","style":"logo"}"#,
            r#"{"type":"set_overlay_style"}"#,
            r##"{"type":"set_overlay_color","side":"skydive","color":"#ff880"}"##,
            r##"{"type":"set_overlay_color","side":"skydive","color":"ff8800"}"##,
            r##"{"type":"set_overlay_color","side":"skydive","color":"#gg8800"}"##,
            r#"{"type":"set_overlay_color","side":"skydive","color":"red"}"#,
            r##"{"type":"set_overlay_color","side":"codex","color":"#ff8800"}"##,
            r##"{"type":"set_overlay_color","color":"#ff8800"}"##,
            r#"{"type":"adjust_overlay"}"#,
            r#"{"type":"adjust_overlay","enabled":"yes"}"#,
            r#"{"type":"set_overlay_place","x":0,"y":0}"#,
            r#"{"type":"update_overlay","x":0,"y":0}"#,
        ] {
            assert!(parse_action(json).is_err(), "{json}");
        }

        // The page is told what is stored, in the words it sends back.
        let model: serde_json::Value =
            serde_json::from_str(&UiModel::from_snapshot(&s).to_json()).unwrap();
        assert_eq!(
            model["overlay"],
            serde_json::json!({
                "style": "icons",
                "x": 5000,
                "y": 10000,
                "skydive_color": "#409cff",
                "dots_color": "#3ee0a0",
                "scale_pct": 100,
            })
        );
        let mut custom = s.clone();
        custom.overlay = OverlaySettings {
            style: OverlayStyle::IconsVertical,
            x: 10_000,
            y: 5_000,
            skydive_color: Rgb(255, 136, 0),
            dots_color: Rgb(170, 90, 255),
            scale_pct: 150,
        };
        let model: serde_json::Value =
            serde_json::from_str(&UiModel::from_snapshot(&custom).to_json()).unwrap();
        assert_eq!(model["overlay"]["style"], "icons_vertical");
        assert_eq!(model["overlay"]["skydive_color"], "#ff8800");
        let back = serde_json::json!({
            "type": "set_overlay_color",
            "side": "dots",
            "color": model["overlay"]["dots_color"],
        });
        assert_eq!(
            command(&back.to_string()),
            OverlayChange::Color(Choice::Dots, Rgb(170, 90, 255))
        );
        let back = serde_json::json!({
            "type": "set_overlay_style",
            "style": model["overlay"]["style"],
        });
        assert_eq!(
            command(&back.to_string()),
            OverlayChange::Style(OverlayStyle::IconsVertical)
        );
    }

    #[test]
    fn every_action_round_trips_through_json() {
        for action in all_actions() {
            let json = serde_json::to_string(&action).unwrap();
            assert_eq!(parse_action(&json), Ok(action), "{json}");
        }
    }

    #[test]
    fn page_sends_only_known_action_types() {
        let script = include_str!("../assets/app.js");
        for action in all_actions() {
            let value = serde_json::to_value(&action).unwrap();
            let name = value["type"].as_str().unwrap();
            assert!(script.contains(&format!("'{name}'")), "app.js lacks {name}");
        }
    }

    #[test]
    fn unknown_or_malformed_actions_are_rejected() {
        for json in [
            "",
            "{}",
            r#"{"type":"format_disk"}"#,
            // 廃止した「一時停止」スイッチの操作は、もう受け付けない。
            r#"{"type":"set_master","enabled":true}"#,
            // 下ボタンの許可の手順は無くなった。その操作も、もう受け付けない。
            r#"{"type":"begin_press_to_consent"}"#,
            r#"{"type":"cancel_press_to_consent"}"#,
            r#"{"type":"revoke_receiver_consent"}"#,
            // 音量アップ抑止は設定不要の自動になったので、画面からの操作も受け付けない。
            r#"{"type":"set_suppress_volume","enabled":true,"confirmed":true}"#,
            r#"{"type":"set_suppress_volume","enabled":false}"#,
            r#"{"type":"set_dry_run"}"#,
            r#"{"type":"set_dry_run","enabled":1}"#,
            r#"{"type":"set_tx_mode","slot":1,"mode":"other"}"#,
        ] {
            assert!(parse_action(json).is_err(), "{json}");
        }
    }

    #[test]
    fn dangerous_actions_require_confirmation() {
        let s = unverified();
        let json = r#"{"type":"register_tx","slot":1}"#;
        assert!(decide(parse_action(json).unwrap(), &s).is_err(), "{json}");
        assert_eq!(
            decide(
                UiAction::RegisterTx {
                    slot: 1,
                    confirmed: true
                },
                &s
            ),
            Ok(UiEffect::Command(RuntimeCommand::ReconfirmAndRegister {
                slot: TxSlot::Tx1
            }))
        );
    }

    #[test]
    fn unverified_transmitters_cannot_be_renamed_or_switched() {
        let s = unverified();
        for action in [
            UiAction::SetTxMode {
                slot: 1,
                mode: UiMode::Skydive,
            },
            UiAction::SetTxName {
                slot: 1,
                name: "x".to_string(),
            },
            UiAction::ClearTx { slot: 3 },
        ] {
            assert!(decide(action, &s).is_err());
        }
        assert_eq!(
            decide(
                UiAction::SetTxName {
                    slot: 1,
                    name: "  ".to_string()
                },
                &verified()
            ),
            Ok(UiEffect::Command(RuntimeCommand::SetTxDisplayName {
                slot: TxSlot::Tx1,
                name: None
            }))
        );
    }

    fn command(action: UiAction, s: &DashboardSnapshot) -> Result<RuntimeCommand, String> {
        match decide(action, s)? {
            UiEffect::Command(command) => Ok(command),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_lower_button_switch_reaches_the_worker_only_with_one_receiver() {
        use RuntimeCommand as C;
        use UiAction as A;
        // 受信機が無いときは、切り替えるものがない。
        let s = snapshot(false);
        assert!(!s.button_control.available);
        for enabled in [true, false] {
            assert!(decide(A::SetReceiverButtonControl { enabled }, &s).is_err());
        }
        // 受信機がつながっていれば、許可の手順なしでそのまま切り替えられる。
        let s = snapshot(true);
        assert!(s.button_control.available);
        assert!(s.button_control.enabled);
        for enabled in [false, true] {
            assert_eq!(
                command(A::SetReceiverButtonControl { enabled }, &s),
                Ok(C::SetReceiverButtonControl(enabled))
            );
        }
    }

    #[test]
    fn listening_limit_and_warning_dismissal_are_checked() {
        use UiAction as A;
        let mut s = snapshot(false);
        for minutes in [Some(0), Some(MAX_LISTENING_MINUTES_CEILING + 1)] {
            assert!(decide(A::SetMaxListeningMinutes { minutes }, &s).is_err());
        }
        for minutes in [None, Some(1), Some(30), Some(MAX_LISTENING_MINUTES_CEILING)] {
            assert_eq!(
                command(A::SetMaxListeningMinutes { minutes }, &s),
                Ok(RuntimeCommand::SetMaxListeningMinutes(minutes))
            );
        }
        assert!(decide(A::DismissGuardWarning, &s).is_err());
        s.status.state = BridgeVisualState::StopUnconfirmedAlert;
        assert_eq!(
            command(A::DismissGuardWarning, &s),
            Ok(RuntimeCommand::DismissGuardWarning)
        );
        assert!(UiModel::from_snapshot(&s).status.can_dismiss);
    }

    #[test]
    fn helper_actions_are_accepted_only_in_matching_helper_states() {
        use UiAction as A;
        let mut s = snapshot(true);
        assert_eq!(
            command(A::EnableSkydiveHelper, &s),
            Ok(RuntimeCommand::EnableSkydiveHelper)
        );
        assert!(decide(A::DisableSkydiveHelper, &s).is_err());

        // 確認中は有効化も切断も受け付けない（二重押し・途中切断を防ぐ）。
        s.skydive_helper = crate::model::SkydiveHelperView::starting();
        assert!(decide(A::EnableSkydiveHelper, &s).is_err());
        assert!(decide(A::DisableSkydiveHelper, &s).is_err());

        // 接続中は有効化を受け付けず、切断だけ受け付ける。
        s.skydive_helper = crate::model::SkydiveHelperView::connected(4242);
        assert!(decide(A::EnableSkydiveHelper, &s).is_err());
        assert_eq!(
            command(A::DisableSkydiveHelper, &s),
            Ok(RuntimeCommand::DisableSkydiveHelper)
        );

        // エラー状態からは再試行できる。
        s.skydive_helper = crate::model::SkydiveHelperView::error("失敗（テスト）");
        assert_eq!(
            command(A::EnableSkydiveHelper, &s),
            Ok(RuntimeCommand::EnableSkydiveHelper)
        );
        assert!(decide(A::DisableSkydiveHelper, &s).is_err());
    }

    #[test]
    fn home_separates_receiver_audio_and_dots_state() {
        let mut s = snapshot(true);
        s.dry_run = false;
        s.home.dji_capture_present = Some(false);
        s.home.dots_window_present = Some(false);
        let ui = UiModel::from_snapshot(&s);
        assert_eq!(ui.rx.text, "接続中（標準 RX）");
        assert_eq!(ui.rx_capture.text, "DJI 未検出");
        assert_eq!(ui.dots.text, "ChatGPT 未起動");
        assert!(ui.selector_status.is_none());

        s.rx.kind = RxKind::Mobile;
        s.home.dji_capture_present = Some(true);
        s.home.dots_window_present = Some(true);
        let ui = UiModel::from_snapshot(&s);
        assert_eq!(ui.rx.text, "接続中（モバイル RX）");
        assert_eq!(ui.rx_capture.text, "DJI を検出");
        assert_eq!(ui.dots.text, "準備 OK");

        s.selector.phase = SelectorPhase::DotsListening {
            started_ms: 0,
            expires_ms: 30_000,
            delay_ms: 400,
            submit: true,
            undo_ms: 0,
        };
        assert_eq!(UiModel::from_snapshot(&s).dots.text, "音声入力中");
        assert_eq!(UiModel::from_snapshot(&snapshot(false)).rx.text, "未接続");
    }

    #[test]
    fn model_carries_the_helper_and_wasapi_state() {
        let mut s = snapshot(true);
        s.skydive_helper = crate::model::SkydiveHelperView::connected(4242);
        s.skydive_permission_required = false;
        s.skydive_mic_active = Some(true);
        let model = UiModel::from_snapshot(&s);
        let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
        assert_eq!(json["skydive_helper"]["status"], "connected");
        assert_eq!(json["skydive_helper"]["pid"], 4242);
        assert!(json["skydive_helper"]["detail_ja"]
            .as_str()
            .unwrap()
            .contains("PID 4242"));
        assert_eq!(json["skydive_permission_required"], false);
        assert_eq!(json["skydive_mic_active"], true);

        s.skydive_helper = crate::model::SkydiveHelperView::disconnected();
        s.skydive_helper.detail_ja = "管理者の確認がキャンセルされました".to_string();
        s.skydive_permission_required = true;
        s.skydive_mic_active = Some(false);
        let model = UiModel::from_snapshot(&s);
        let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
        assert_eq!(json["skydive_helper"]["status"], "disconnected");
        assert!(json["skydive_helper"]["pid"].is_null());
        assert!(json["skydive_helper"]["detail_ja"]
            .as_str()
            .unwrap()
            .contains("キャンセル"));
        assert_eq!(json["skydive_permission_required"], true);
        assert_eq!(json["skydive_mic_active"], false);

        // 未取得（None）は null で正直に表す。
        s.skydive_mic_active = None;
        let model = UiModel::from_snapshot(&s);
        let json: serde_json::Value = serde_json::from_str(&model.to_json()).unwrap();
        assert!(json["skydive_mic_active"].is_null());
    }

    #[test]
    fn the_skydive_state_has_a_key_the_page_can_branch_on() {
        let mut s = snapshot(true);
        for (state, key) in [
            (SkydiveState::NotRunning, "not_running"),
            (SkydiveState::IdleNotListening, "idle"),
            (SkydiveState::Listening, "listening"),
            (SkydiveState::TaskRunning, "task_running"),
            (SkydiveState::Unknown, "unknown"),
        ] {
            s.skydive.state = state;
            let json: serde_json::Value =
                serde_json::from_str(&UiModel::from_snapshot(&s).to_json()).unwrap();
            assert_eq!(json["skydive"]["key"], key, "{state:?}");
            assert!(!json["skydive"]["text"].as_str().unwrap().is_empty());
        }
    }

    #[test]
    fn home_shows_connections_and_diagnostics_owns_microphone_usage() {
        let html = include_str!("../assets/index.html");
        let at = |needle: &str| html.find(needle).unwrap_or_else(|| panic!("{needle}"));
        let hero = at("id=\"hero\"");
        let rx = at("id=\"rx\"");
        let capture = at("id=\"rx-capture\"");
        let connect = at("id=\"sky-helper\"");
        let state = at("id=\"sky-state\"");
        let dots = at("id=\"dots-state\"");
        let cards = at("id=\"cards\"");
        let settings = at("id=\"tab-settings\"");
        let diagnostics = at("id=\"tab-diagnostics\"");
        let mic_use = at("id=\"sky-mic\"");
        // ホームは 1 つのまとまり: 受信機 → Windows の音声入力 → Skydive → Dot。
        // そのあとは、マイクごとのカード（あるときだけ）と注記しかない。
        assert!(hero < rx && rx < capture && capture < connect);
        assert!(connect < state && state < dots && dots < cards);
        assert!(cards < settings && settings < diagnostics && diagnostics < mic_use);
        let home = &html[at("id=\"tab-dashboard\"")..settings];
        assert_eq!(home.matches("class=\"row\"").count(), 4);
        assert_eq!(home.matches("<section").count(), 1);
        assert!(!home.contains("group-label"));
        assert_eq!(html.matches("id=\"sky-mic\"").count(), 1);
        // 接続のボタンは、どれも同じ「Skydive に接続…」と書く（文言はスクリプトの辞書にある）。
        let script = include_str!("../assets/app.js");
        assert!(script.contains("'helper.connect': ['Skydive に接続…', 'Connect to Skydive…'],"));
        for id in ["hero-enable-helper", "enable-helper"] {
            at(&format!("id=\"{id}\""));
            assert!(
                script.contains(&format!("setText('{id}', t('helper.connect'))"))
                    || script.contains(&format!(
                        "setText('{id}', helperBusy ? t('helper.checking') : t('helper.connect'))"
                    )),
                "{id}"
            );
        }
        // 内部の用語は画面のラベルに出さない（説明の中でだけ「ヘルパー」と呼ぶ）。
        for page in [html, script] {
            assert!(!page.contains("操作ヘルパー"));
            assert!(!page.contains("有効にする"));
        }
        // 画面に Codex とは書かない（Dot に統一）。
        assert!(!html.contains("Codex") && !script.contains("Codex"));
    }

    /// Nothing has to be done before the lower button works: the page has
    /// no permission step, no waiting state and nothing to revoke. What is
    /// left is one switch, first in the settings' lower-button group, and a
    /// button on the status card that turns it back on while it is off.
    #[test]
    fn the_page_has_one_switch_for_the_lower_button_and_no_permission_step() {
        let html = include_str!("../assets/index.html");
        let script = page_script();
        let script = script.as_str();
        let style = include_str!("../assets/style.css");
        for page in [html, script, style] {
            for gone in [
                "consent",
                "revoke",
                "countdown",
                "許可を",
                "未許可",
                "許可済み",
                "下ボタンの許可",
                "Not allowed yet",
                "Allow…",
                "Revoke",
            ] {
                assert!(!page.contains(gone), "{gone}");
            }
        }
        for id in ["begin", "hero-begin", "set-begin", "cancel", "set-cancel"] {
            assert!(!html.contains(&format!("id=\"{id}\"")), "{id}");
        }
        let at = |needle: &str| html.find(needle).unwrap_or_else(|| panic!("{needle}"));
        // The switch is the first row of the first settings group, and it is
        // shown as on until the first model arrives.
        let settings = at("id=\"tab-settings\"");
        let first_row = settings + html[settings..].find("class=\"row\"").unwrap();
        let switch = at("id=\"control\"");
        assert!(html[first_row..].starts_with("class=\"row\" id=\"control-row\""));
        assert!(first_row < switch && switch < at("id=\"selector-target\""));
        assert!(html.contains(
            "<input id=\"control\" type=\"checkbox\" role=\"switch\" class=\"switch\" aria-labelledby=\"control-name\" checked>"
        ));
        assert_eq!(html.matches("id=\"control\"").count(), 1);
        // It follows the model, and can't be used while no single receiver is
        // connected or while per-mic cards carry their own switch.
        assert!(script.contains("$('control').checked = control.enabled;"));
        assert!(script.contains("$('control').disabled = !control.available || cards.length > 0;"));
        assert!(script.contains(
            "toggle('control', (enabled) => send('set_receiver_button_control', { enabled }));"
        ));
        // Off is the only state with something to do on the home screen, and
        // the button waits while something else comes first (a connection or
        // shortcut to set up, or the red "stop not confirmed" alert).
        assert!(at("id=\"hero-resume\"") < at("id=\"hero-dismiss\""));
        assert!(script.contains(
            "$('hero-resume').hidden = !(control.available && !control.enabled\n      && next.tx.length === 0 && !status.attention && !status.can_dismiss);"
        ));
        assert!(script.contains(
            "$('hero-resume').onclick = () => send('set_receiver_button_control', { enabled: true });"
        ));
        assert!(script.contains("'control.resume': ['オンにする', 'Turn on'],"));
    }

    /// Connecting to Skydive and disconnecting are done on the home screen,
    /// in the Skydive row, beside the state of the connection and of
    /// Skydive. The settings page has no second copy.
    #[test]
    fn skydive_is_connected_and_disconnected_from_the_home_screen() {
        let html = include_str!("../assets/index.html");
        let script = page_script();
        let script = script.as_str();
        let style = include_str!("../assets/style.css");
        let at = |needle: &str| html.find(needle).unwrap_or_else(|| panic!("{needle}"));
        let home = at("id=\"tab-dashboard\"");
        let settings = at("id=\"tab-settings\"");
        assert!(home < settings);
        // One row, in reading order: connection, state, stop, connect, disconnect.
        let row = at("id=\"sky-row\"");
        let order = [
            "id=\"sky-helper\"",
            "id=\"sky-state\"",
            "id=\"stop-task\"",
            "id=\"enable-helper\"",
            "id=\"disable-helper\"",
        ]
        .map(at);
        assert!(home < row && row < order[0]);
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
        assert!(order[4] < at("id=\"dots-row\"") && at("id=\"dots-row\"") < settings);
        for id in ["enable-helper", "disable-helper", "sky-helper", "sky-state"] {
            assert_eq!(html.matches(&format!("id=\"{id}\"")).count(), 1, "{id}");
        }
        // The row that used to be on the settings page is gone, with its words.
        for gone in [
            "sky-connection",
            "settings-enable-helper",
            "sky-helper-detail",
            "connection.name",
        ] {
            assert!(!html.contains(gone) && !script.contains(gone), "{gone}");
        }
        assert!(!script.contains("設定の「切断」") && !script.contains("Disconnect in Settings"));
        assert!(script.contains("'disconnect': ['切断', 'Disconnect'],"));
        // Connect is offered whenever Skydive is not connected (unless the
        // status card already offers it), Disconnect only through the helper.
        assert!(
            script.contains("enable.hidden = busy || linked || !$('hero-enable-helper').hidden;")
        );
        assert!(script.contains("$('disable-helper').hidden = !connected;"));
        assert!(script.contains(
            "enable.classList.toggle('primary', next.skydive_permission_required && !heroHasPrimary());"
        ));
        // The row stays on one line: when it would wrap, the part that can
        // be done without is hidden, before the home screen is fitted.
        assert!(script.contains("if (row.offsetHeight > oneLine) row.dataset.tight = '1';"));
        assert!(style.contains("#sky-row[data-tight=\"1\"] .spare { display: none; }"));
        let fit = &script[script.find("function fitHome()").expect("fitHome")..];
        let fit = &fit[..fit.find("\n  }\n").expect("end of fitHome")];
        assert!(
            fit.find("fitSkydiveRow();").expect("row fitted")
                < fit.find("for (const level").unwrap()
        );
    }

    #[test]
    fn an_unreadable_skydive_says_why_and_what_to_do() {
        use smb_skydive::uia::fixtures;
        use smb_skydive::CaptureState;
        let skydive_line = |s: &DashboardSnapshot| {
            let json: serde_json::Value =
                serde_json::from_str(&UiModel::from_snapshot(s).to_json()).unwrap();
            json["skydive"]["last"].as_str().map(str::to_string)
        };
        let with = |ui: &UiSnapshot| {
            let mut s = snapshot(true);
            let report = smb_skydive::evaluate_snapshot(ui);
            s.skydive_permission_required = report.detail.uipi_blocked;
            s.skydive_mic_active = report.detail.wasapi_capture_active;
            s.skydive.state = report.state;
            s
        };

        // 権限で読めない: 有効化ボタンを案内する。
        let blocked = with(&fixtures::blocked_by_integrity(
            false,
            CaptureState::Inactive,
        ));
        assert_eq!(blocked.skydive.state, SkydiveState::Unknown);
        let line = skydive_line(&blocked).expect("cause");
        assert!(line.contains("管理者権限") && line.contains("「Skydive に接続…」"));

        // マイク使用中なのに止めるボタンを特定できない: Skydive の画面で止めてもらう。
        let voice = with(&fixtures::composer_voice(
            "Voice unavailable",
            CaptureState::Active,
        ));
        assert_eq!(voice.skydive.state, SkydiveState::Unknown);
        let line = skydive_line(&voice).expect("cause");
        assert!(line.contains("マイクを使っています") && line.contains("Skydive の画面で止めて"));

        // それ以外: 切り替え中か未対応の画面。
        let mut odd = fixtures::idle();
        for window in &mut odd.windows {
            window.elements.clear();
        }
        let line = skydive_line(&with(&odd)).expect("cause");
        assert!(line.contains("切り替え中"));

        // 読めているときは理由を出さない（直近の操作がなければ何も出さない）。
        assert_eq!(skydive_line(&with(&fixtures::idle())), None);
        assert_eq!(skydive_line(&with(&fixtures::listening())), None);
        assert_eq!(skydive_line(&snapshot(true)), None);
    }

    #[test]
    fn model_carries_status_feedback_switch_and_limit() {
        let mut s = snapshot(true);
        s.status.state = BridgeVisualState::Listening;
        s.status.next_press = NextPress::StopListening;
        s.last_feedback = Some(PressFeedback::nothing_done(NoActionReason::Paused));
        s.button_control = crate::model::ButtonControlView {
            available: true,
            enabled: false,
        };
        s.listening_limit.max_minutes = Some(5);
        s.listening_limit.remaining_ms = Some(299_999);
        s.press_seq = 3;
        let model = UiModel::from_snapshot(&s);
        assert_eq!(model.status.key, "listening");
        assert_eq!(model.status.color, "#3b82f6");
        assert_eq!(model.status.headline, s.status.headline_ja);
        assert_eq!(model.status.next_press, s.status.next_press_ja);
        assert_eq!(model.status.color_name, "blue");
        assert_eq!(model.status.next_press_key, "stop_listening");
        let feedback = model.feedback.unwrap();
        assert_eq!(
            (feedback.kind, feedback.reason),
            ("nothing_done", Some("paused"))
        );
        assert!(model.button_control.available);
        assert!(!model.button_control.enabled);
        let json: serde_json::Value =
            serde_json::from_str(&UiModel::from_snapshot(&s).to_json()).unwrap();
        assert_eq!(
            json["button_control"],
            serde_json::json!({ "available": true, "enabled": false })
        );
        // 許可の手順に関する項目は、もう画面へ送らない。
        assert!(json.get("consent").is_none());
        assert_eq!(model.listening.max_minutes, Some(5));
        assert_eq!(model.listening.remaining_s, Some(300));
        assert_eq!(model.press, 3);
    }

    #[test]
    fn model_is_resent_only_when_a_visible_value_changes() {
        let mut s = snapshot(true);
        s.listening_limit.remaining_ms = Some(30_000);
        let before = UiModel::from_snapshot(&s).to_json();
        s.now_ms += 200;
        s.listening_limit.remaining_ms = Some(29_800);
        assert_eq!(before, UiModel::from_snapshot(&s).to_json());
        s.listening_limit.remaining_ms = Some(29_000);
        assert_ne!(before, UiModel::from_snapshot(&s).to_json());
    }

    #[test]
    fn transmitter_cards_appear_only_for_observed_transmitters() {
        let mut s = snapshot(true);
        assert!(UiModel::from_snapshot(&s).tx.is_empty());
        assert!(UiModel::from_snapshot(&s).note.is_some());

        // 受信機単位のスイッチは設定の欄で扱い、カードにしない。
        s.tx_cards[0].connected = true;
        s.tx_cards[0].identity = IdentityBadge::ReceiverConsent;
        assert!(UiModel::from_snapshot(&s).tx.is_empty());

        s.tx_cards[1].connected = true;
        s.tx_cards[1].identity = IdentityBadge::SerialVerified {
            masked_serial: "…1234".to_string(),
        };
        s.tx_cards[1].battery = Some(crate::model::BatteryView {
            gauge_raw: Some(3),
            charging: false,
        });
        let model = UiModel::from_snapshot(&s);
        assert_eq!(model.tx.iter().map(|tx| tx.slot).collect::<Vec<_>>(), [2]);
        assert!(model.note.is_none());
    }

    #[test]
    fn format_log_text_joins_with_crlf() {
        let entries = [
            LogEntry::info(0, "first"),
            LogEntry::warning(1500, "second"),
        ];
        assert_eq!(
            format_log_text(&entries),
            "[   0:000] [情報] first\r\n[   1:500] [警告] second"
        );
        assert!(format_log_text(&[]).is_empty());
    }

    #[test]
    fn every_key_the_recorder_can_produce_is_accepted() {
        use smb_skydive::shortcut::ShortcutSpec;
        let script = include_str!("../assets/app.js");
        let letters = ('A'..='Z').chain('0'..='9').map(String::from);
        let functions = (1..=24).map(|n| format!("F{n}"));
        let named = [
            "Space",
            "Enter",
            "Tab",
            "Escape",
            "Backspace",
            "Delete",
            "Insert",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "Up",
            "Down",
            "Left",
            "Right",
        ];
        for name in named {
            assert!(script.contains(&format!("'{name}'")), "app.js lacks {name}");
        }
        for key in letters
            .chain(functions)
            .chain(named.iter().map(|name| name.to_string()))
        {
            let text = format!("Ctrl+Alt+Shift+Win+{key}");
            let spec = ShortcutSpec::parse(&text).expect(&text);
            assert_eq!(spec.canonical_string(), text);
        }
    }

    #[test]
    fn every_element_the_script_looks_up_exists_in_the_page() {
        let script = include_str!("../assets/app.js");
        let html = include_str!("../assets/index.html");
        // `$('id')` はすべて、ページにある id を指していること。
        let mut looked_up = 0;
        for (start, _) in script.match_indices("$('") {
            let rest = &script[start + 3..];
            let id = &rest[..rest.find('\'').expect("closing quote")];
            assert!(
                html.contains(&format!("id=\"{id}\"")),
                "index.html lacks #{id}"
            );
            looked_up += 1;
        }
        assert!(looked_up > 60, "{looked_up}");
        // 3 つのタブは、切り替えボタンと中身が対になっていること（Rust 側から開く
        // 「diagnostics」を含む）。
        for tab in ["dashboard", "settings", "diagnostics"] {
            assert!(html.contains(&format!("data-tab=\"{tab}\"")), "{tab}");
            assert!(html.contains(&format!("id=\"tab-{tab}\"")), "{tab}");
        }
        assert_eq!(html.matches("data-tab=").count(), 3);
        // スイッチは見出しに関連付けてあること（説明は「?」の中にある）。
        for switch in ["control", "smart", "autostart", "dryrun"] {
            assert!(html.contains(&format!("id=\"{switch}-name\"")), "{switch}");
            assert!(
                html.contains(&format!("aria-labelledby=\"{switch}-name\"")),
                "{switch}"
            );
        }
        // 説明は「?」に入れる。「?」には必ず読み上げ用の名前があり、説明の吹き出しは 1 つ。
        let help_buttons = html.matches("class=\"help\"").count();
        assert!(help_buttons >= 12, "{help_buttons}");
        for tag in html
            .split("<button")
            .skip(1)
            .filter(|tag| tag.contains("class=\"help\""))
        {
            // 名前は表示言語に合わせてスクリプトが付ける（辞書のキーを持っていること）。
            let tag = &tag[..tag.find('>').expect("tag end")];
            assert!(
                tag.contains("data-i18n-about=\"") || tag.contains("data-i18n-label=\""),
                "{tag}"
            );
        }
        assert_eq!(html.matches("id=\"help-pop\"").count(), 1);
        assert!(html.contains("role=\"tooltip\""));
        // 1 画面に収める設計なので、長い説明文を行の中に置かない。
        assert!(!html.contains("<small"));
        // 画面は明るい配色（タイトルバーも ui.rs で明るい配色にそろえる）。
        assert!(html.contains("<meta name=\"color-scheme\" content=\"light\">"));
        let style = include_str!("../assets/style.css");
        assert!(style.contains("color-scheme: light;"));
        assert!(style.contains("--window: #f5f5f7;"));
        // 文字列は textContent で入れる（HTML として解釈させない）。
        assert!(!script.contains("insertAdjacentHTML") && !script.contains("outerHTML"));
    }

    /// The name on screen is "Dot", written as the ChatGPT app writes it. The
    /// spellings in capitals this application used before must not come back
    /// in anything a person reads: the page, the prompt, the log, the README.
    #[test]
    fn the_name_on_screen_is_dot_and_never_in_capitals() {
        let capitals = ["dot", "dots"].map(str::to_uppercase);
        let sources = [
            ("index.html", include_str!("../assets/index.html"), 0),
            ("app.js", include_str!("../assets/app.js"), 0),
            ("bridge.rs", include_str!("bridge.rs"), 0),
            ("model.rs", include_str!("model.rs"), 0),
            ("overlay.rs", include_str!("overlay.rs"), 0),
            ("runtime.rs", include_str!("runtime.rs"), 0),
            ("selector.rs", include_str!("selector.rs"), 0),
            ("dots/windows.rs", include_str!("dots/windows.rs"), 0),
            // One test there spells the sidebar entry in capitals, because
            // its name is compared without regard to case.
            ("dots.rs", include_str!("dots.rs"), 1),
            ("config.rs", include_str!("../../smb-core/src/config.rs"), 0),
            ("README.md", include_str!("../../../README.md"), 0),
            ("README.en.md", include_str!("../../../README.en.md"), 0),
        ];
        for (name, text, allowed) in sources {
            // A line break written as `\n` inside a string is not part of a word.
            let text = text.replace("\\n", " ");
            let found = text
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|word| capitals.iter().any(|capital| capital == word))
                .count();
            assert_eq!(found, allowed, "{name}");
        }
        // The pictures of the two sides and the settings name it the same way.
        let html = include_str!("../assets/index.html");
        assert!(html.contains("<h2 class=\"group-label\">Dot</h2>"));
        assert!(html.contains("<option value=\"skydive_first\">Skydive → Dot</option>"));
        use smb_core::i18n::{with_language, Language};
        let opening = crate::selector::SelectorPhase::DotsOpening {
            started_ms: 0,
            due_ms: 0,
            timeout_ms: 0,
            undo: false,
        };
        with_language(Language::En, || assert_eq!(opening.label(), "Opening Dot…"));
        with_language(Language::Ja, || {
            assert_eq!(opening.label(), "Dot を開いています…")
        });
    }

    /// Colours can be chosen for the style with names only. The styles
    /// without words show the pictures in their own colours, so the row with
    /// the colour pickers is hidden for them.
    #[test]
    fn with_skydive_only_a_press_shows_nothing_and_the_settings_stay_as_they_are() {
        use smb_core::config::ButtonTarget;
        let aimed = |target| {
            let mut s = snapshot(true);
            s.selector_settings.target = target;
            s
        };
        // Only with Skydive only does a press never bring the prompt up.
        assert!(prompt_is_off(&aimed(ButtonTarget::Skydive)));
        assert!(!prompt_is_off(&aimed(ButtonTarget::Both)));
        assert!(!prompt_is_off(&aimed(ButtonTarget::Dots)));
        // Whatever the button controls, the settings of the prompt can be
        // changed, and the prompt can be shown to be moved about: that is
        // something the user asks for on the settings page.
        for target in [
            ButtonTarget::Both,
            ButtonTarget::Skydive,
            ButtonTarget::Dots,
        ] {
            let s = aimed(target);
            for (json, enabled) in [
                (r#"{"type":"adjust_overlay","enabled":true}"#, true),
                (r#"{"type":"adjust_overlay","enabled":false}"#, false),
            ] {
                assert_eq!(
                    decide(parse_action(json).unwrap(), &s),
                    Ok(UiEffect::AdjustOverlay(enabled)),
                    "{target:?}"
                );
            }
            assert!(matches!(
                decide(
                    parse_action(r#"{"type":"set_overlay_style","style":"icons"}"#).unwrap(),
                    &s
                ),
                Ok(UiEffect::Command(RuntimeCommand::UpdateOverlay(_)))
            ));
        }

        // The page: "On-screen prompt" and "Dot" are offered in every mode.
        // Only the rows of the picker follow what the button controls, and
        // on the home screen the Dot row.
        let html = include_str!("../assets/index.html");
        let script = include_str!("../assets/app.js");
        assert!(html.contains(r#"<h2 class="group-label" data-i18n="overlay.title"></h2>"#));
        assert!(html.contains(r#"<h2 class="group-label">Dot</h2>"#));
        assert_eq!(html.matches("data-target=").count(), 3);
        assert_eq!(html.matches(r#"data-target="both""#).count(), 3);
        let rows: Vec<&str> = html.split(r#"data-target="both""#).skip(1).collect();
        for (row, id) in rows
            .iter()
            .zip(["selector-order", "selector-beat", "selector-preview"])
        {
            let row = &row[..row.find("</label>").or(row.find("</div>")).unwrap()];
            assert!(row.contains(&format!("id=\"{id}\"")), "{id}");
        }
        assert!(script.contains("$('dots-row').hidden = target === 'skydive';"));
        assert_eq!(script.matches(".hidden = target ").count(), 1);
    }

    #[test]
    fn the_colour_pickers_are_offered_for_the_style_with_names_only() {
        let html = include_str!("../assets/index.html");
        let script = include_str!("../assets/app.js");
        let row = html
            .split("id=\"overlay-color-row\"")
            .nth(1)
            .expect("the colour row");
        let row = &row[..row.find("data-target=\"both\"").expect("the next row")];
        for id in [
            "overlay-color-skydive",
            "overlay-color-dots",
            "overlay-reset-colors",
        ] {
            assert!(row.contains(&format!("id=\"{id}\"")), "{id}");
        }
        assert!(script
            .contains("$('overlay-color-row').hidden = $('overlay-style').value !== 'labels';"));
        // Both when the settings arrive and at once when the style is changed.
        assert_eq!(script.matches("renderOverlayColorRow();").count(), 2);
        assert!(
            include_str!("../assets/style.css").contains("[hidden] { display: none !important; }")
        );
    }

    #[test]
    fn the_explanations_behind_the_question_marks_are_short() {
        // One or two lines each, for people who know their way around a PC.
        let mut seen = 0;
        for (key, ja, en) in dictionary() {
            if !key.ends_with(".help") && !key.contains(".help.") {
                continue;
            }
            if key == "hero.help" {
                // The name of the button, not an explanation.
                continue;
            }
            seen += 1;
            for (text, most) in [(&ja, 110), (&en, 200)] {
                assert!(text.lines().count() <= 2, "{key}: {text}");
                assert!(
                    text.chars().count() <= most,
                    "{key}: {} characters",
                    text.chars().count()
                );
            }
        }
        assert!(seen >= 20, "{seen}");
        // Skydive on the home screen: while connecting only that; otherwise
        // the state that was dropped from the row, "not connected" where it
        // applies, and one of: why the state cannot be read, or how the
        // connection works. Never "connected" and "not connected" together.
        let script = include_str!("../assets/app.js");
        assert!(script.contains(
            "const cause = sky.key === 'unknown' && !next.skydive_permission_required ? sky.last || '' : '';"
        ));
        assert!(script.contains(
            "const detail = busy ? [helper.detail_ja] : [stateLine, linked ? '' : helper.detail_ja, cause || linkHelp];"
        ));
        // The verified features are grouped by their state, one line each.
        assert!(script.contains("`${state}:\\n${labels.map((label) => `・${label}`).join('\\n')}`"));
        // Wide enough for two or three lines, and never wider than the window.
        assert!(include_str!("../assets/style.css")
            .contains("max-width: min(340px, calc(100vw - 24px));"));
        // The audio path: what it is and the note, without the headline that
        // the row already shows.
        let model = serde_json::to_value(UiModel::from_snapshot(&snapshot(true))).unwrap();
        let note = model["audio_note"].as_str().unwrap();
        assert_eq!(note.lines().count(), 2, "{note}");
        assert!(note.ends_with(crate::model::audio_path_note()), "{note}");
    }

    /// `TEXT` in app.js: key → (Japanese, English).
    fn dictionary() -> Vec<(String, String, String)> {
        fn literal(text: &str) -> (String, &str) {
            let text = text.trim_start();
            assert!(text.starts_with('\''), "{text}");
            let mut value = String::new();
            let mut chars = text[1..].char_indices();
            while let Some((at, c)) = chars.next() {
                match c {
                    '\\' => value.push(chars.next().expect("escaped character").1),
                    '\'' => return (value, &text[at + 2..]),
                    c => value.push(c),
                }
            }
            panic!("unterminated string: {text}");
        }
        let script = include_str!("../assets/app.js");
        let body = &script[script.find("const TEXT = {").expect("TEXT")..];
        let body = &body[..body.find("\n  };").expect("end of TEXT")];
        let mut entries = Vec::new();
        for line in body.lines().skip(1) {
            let line = line.trim();
            if line.is_empty() || line.starts_with("//") {
                continue;
            }
            let (key, rest) = literal(line);
            let rest = rest.trim_start().strip_prefix(": [").expect(line);
            let (ja, rest) = literal(rest);
            let (en, rest) = literal(rest.trim_start().strip_prefix(',').expect(line));
            assert_eq!(rest.trim(), "],", "{line}");
            entries.push((key, ja, en));
        }
        entries
    }

    #[test]
    fn every_text_on_the_page_exists_in_japanese_and_english() {
        let html = include_str!("../assets/index.html");
        let script = include_str!("../assets/app.js");
        let entries = dictionary();
        assert!(entries.len() > 140, "{}", entries.len());
        let has = |key: &str| entries.iter().any(|(k, _, _)| k == key);
        let placeholders = |text: &str| {
            let mut found: Vec<&str> = ["{0}", "{1}", "{2}"]
                .into_iter()
                .filter(|p| text.contains(p))
                .collect();
            found.sort_unstable();
            found
        };
        for (key, ja, en) in &entries {
            assert_eq!(
                entries.iter().filter(|(k, _, _)| k == key).count(),
                1,
                "{key} is defined twice"
            );
            assert!(!ja.is_empty() && !en.is_empty(), "{key}");
            assert_eq!(placeholders(ja), placeholders(en), "{key}");
            // English text has no Japanese or full-width characters. The one
            // exception names the language setting in both languages so that it
            // can be found by someone who cannot read the current one.
            let foreign = en
                .chars()
                .find(|c| matches!(*c as u32, 0x3000..=0x30FF | 0x3400..=0x9FFF | 0xFF00..=0xFFEF));
            if key != "language.name" && key != "language.ja" {
                assert_eq!(foreign, None, "{key}: {en}");
            }
            // Product names are written the same way in both languages.
            assert!(!ja.contains("Codex") && !en.contains("Codex"), "{key}");
            assert!(
                !en.contains("cancelled") && !en.contains("Cancelled"),
                "{key}"
            );
        }
        // Every key the page asks for exists.
        let mut used = 0;
        for attribute in [
            "data-i18n=\"",
            "data-i18n-label=\"",
            "data-i18n-title=\"",
            "data-i18n-about=\"",
            "data-i18n-help=\"",
        ] {
            for (start, _) in html.match_indices(attribute) {
                let rest = &html[start + attribute.len()..];
                let key = &rest[..rest.find('"').expect("closing quote")];
                assert!(has(key), "index.html asks for missing text {key}");
                used += 1;
            }
        }
        // Every literal key the script asks for exists (`t('key'…)`).
        for (start, _) in script.match_indices("t('") {
            let before = script[..start].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$') {
                continue; // another function whose name ends in "t"
            }
            let rest = &script[start + 3..];
            let key = &rest[..rest.find('\'').expect("closing quote")];
            assert!(has(key), "app.js asks for missing text {key}");
            used += 1;
        }
        assert!(used > 150, "{used}");
        // Nothing readable is written straight into the markup: text comes from
        // the dictionary, so it follows the language setting.
        let japanese = html
            .chars()
            .filter(|c| matches!(*c as u32, 0x3040..=0x30FF | 0x4E00..=0x9FFF))
            .collect::<String>();
        assert_eq!(japanese, "日本語", "markup holds Japanese text");
    }

    #[test]
    fn the_page_starts_in_the_current_language() {
        use smb_core::i18n::Language;
        assert!(page_html_in(Language::Ja).contains("<html lang=\"ja\">"));
        let english = page_html_in(Language::En);
        assert!(english.contains("<html lang=\"en\">") && !english.contains("<html lang=\"ja\">"));
        // The script takes its first language from that attribute.
        assert!(include_str!("../assets/app.js")
            .contains("let lang = document.documentElement.lang === 'en' ? 'en' : 'ja';"));
    }

    #[test]
    fn capability_chips_keep_their_colour_in_english() {
        use smb_core::i18n::{with_language, Language};
        let tones = |language| {
            with_language(language, || {
                let json: serde_json::Value =
                    serde_json::from_str(&UiModel::from_snapshot(&snapshot(true)).to_json())
                        .unwrap();
                json["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|chip| chip["tone"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            })
        };
        let japanese = tones(Language::Ja);
        assert!(!japanese.is_empty());
        assert_eq!(japanese, tones(Language::En));
    }

    #[test]
    fn dots_dictation_turns_the_home_screen_to_the_listening_colour() {
        let mut s = snapshot(true);
        s.status.state = BridgeVisualState::Ready;
        s.selector.phase = SelectorPhase::DotsListening {
            started_ms: 0,
            expires_ms: 60_000,
            delay_ms: 0,
            submit: true,
            undo_ms: 0,
        };
        assert_eq!(status_view(&s).key, "listening");
        // Something that needs attention keeps its own colour.
        s.status.state = BridgeVisualState::NeedsAttention;
        assert_eq!(status_view(&s).key, "needs_attention");
        s.status.state = BridgeVisualState::Ready;
        s.selector.phase = SelectorPhase::Idle;
        assert_eq!(status_view(&s).key, "ready");
    }

    /// Writes every status sentence the home screen can show, in both
    /// languages, for the layout check (`SMB_TEXT_OUT=<file>`).
    #[test]
    #[ignore = "writes a file for the layout check"]
    fn dump_home_texts() {
        use smb_core::i18n::{with_language, Language};
        use smb_core::status::{derive_bridge_status, PressReadiness as R, StatusFacts};
        let Ok(out) = std::env::var("SMB_TEXT_OUT") else {
            return;
        };
        let readiness = [
            R::Paused,
            R::NoReceiver,
            R::MultipleReceivers,
            R::ButtonControlOff,
            R::CapabilityUnverified,
            R::AmbiguousTransmitter,
            R::Ready,
        ];
        let skydive = [
            SkydiveState::NotRunning,
            SkydiveState::IdleNotListening,
            SkydiveState::Listening,
            SkydiveState::TaskRunning,
            SkydiveState::Unknown,
        ];
        let mut rows = std::collections::BTreeSet::new();
        for language in [Language::Ja, Language::En] {
            with_language(language, || {
                for (readiness, skydive) in readiness
                    .iter()
                    .flat_map(|r| skydive.iter().map(move |s| (*r, *s)))
                {
                    for bits in 0..32u8 {
                        for mic in [None, Some(false), Some(true)] {
                            let status = derive_bridge_status(&StatusFacts {
                                readiness,
                                skydive,
                                launch_shortcut_configured: bits & 1 != 0,
                                smart_single_press: bits & 2 != 0,
                                dry_run: bits & 4 != 0,
                                stop_unconfirmed: bits & 8 != 0,
                                skydive_permission_required: bits & 16 != 0,
                                skydive_mic_active: mic,
                            });
                            rows.insert((
                                language.tag(),
                                status.state.key(),
                                status.headline_ja.clone(),
                                status.next_press_ja.clone(),
                                status.attention.map(attention_key).unwrap_or(""),
                            ));
                        }
                    }
                }
                // The sentences for what the button controls (picker, Dot
                // only) and for Dot in progress.
                use crate::model::{dots_only_headline, selector_next_press, PressProspect};
                use smb_core::config::{ButtonTarget, SelectorSettings};
                let listening = |submit| SelectorPhase::DotsListening {
                    started_ms: 0,
                    expires_ms: 60_000,
                    delay_ms: 0,
                    submit,
                    undo_ms: 0,
                };
                let starting = |undo| SelectorPhase::DotsStarting {
                    started_ms: 0,
                    due_ms: 0,
                    timeout_ms: 0,
                    undo,
                };
                let phases = [
                    SelectorPhase::Idle,
                    SelectorPhase::Selecting {
                        started_ms: 0,
                        beat_ms: 800,
                        order: smb_core::config::SelectorOrder::SkydiveFirst,
                        preview: false,
                    },
                    starting(true),
                    starting(false),
                    SelectorPhase::DotsOpening {
                        started_ms: 0,
                        due_ms: 0,
                        timeout_ms: 0,
                        undo: true,
                    },
                    SelectorPhase::DotsOpening {
                        started_ms: 0,
                        due_ms: 0,
                        timeout_ms: 0,
                        undo: false,
                    },
                    listening(true),
                    listening(false),
                    SelectorPhase::DotsCancelling {
                        due_ms: 0,
                        timeout_ms: 0,
                    },
                    SelectorPhase::DotsPending {
                        due_ms: 0,
                        timeout_ms: 0,
                    },
                ];
                for phase in phases {
                    for target in [
                        ButtonTarget::Both,
                        ButtonTarget::Skydive,
                        ButtonTarget::Dots,
                    ] {
                        for bits in 0..8u8 {
                            let settings = SelectorSettings {
                                target,
                                ..SelectorSettings::default()
                            };
                            let prospect = PressProspect {
                                stops_skydive: bits & 1 != 0,
                                dots_startable: bits & 2 != 0,
                                mic_busy: bits & 4 != 0,
                            };
                            let Some(text) = selector_next_press(phase, &settings, prospect) else {
                                continue;
                            };
                            let (state, headline) = if phase.dots_active() {
                                (BridgeVisualState::Listening, phase.label())
                            } else if target == ButtonTarget::Dots && phase.is_resting() {
                                dots_only_headline(prospect)
                            } else {
                                (BridgeVisualState::Ready, tr!("準備 OK", "Ready"))
                            };
                            rows.insert((
                                language.tag(),
                                state.key(),
                                headline.to_string(),
                                text,
                                "",
                            ));
                        }
                    }
                }
            });
        }
        // What the "last press" line can say when nothing was done.
        let mut feedback = Vec::new();
        for language in [Language::Ja, Language::En] {
            with_language(language, || {
                use smb_core::status::NoActionReason;
                for reason in NoActionReason::ALL {
                    feedback.push(serde_json::json!({
                        "lang": language.tag(),
                        "feedback": reason.message_ja(),
                    }));
                }
                use crate::selector::Notice;
                for notice in [
                    Notice::Cancelled,
                    Notice::DotsDiscarded,
                    Notice::DotsStoppedTextKept,
                    Notice::MicBusy,
                    Notice::DotsUnavailable,
                    Notice::DotsEnded,
                    Notice::SkydiveBusy,
                    Notice::DotNotOpened,
                    Notice::DotsNotSent,
                ] {
                    feedback.push(serde_json::json!({
                        "lang": language.tag(),
                        "feedback": crate::runtime::notice_text(notice),
                    }));
                }
            });
        }
        let rows: Vec<serde_json::Value> = rows
            .into_iter()
            .map(|(lang, key, headline, next_press, attention)| {
                serde_json::json!({
                    "lang": lang,
                    "key": key,
                    "headline": headline,
                    "next_press": next_press,
                    "attention": attention,
                })
            })
            .collect();
        let rows: Vec<serde_json::Value> = rows.into_iter().chain(feedback).collect();
        std::fs::write(out, serde_json::to_string_pretty(&rows).unwrap()).unwrap();
    }

    /// Writes real page models (as the worker would publish them) in both
    /// languages for the layout check (`SMB_MODEL_OUT=<file>`).
    #[test]
    #[ignore = "writes a file for the layout check"]
    fn dump_page_models() {
        use smb_core::i18n::{with_language, Language};
        let Ok(out) = std::env::var("SMB_MODEL_OUT") else {
            return;
        };
        let mut models = serde_json::Map::new();
        for language in [Language::Ja, Language::En] {
            with_language(language, || {
                let receiver = snapshot(true);
                let target = |target| {
                    let mut snapshot = receiver.clone();
                    snapshot.selector_settings.target = target;
                    snapshot
                };
                let mut switched_off = receiver.clone();
                switched_off.button_control.enabled = false;
                let cases = [
                    ("real_no_receiver", snapshot(false)),
                    ("real_receiver", snapshot(true)),
                    (
                        "real_skydive_only",
                        target(smb_core::config::ButtonTarget::Skydive),
                    ),
                    (
                        "real_dots_only",
                        target(smb_core::config::ButtonTarget::Dots),
                    ),
                    ("real_switched_off", switched_off),
                    ("real_verified_mic", verified()),
                ];
                for (name, snapshot) in cases {
                    let model: serde_json::Value =
                        serde_json::from_str(&UiModel::from_snapshot(&snapshot).to_json()).unwrap();
                    for tab in ["dashboard", "settings", "diagnostics"] {
                        models.insert(
                            format!("{name}_{tab}-{}", language.tag()),
                            serde_json::json!({ "lang": language.tag(), "tab": tab, "model": model }),
                        );
                    }
                }
            });
        }
        std::fs::write(out, serde_json::Value::Object(models).to_string()).unwrap();
    }

    #[test]
    fn page_is_self_contained() {
        let page = page_html();
        assert!(!page.contains("__STYLE__") && !page.contains("__SCRIPT__"));
        assert!(page.contains("Content-Security-Policy"));
        for forbidden in ["http://", "https://", "innerHTML", "eval("] {
            let cleaned = page.replace("http://www.w3.org/2000/svg", "");
            assert!(!cleaned.contains(forbidden), "{forbidden}");
        }
    }
}
